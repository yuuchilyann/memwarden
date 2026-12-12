//! Physical page map scan: what every 4 KB page of RAM holds, and which
//! program owns the private ones. Read-only.
//!
//! This is the only module that enables `SeProfileSingleProcessPrivilege`
//! (on memwarden's own token, only while a scan the user started is running;
//! the previous state is put back afterwards) and the only one that uses the
//! undocumented `SystemSuperfetchInformation` queries (memory ranges, PFN
//! query, private sources). It never calls `NtSetSystemInformation` or any
//! memory list command, opens no process, and does not enable
//! `SeDebugPrivilege`. Byte layouts are in `pfnlayout.rs`, aggregation and
//! owner matching in `pfngrid.rs`. The result stays in memory only.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use eframe::egui;
use windows::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS, SystemProcessInformation,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_NOT_ALL_ASSIGNED, GetLastError, HANDLE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetTokenInformation, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_ELEVATION, TOKEN_PRIVILEGES, TOKEN_QUERY, TokenElevation,
};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_ANY, RegGetValueW};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{PCWSTR, w};

use crate::classify;
use crate::pfngrid::{Accumulator, PfnMap, ProcKey, Usage, resolve};
use crate::pfnlayout::{
    PRIVSOURCE_VERSION, PfnRange, PrivSource, SUPERFETCH_MAGIC, SUPERFETCH_MEMORY_RANGES_QUERY,
    SUPERFETCH_PFN_QUERY, SUPERFETCH_PRIVSOURCE_QUERY, SUPERFETCH_VERSION, SYSTEM_EXTENDED_PROCESS_INFORMATION,
    SYSTEM_SUPERFETCH_INFORMATION, SuperfetchInformation, fill_pfn_request, parse_cm_resource_list,
    parse_privsources, parse_ranges, pfn_request_len, read_pfn_entry, wr_u32,
};
use crate::process::{self, ProcessInfo};

const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023_u32 as i32;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
/// Pages per PFN query; smaller batches are tried if the kernel refuses it.
const BATCHES: [usize; 3] = [65_536, 4_096, 256];

/// Set while a scan thread runs, so there is never more than one.
static SCANNING: AtomicBool = AtomicBool::new(false);

/// Whether memwarden runs elevated (as administrator). Token query only.
pub fn is_elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(|| {
        let mut token = HANDLE::default();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                Some((&raw mut elevation).cast()),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
        }
        .is_ok();
        unsafe {
            let _ = CloseHandle(token);
        }
        ok && elevation.TokenIsElevated != 0
    })
}

/// RAM ranges from `HKLM\HARDWARE\RESOURCEMAP\System Resources\Physical Memory`,
/// readable without administrator rights. `None` when missing or unreadable.
pub fn registry_ranges() -> Option<Vec<PfnRange>> {
    let key = w!(r"HARDWARE\RESOURCEMAP\System Resources\Physical Memory");
    let value = w!(".Translated");
    let mut len = 0u32;
    unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key, value, RRF_RT_ANY, None, None, Some(&raw mut len)) }.ok().ok()?;
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, key, value, RRF_RT_ANY, None, Some(buf.as_mut_ptr().cast()), Some(&raw mut len))
    }
    .ok()
    .ok()?;
    let bytes = &as_bytes(&buf)[..len as usize];
    parse_cm_resource_list(bytes).filter(|r| !r.is_empty())
}

/// A finished scan.
pub struct Scan {
    pub map: PfnMap,
    /// Local time the scan finished, "HH:MM:SS".
    pub taken: String,
    pub secs: f64,
    /// Pages whose information was read.
    pub pages: u64,
    /// PFN batches the kernel refused; their pages are shown as not read.
    pub failed_batches: usize,
    /// A virtual machine was running (a guest memory or VM worker process was
    /// listed). Its memory cannot be told apart from the kernel's: pages
    /// outside processes carry no owner, and the use field (driver locked and
    /// so on) is shared with drivers. So this is only a hint for the user.
    pub vm_running: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ScanError {
    /// Another scan is still running.
    Busy,
    NotElevated,
    /// The privilege could not be enabled (not held, or the call failed).
    Privilege(String),
    /// This Windows build rejects the queries (NTSTATUS of the first refusal).
    Unsupported(String),
    /// The scan thread ended without a result.
    Failed,
}

/// Pages done and to do, updated by the scan thread.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 { 0.0 } else { self.done.load(Ordering::Relaxed) as f32 / total as f32 }
    }
}

