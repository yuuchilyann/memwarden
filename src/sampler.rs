//! Background sampling thread, so slow process enumeration never blocks the UI.

use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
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

/// Starts sampling every `interval`; the UI is woken after each new snapshot.
pub fn spawn(
    ctx: egui::Context,
    interval: Duration,
    governor: Arc<Mutex<Governor>>,
    mut journal: journal::Feed,
) -> Receiver<Snapshot> {
    let (tx, rx) = mpsc::channel();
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
                    if tx.send(snap).is_err() {
                        break; // UI closed
                    }
                    ctx.request_repaint();
                }
                thread::sleep(interval);
            }
        })
        .expect("failed to start sampler thread");
    rx
}
