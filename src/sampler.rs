//! Background sampling thread, so slow process enumeration never blocks the UI.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::activity::Tracker;
use crate::audio;
use crate::classify::{self, AppUsage};
use crate::composition::{self, Composition};
use crate::growth;
use crate::journal::{self, Record};
use crate::pagefile::{self, PageFiles};
use crate::pooltag::{self, PoolTags};
use crate::priority::Governor;
use crate::process::{self, Collector};
use crate::system::{self, PageCounters, SystemMemory};

pub struct Snapshot {
    pub taken: Instant,
    pub sys: SystemMemory,
    pub apps: Vec<AppUsage>,
    pub denied: usize,
    /// `None` when the settings cannot be read.
    pub pagefile: Option<PageFiles>,
    pub composition: Composition,
    /// Kernel pool by tag, read every `pooltag::INTERVAL` (the same reading
    /// is shared by the snapshots in between). The error is the NTSTATUS.
    pub pool: Result<Arc<PoolTags>, i32>,
    /// Time since Windows started.
    pub uptime: Duration,
    /// This sample as a journal record, to compare with earlier ones. Built
    /// with every sample; written to disk only while the journal is on.
    pub record: Record,
}

/// One sample's figures for the history chart.
#[derive(Clone, Copy)]
pub struct Point {
    pub taken: Instant,
    pub physical: f64,
    pub commit: f64,
}

/// At most this many chart points wait for the UI (6 hours at 2 s), so a UI
/// that is not woken for a long time cannot make them pile up.
const MAX_POINTS: usize = 10_800;

struct Pending<T> {
    latest: Option<T>,
    points: VecDeque<Point>,
}

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Pending { latest: None, points: VecDeque::new() }
    }
}

impl<T> Pending<T> {
    fn push(&mut self, point: Point, item: T) {
        if self.points.len() >= MAX_POINTS {
            self.points.pop_front();
        }
        self.points.push_back(point);
        self.latest = Some(item);
    }

    fn take(&mut self) -> (VecDeque<Point>, Option<T>) {
        (std::mem::take(&mut self.points), self.latest.take())
    }
}

/// What the sampler has produced since the UI last looked: every sample's
/// chart point, but only the newest full snapshot. A full snapshot holds the
/// whole process list (about 80 KB); while the window is hidden eframe may
/// call `App::logic` only now and then, and a queue of every snapshot grew by
/// about 2.5 MB a minute until the UI drained it.
pub struct Samples(Arc<Mutex<Pending<Snapshot>>>);

impl Samples {
    /// The chart points since the last call, oldest first, and the newest
    /// snapshot if there is one the UI has not seen.
    pub fn take(&self) -> (VecDeque<Point>, Option<Snapshot>) {
        lock(&self.0).take()
    }
}

fn lock<T>(pending: &Mutex<Pending<T>>) -> MutexGuard<'_, Pending<T>> {
    pending.lock().unwrap_or_else(|e| e.into_inner())
}