/// A scan in progress.
pub struct Running {
    pub progress: Arc<Progress>,
    rx: Receiver<Result<Scan, ScanError>>,
}

impl Running {
    /// The result once the scan thread is done.
    pub fn poll(&self) -> Option<Result<Scan, ScanError>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(ScanError::Failed)),
        }
    }
}

/// Starts a scan on its own thread (about two seconds for 32 GB). Call only
/// when the user asks for one.
pub fn start(ctx: egui::Context) -> Result<Running, ScanError> {
    if !is_elevated() {
        return Err(ScanError::NotElevated);
    }
    if SCANNING.swap(true, Ordering::AcqRel) {
        return Err(ScanError::Busy);
    }
    let progress = Arc::new(Progress::default());
    let (tx, rx) = mpsc::channel();
    let p = progress.clone();
    let spawned = std::thread::Builder::new().name("pfnmap".into()).spawn(move || {
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                SCANNING.store(false, Ordering::Release);
            }
        }
        let _done = Done;
        let result = scan(&p, &ctx);
        // The window may have been closed meanwhile; the result is then dropped.
        let _ = tx.send(result);
        ctx.request_repaint();
    });
    if spawned.is_err() {
        SCANNING.store(false, Ordering::Release);
        return Err(ScanError::Failed);
    }
    Ok(Running { progress, rx })
}

fn scan(progress: &Progress, ctx: &egui::Context) -> Result<Scan, ScanError> {
    let started = Instant::now();
    // Dropped at the end of the scan, which puts the privilege back as it was.
    let _privilege = ProfilePrivilege::enable()?;

    let ranges = match superfetch_ranges() {
        Ok(r) => r,
        Err(status) => registry_ranges().ok_or(ScanError::Unsupported(status))?,
    };
    let total: u64 = ranges.iter().map(|r| r.count).sum();
    progress.total.store(total, Ordering::Relaxed);
    let mut procs = process_list();

    let mut acc = Accumulator::for_ranges(&ranges);
    let mut buf = AlignedBuf::new(pfn_request_len(BATCHES[0]));
    let (mut batch, mut failed, mut first_error) = (0usize, 0usize, None);
    for r in &ranges {
        let end = r.base + r.count;
        let mut p = r.base;
        while p < end {
            let n = (end - p).min(BATCHES[batch] as u64) as usize;
            fill_pfn_request(buf.bytes_mut(), p, n);
            let status = superfetch_query(SUPERFETCH_PFN_QUERY, &mut buf, pfn_request_len(n));
            if status < 0 {
                // Retry the same pages with smaller batches before giving up on them.
                if batch + 1 < BATCHES.len() {
                    batch += 1;
                    continue;
                }
                first_error.get_or_insert(status);
                failed += 1;
                acc.add_span(p, n as u64, Usage::NotRead);
            } else {
                let b = buf.bytes();
                for i in 0..n {
                    let (u1, pfn) = read_pfn_entry(b, i);
                    acc.add_page(p + i as u64, pfn, u1);
                }
            }
            p += n as u64;
            progress.done.fetch_add(n as u64, Ordering::Relaxed);
            ctx.request_repaint();
        }
    }
    if acc.pages_read == 0 {
        return Err(ScanError::Unsupported(status_text(first_error.unwrap_or(0))));
    }
    // The list is read before and after: processes that started during the
    // scan are known too. The earlier entry wins when a PID was reused.
    for (pid, l) in process_list() {
        procs.entry(pid).or_insert(l);
    }
    let srcs = privsources().unwrap_or_default();
    let vm_running = procs.values().any(|l| is_vm_running(&l.name));

    let keys: Vec<ProcKey> = procs.iter().map(|(&pid, l)| ProcKey { pid, unique_key: l.unique_key }).collect();
    let res = resolve(&acc.key_pages(), &keys, &srcs);
    let infos: Vec<ProcessInfo> = procs
        .into_iter()
        .map(|(pid, l)| ProcessInfo {
            pid,
            parent_pid: l.parent_pid,
            name: l.name,
            session: Some(l.session),
            stats: Some(l.stats),
            private_ws: Some(l.private_ws),
        })
        .collect();
    let mut names = classify::app_names(&infos);
    for s in srcs.iter().filter(|s| !s.name.is_empty()) {
        names.entry(s.pid).or_insert_with(|| s.name.clone());
    }
    names.entry(4).or_insert_with(|| "System".into());
    let pages = acc.pages_read;
    let map = acc.finish(&res, &names);
    let t = unsafe { GetLocalTime() };
    Ok(Scan {
        map,
        taken: format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond),
        secs: started.elapsed().as_secs_f64(),
        pages,
        failed_batches: failed,
        vm_running,
    })
}

/// Processes that exist only while a virtual machine or container runs:
/// guest memory (`vmmem*`) and the Hyper-V worker (`vmwp.exe`, one per VM).
/// The management services (`vmms.exe`, `vmcompute.exe`, `wslservice.exe`)
/// run without any VM, so they do not count.
fn is_vm_running(name: &str) -> bool {
    classify::is_guest_memory(name) || name.eq_ignore_ascii_case("vmwp.exe")
}

/// `SeProfileSingleProcessPrivilege` enabled on this process's own token;
/// restored to its previous state on drop.
struct ProfilePrivilege {
    token: HANDLE,
    previous: TOKEN_PRIVILEGES,
    changed: bool,
}

impl ProfilePrivilege {
    fn enable() -> Result<Self, ScanError> {
        let fail = |what: &str, e: windows::core::Error| ScanError::Privilege(format!("{what}: {e}"));
        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) }
            .map_err(|e| fail("OpenProcessToken", e))?;
        // Owns the handle from here, so every early return closes it.
        let mut guard = ProfilePrivilege { token, previous: TOKEN_PRIVILEGES::default(), changed: false };
        let mut luid = LUID::default();
        unsafe { LookupPrivilegeValueW(PCWSTR::null(), w!("SeProfileSingleProcessPrivilege"), &mut luid) }
            .map_err(|e| fail("LookupPrivilegeValueW", e))?;
        let new = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
        };
        let mut previous = TOKEN_PRIVILEGES::default();
        let mut len = 0u32;
        unsafe {
            AdjustTokenPrivileges(
                token,
                false,
                Some(&raw const new),
                size_of::<TOKEN_PRIVILEGES>() as u32,
                Some(&raw mut previous),
                Some(&raw mut len),
            )
        }
        .map_err(|e| fail("AdjustTokenPrivileges", e))?;
        // AdjustTokenPrivileges succeeds even when the token lacks the privilege.
        if unsafe { GetLastError() } == ERROR_NOT_ALL_ASSIGNED {
            return Err(ScanError::Privilege("SeProfileSingleProcessPrivilege".into()));
        }
        // PreviousState lists only privileges that actually changed.
        guard.changed = previous.PrivilegeCount > 0;
        guard.previous = previous;
        Ok(guard)
    }
}

impl Drop for ProfilePrivilege {
    fn drop(&mut self) {
        unsafe {
            if self.changed {
                let _ = AdjustTokenPrivileges(self.token, false, Some(&raw const self.previous), 0, None, None);
            }
            let _ = CloseHandle(self.token);
        }
    }
}

/// Byte buffer with 8-byte alignment for the kernel structures.
struct AlignedBuf(Vec<u64>);

impl AlignedBuf {
    fn new(len: usize) -> Self {
        AlignedBuf(vec![0; len.div_ceil(8).max(1)])
    }
    fn len(&self) -> usize {
        self.0.len() * 8
    }
    fn bytes(&self) -> &[u8] {
        as_bytes(&self.0)
    }
    fn bytes_mut(&mut self) -> &mut [u8] {
        let len = self.len();
        unsafe { std::slice::from_raw_parts_mut(self.0.as_mut_ptr().cast(), len) }
    }
}

fn as_bytes(v: &[u64]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), v.len() * 8) }
}

fn status_text(status: i32) -> String {
    format!("0x{:08X}", status as u32)
}

/// `NtQuerySystemInformation(SystemSuperfetchInformation)` with one of the
/// three query classes. Returns the NTSTATUS; the byte count the kernel
/// wanted or wrote goes to `returned`.
fn superfetch_query_len(class: u32, buf: &mut AlignedBuf, len: usize, returned: &mut u32) -> i32 {
    debug_assert!(matches!(
        class,
        SUPERFETCH_PFN_QUERY | SUPERFETCH_PRIVSOURCE_QUERY | SUPERFETCH_MEMORY_RANGES_QUERY
    ));
    let mut info = SuperfetchInformation {
        version: SUPERFETCH_VERSION,
        magic: SUPERFETCH_MAGIC,
        class,
        data: buf.0.as_mut_ptr().cast::<c_void>(),
        length: len.min(buf.len()) as u32,
    };
    unsafe {
        NtQuerySystemInformation(
            SYSTEM_INFORMATION_CLASS(SYSTEM_SUPERFETCH_INFORMATION),
            (&raw mut info).cast(),
            size_of::<SuperfetchInformation>() as u32,
            returned,
        )
    }
    .0
}