/// Starts sampling every `interval`; the UI is woken after each new snapshot.
pub fn spawn(
    ctx: egui::Context,
    interval: Duration,
    governor: Arc<Mutex<Governor>>,
    mut journal: journal::Feed,
) -> Samples {
    let pending = Arc::new(Mutex::new(Pending::default()));
    let samples = Samples(pending.clone());
    thread::Builder::new()
        .name("sampler".into())
        .spawn(move || {
            audio::init_thread();
            let mut collector = Collector::default();
            let mut tracker = Tracker::new();
            let mut growth = growth::Tracker::default();
            // Neither changes while running: open the counters once, read the installed RAM once.
            let mut counters = PageCounters::open();
            let installed = system::installed_memory();
            let mut pool_reader = pooltag::Reader::default();
            let mut pool_tracker = pooltag::Tracker::from_env();
            let mut pool: Option<(Instant, Result<Arc<PoolTags>, i32>)> = None;
            loop {
                if let (Ok(sys), Ok(procs)) = (system::query(), collector.list()) {
                    let now = Instant::now();
                    let (mut apps, denied) = classify::group(&procs);
                    tracker.update(&procs, &mut apps, process::foreground_pid(), &audio::active_pids(), now);
                    growth.update(&mut apps, now);
                    governor.lock().unwrap_or_else(|e| e.into_inner()).sync(&mut apps);
                    let pagefile = pagefile::query(sys.phys_total);
                    let lists = counters.as_mut().and_then(PageCounters::read);
                    let inputs = composition::Inputs {
                        phys_total: sys.phys_total,
                        phys_avail: sys.phys_avail,
                        kernel_nonpaged: sys.kernel_nonpaged,
                        lists,
                        installed,
                    };
                    let residents = classify::residents(&procs);
                    let composition = composition::compose(&residents, &inputs, composition::TOP_PROGRAMS);
                    if pool.as_ref().is_none_or(|(read, _)| now.duration_since(*read) >= pooltag::INTERVAL) {
                        let tags = pool_reader.read().map(|usage| Arc::new(pool_tracker.update(&usage, now)));
                        pool = Some((now, tags));
                    }
                    let pool = pool.as_ref().map_or(Err(0), |(_, tags)| tags.clone());
                    let uptime = system::uptime();
                    let tags = pool.as_ref().ok().map(|p| &**p);
                    let record = Record::build(journal::Stamp::now(), &sys, lists, &apps, &residents, tags, uptime);
                    // Hands it to the journal's own thread when one is due.
                    journal.offer(&record, now);
                    let snap = Snapshot { taken: now, sys, apps, denied, pagefile, composition, pool, uptime, record };
                    if Arc::strong_count(&pending) == 1 {
                        break; // UI closed
                    }
                    let point = Point { taken: now, physical: snap.sys.phys_pct(), commit: snap.sys.commit_pct() };
                    lock(&pending).push(point, snap);
                    ctx.request_repaint();
                }
                thread::sleep(interval);
            }
        })
        .expect("failed to start sampler thread");
    samples
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::GetCurrentProcess;

    fn point(secs: u64) -> Point {
        Point { taken: Instant::now() + Duration::from_secs(secs), physical: secs as f64, commit: 0.0 }
    }

    #[test]
    fn keeps_only_the_newest_snapshot_and_every_point() {
        let mut p: Pending<u32> = Pending::default();
        assert!(p.take().1.is_none());
        for i in 0..5 {
            p.push(point(i), i as u32);
        }
        let (points, latest) = p.take();
        assert_eq!(latest, Some(4));
        assert_eq!(points.iter().map(|p| p.physical).collect::<Vec<_>>(), [0.0, 1.0, 2.0, 3.0, 4.0]);
        let (points, latest) = p.take();
        assert!(points.is_empty() && latest.is_none());
    }

    #[test]
    fn points_waiting_for_the_ui_are_bounded() {
        let mut p: Pending<u32> = Pending::default();
        for i in 0..MAX_POINTS as u64 + 10 {
            p.push(point(i), 0);
        }
        let (points, _) = p.take();
        assert_eq!(points.len(), MAX_POINTS);
        assert_eq!(points.front().map(|p| p.physical), Some(10.0));
    }

    fn private() -> i64 {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        // SAFETY: our own process and a correctly sized buffer.
        let _ = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS, size) };
        pmc.PrivateUsage as i64
    }

    /// Runs one full sampling step `PROBE_RUNS` times (default 600, about
    /// 20 minutes of samples), three rounds, and prints the private memory
    /// each round leaves behind:
    /// `cargo test --release sampling_step_leaves_nothing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn sampling_step_leaves_nothing() {
        let n: usize = std::env::var("PROBE_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(600);
        audio::init_thread();
        let mut collector = Collector::default();
        let mut counters = PageCounters::open();
        let mut tracker = Tracker::new();
        let mut growth = growth::Tracker::default();
        let governor = Mutex::new(Governor::new());
        let installed = system::installed_memory();
        let mut step = || {
            let (Ok(sys), Ok(procs)) = (system::query(), collector.list()) else { return };
            let now = Instant::now();
            let (mut apps, _) = classify::group(&procs);
            tracker.update(&procs, &mut apps, process::foreground_pid(), &audio::active_pids(), now);
            growth.update(&mut apps, now);
            governor.lock().unwrap().sync(&mut apps);
            let _ = pagefile::query(sys.phys_total);
            let lists = counters.as_mut().and_then(PageCounters::read);
            let inputs = composition::Inputs {
                phys_total: sys.phys_total,
                phys_avail: sys.phys_avail,
                kernel_nonpaged: sys.kernel_nonpaged,
                lists,
                installed,
            };
            let residents = classify::residents(&procs);
            let _ = composition::compose(&residents, &inputs, composition::TOP_PROGRAMS);
            let _ = Record::build(journal::Stamp::now(), &sys, lists, &apps, &residents, None, system::uptime());
        };
        for _ in 0..20 {
            step();
        }
        for round in 1..=3 {
            let before = private();
            for _ in 0..n {
                step();
            }
            println!("round {round}: {n} steps, {:+.1} KB", (private() - before) as f64 / 1024.0);
        }
    }
}