fn superfetch_query(class: u32, buf: &mut AlignedBuf, len: usize) -> i32 {
    superfetch_query_len(class, buf, len, &mut 0)
}

/// RAM ranges from Superfetch, V2 first (Windows 10 1803+), then V1.
/// The error is the status of the last refusal.
fn superfetch_ranges() -> Result<Vec<PfnRange>, String> {
    let mut last = String::new();
    for version in [2u32, 1] {
        let mut size = 4096usize;
        for _ in 0..5 {
            let mut buf = AlignedBuf::new(size);
            wr_u32(buf.bytes_mut(), 0, version);
            let mut returned = 0u32;
            let status = superfetch_query_len(SUPERFETCH_MEMORY_RANGES_QUERY, &mut buf, size, &mut returned);
            if status == STATUS_BUFFER_TOO_SMALL {
                size = (returned as usize).max(size * 2);
                continue;
            }
            if status < 0 {
                last = status_text(status);
                break;
            }
            match parse_ranges(buf.bytes(), version) {
                Some(r) if !r.is_empty() => return Ok(r),
                _ => break,
            }
        }
    }
    Err(last)
}

/// Process private sources: PID, short image name and kernel keys per process.
fn privsources() -> Option<Vec<PrivSource>> {
    let mut size = 64 * 1024usize;
    for _ in 0..6 {
        let mut buf = AlignedBuf::new(size);
        wr_u32(buf.bytes_mut(), 0, PRIVSOURCE_VERSION);
        let mut returned = 0u32;
        let status = superfetch_query_len(SUPERFETCH_PRIVSOURCE_QUERY, &mut buf, size, &mut returned);
        if status == STATUS_BUFFER_TOO_SMALL || status == STATUS_INFO_LENGTH_MISMATCH {
            size = (returned as usize).max(size * 2) + 16 * 1024;
            continue;
        }
        if status < 0 {
            return None;
        }
        let returned = if returned > 0 { returned as usize } else { buf.len() };
        return parse_privsources(buf.bytes(), returned);
    }
    None
}

/// The system process list with `UniqueProcessKey`, or without it if the
/// extended class is refused. Image names only: no command line is read.
fn process_list() -> HashMap<u32, process::Listed> {
    let mut size = 0;
    process::read_system_list(SYSTEM_INFORMATION_CLASS(SYSTEM_EXTENDED_PROCESS_INFORMATION), &mut size)
        .or_else(|| process::read_system_list(SystemProcessInformation, &mut size))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_processes_mark_a_running_vm() {
        assert!(is_vm_running("vmmem") && is_vm_running("vmmemWSL") && is_vm_running("VMWP.EXE"));
        assert!(!is_vm_running("vmms.exe") && !is_vm_running("vmcompute.exe") && !is_vm_running("wslservice.exe"));
    }

    /// Needs no administrator rights: the registry outline and the refusal.
    #[test]
    fn registry_outline_and_refusal_without_elevation() {
        if let Some(r) = registry_ranges() {
            let total: u64 = r.iter().map(|x| x.count).sum();
            assert!(total > 0);
            assert!(r.windows(2).all(|w| w[0].base + w[0].count <= w[1].base), "sorted, not overlapping");
        }
        if !is_elevated() {
            let ctx = egui::Context::default();
            assert_eq!(start(ctx).err(), Some(ScanError::NotElevated));
        }
    }

    /// Prints a real scan's figures. Needs an elevated prompt:
    /// `cargo test pfnmap_scan -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn pfnmap_scan_on_this_machine() {
        let running = start(egui::Context::default()).expect("start");
        let scan = loop {
            if let Some(r) = running.poll() {
                break r.expect("scan");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let m = &scan.map;
        println!("{} pages in {:.2} s, {} failed batches, {} cells", scan.pages, scan.secs, scan.failed_batches, m.cells.len());
        for u in Usage::ALL {
            println!("{u:?}: {} MB", (m.totals[u.index()] * 4096) >> 20);
        }
        for (part, pages) in crate::pfngrid::kernel_parts(&m.kernel_uses) {
            println!("  kernel {part:?}: {} MB", (pages * 4096) >> 20);
        }
        println!("owners: {:.1}% by {:?}", m.coverage() * 100.0, m.method);
        for p in m.programs.iter().take(10) {
            println!("{:<28} {:>7} MB  {} processes  {:.2} pages per run", p.name, (p.pages * 4096) >> 20, p.processes, p.pages as f64 / p.runs.max(1) as f64);
        }
    }
}
