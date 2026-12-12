//! Per-process data from Win32 (read-only access rights only).

use std::collections::{HashMap, HashSet};

use windows::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS, SystemProcessInformation,
};
use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
use windows::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, STATUS_INFO_LENGTH_MISMATCH, STILL_ACTIVE, UNICODE_STRING,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, GetProcessIoCounters, GetProcessTimes, IO_COUNTERS, OpenProcess, PROCESS_ACCESS_RIGHTS,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::classify;

/// Process instance: PID plus start time, so a reused PID is never touched.
pub type Instance = (u32, u64);

/// Process handle closed on drop.
pub struct OwnedProcess(HANDLE);

impl OwnedProcess {
    pub fn raw(&self) -> HANDLE {
        self.0
    }

    #[cfg(test)]
    pub fn from_raw(handle: HANDLE) -> Self {
        Self(handle)
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Opens a process with `access` (plus limited query) only if it is still
/// the same instance, so a reused PID is never acted on.
pub fn open_instance(inst: Instance, access: PROCESS_ACCESS_RIGHTS) -> Option<OwnedProcess> {
    let (pid, created) = inst;
    let process = OwnedProcess(unsafe { OpenProcess(access | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    let (mut c, mut e, mut k, mut u) = Default::default();
    unsafe { GetProcessTimes(process.raw(), &mut c, &mut e, &mut k, &mut u) }.ok()?;
    (ticks(c) == created).then_some(process)
}

/// memwarden's own process instance (PID and start time).
pub fn current_instance() -> Option<Instance> {
    let (mut c, mut e, mut k, mut u) = Default::default();
    // The pseudo handle of the current process needs no closing.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) }.ok()?;
    Some((std::process::id(), ticks(c)))
}

/// Whether the instance is still running. An exited process can still be
/// opened while handles to it remain, so its exit code is checked too.
pub fn is_running(inst: Instance) -> bool {
    let Some(process) = open_instance(inst, PROCESS_QUERY_LIMITED_INFORMATION) else {
        return false;
    };
    let mut code = 0u32;
    unsafe { GetExitCodeProcess(process.raw(), &mut code) }.is_ok() && code == STILL_ACTIVE.0 as u32
}

/// Current working set of an open process, in bytes.
pub fn working_set(process: &OwnedProcess) -> Option<u64> {
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    unsafe { GetProcessMemoryInfo(process.raw(), &mut pmc, pmc.cb) }.ok()?;
    Some(pmc.WorkingSetSize as u64)
}

pub struct ProcessInfo {
    pub pid: u32,
    pub parent_pid: u32,
    pub name: String,
    /// Terminal Services session; session 0 hosts services.
    pub session: Option<u32>,
    /// `None` when the process cannot be opened (protected or higher privilege).
    pub stats: Option<ProcStats>,
    /// Private working set from the system process list: pages only this
    /// process uses that are in RAM now. Read for every process, openable or
    /// not, for the memory composition bar only; `None` when the list could
    /// not be read or did not have this process.
    pub private_ws: Option<u64>,
}

pub struct ProcStats {
    pub private: u64,
    pub working_set: u64,
    /// Start time in FILETIME ticks; together with the PID it identifies one process instance.
    pub created: u64,
    /// Kernel + user CPU time in 100 ns units.
    pub cpu_time: u64,
    /// Bytes moved by read, write and other I/O operations.
    pub io_bytes: u64,
    /// Chromium-style child process (`--type=` argument), as spawned by Electron and CEF apps.
    pub chromium_child: bool,
    /// Read from the system process list because the process could not be
    /// opened (virtual machine processes for a non-administrator).
    pub listed: bool,
}

/// Enumerates processes, caching per-instance facts that never change.
#[derive(Default)]
pub struct Collector {
    chromium_child: HashMap<(u32, u64), bool>,
    /// Buffer size the last system process list needed, to skip retries.
    list_size: usize,
}

impl Collector {
    pub fn list(&mut self) -> windows::core::Result<Vec<ProcessInfo>> {
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)? };
        let mut out = Vec::new();
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) }.is_ok();
        while ok {
            let pid = entry.th32ProcessID;
            // PID 0 is the idle pseudo-process, not a real program.
            if pid != 0 {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let mut session = 0;
                out.push(ProcessInfo {
                    pid,
                    parent_pid: entry.th32ParentProcessID,
                    name: String::from_utf16_lossy(&entry.szExeFile[..len]),
                    session: unsafe { ProcessIdToSessionId(pid, &mut session) }.ok().map(|_| session),
                    stats: self.stats_of(pid),
                    private_ws: None,
                });
            }
            ok = unsafe { Process32NextW(snap, &mut entry) }.is_ok();
        }
        unsafe { CloseHandle(snap)? };

        // Read once per sample: it gives every process's private working set
        // (composition bar) and the figures of virtual machine processes,
        // which deny even a limited query to a normal user.
        if let Some(listed) = self.system_list() {
            fill_from_list(&mut out, listed);
        }

        // Forget processes that have exited.
        let alive: HashSet<(u32, u64)> =
            out.iter().filter_map(|p| p.stats.as_ref().map(|s| (p.pid, s.created))).collect();
        self.chromium_child.retain(|key, _| alive.contains(key));
        Ok(out)
    }

    fn stats_of(&mut self, pid: u32) -> Option<ProcStats> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let stats = self.read_stats(handle, pid);
        unsafe {
            let _ = CloseHandle(handle);
        }
        stats
    }

    fn read_stats(&mut self, handle: HANDLE, pid: u32) -> Option<ProcStats> {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        unsafe { GetProcessMemoryInfo(handle, &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS, pmc.cb) }.ok()?;

        let (mut created, mut exited, mut kernel, mut user) = Default::default();
        unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
        let created = ticks(created);

        let mut io = IO_COUNTERS::default();
        let io_bytes = match unsafe { GetProcessIoCounters(handle, &mut io) } {
            Ok(()) => io.ReadTransferCount + io.WriteTransferCount + io.OtherTransferCount,
            Err(_) => 0,
        };

        let chromium_child =
            *self.chromium_child.entry((pid, created)).or_insert_with(|| has_chromium_type_flag(handle));

        Some(ProcStats {
            private: pmc.PrivateUsage as u64,
            working_set: pmc.WorkingSetSize as u64,
            created,
            cpu_time: ticks(kernel) + ticks(user),
            io_bytes,
            chromium_child,
            listed: false,
        })
    }

    /// Every process from `NtQuerySystemInformation`, keyed by PID. Read-only:
    /// no process is opened.
    pub(crate) fn system_list(&mut self) -> Option<HashMap<u32, Listed>> {
        read_system_list(SystemProcessInformation, &mut self.list_size)
    }
}

/// Reads the system process list with `class` (`SystemProcessInformation`,
/// or `SystemExtendedProcessInformation` whose entries also carry
/// `UniqueProcessKey`). `size` is the buffer size to start from and is
/// updated to what the list needed. Read-only: no process is opened.
pub(crate) fn read_system_list(class: SYSTEM_INFORMATION_CLASS, size: &mut usize) -> Option<HashMap<u32, Listed>> {
    let mut want = (*size).max(256 * 1024);
    for _ in 0..4 {
        // u64 elements keep the entries aligned.
        let mut buf = vec![0u64; want.div_ceil(8)];
        let mut needed = 0u32;
        let status =
            unsafe { NtQuerySystemInformation(class, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut needed) };
        if status == STATUS_INFO_LENGTH_MISMATCH {
            // Processes may start before the next call; leave some room.
            want = (needed as usize).max(want) + 64 * 1024;
            continue;
        }
        if status.is_err() {
            return None;
        }
        *size = needed as usize + 64 * 1024;
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), buf.len() * 8) };
        return Some(parse_process_list(bytes, bytes.as_ptr() as usize));
    }
    None
}

/// Unopenable virtual machine process: the only kind filled in from the system list.
fn needs_listing(p: &ProcessInfo) -> bool {
    p.stats.is_none() && classify::is_virtual_machine(&p.name)
}

/// Takes every process's private working set from the system process list,
/// and fills in the other figures of unopenable virtual machine processes
/// only; other unreadable processes stay unread. The name must match too, in
/// case the PID was reused between the two snapshots.
fn fill_from_list(procs: &mut [ProcessInfo], mut listed: HashMap<u32, Listed>) {
    for p in procs.iter_mut() {
        let Some(l) = listed.remove(&p.pid).filter(|l| l.name.eq_ignore_ascii_case(&p.name)) else {
            continue;
        };
        p.private_ws = Some(l.private_ws);
        if needs_listing(p) {
            p.session = p.session.or(Some(l.session));
            p.stats = Some(l.stats);
        }
    }
}

/// One entry of the system process list.
pub(crate) struct Listed {
    pub name: String,
    /// `InheritedFromUniqueProcessId`: the PID of the process that started it.
    pub parent_pid: u32,
    /// `UniqueProcessKey`; filled in by `SystemExtendedProcessInformation` only.
    pub unique_key: u64,
    pub session: u32,
    pub stats: ProcStats,
    /// Private working set in bytes.
    pub private_ws: u64,
}

/// Byte offsets within a `SYSTEM_PROCESS_INFORMATION` entry. Documented fields
/// come from the windows crate's definition. The private working set and the
/// start and CPU times sit in its `Reserved1` and the I/O byte counts in
/// `Reserved7`; that layout has been the same since Windows Vista (the private
/// working set since Windows 7) and is what Task Manager and `Get-Process` read.
mod spi {
    use std::mem::offset_of;

    use windows::Win32::Foundation::UNICODE_STRING;

    use super::SYSTEM_PROCESS_INFORMATION as Spi;

    pub const SIZE: usize = size_of::<Spi>();
    pub const NEXT: usize = offset_of!(Spi, NextEntryOffset);
    /// WorkingSetPrivateSize: the first 8 bytes of `Reserved1`.
    pub const PRIVATE_WS: usize = offset_of!(Spi, Reserved1);
    /// CreateTime, UserTime, KernelTime: after WorkingSetPrivateSize,
    /// HardFaultCount, NumberOfThreadsHighWatermark and CycleTime.
    pub const CREATE_TIME: usize = offset_of!(Spi, Reserved1) + 24;
    pub const USER_TIME: usize = CREATE_TIME + 8;
    pub const KERNEL_TIME: usize = CREATE_TIME + 16;
    pub const NAME_LEN: usize = offset_of!(Spi, ImageName) + offset_of!(UNICODE_STRING, Length);
    pub const NAME_PTR: usize = offset_of!(Spi, ImageName) + offset_of!(UNICODE_STRING, Buffer);
    pub const PID: usize = offset_of!(Spi, UniqueProcessId);
    /// InheritedFromUniqueProcessId (`Reserved2`).
    pub const PARENT: usize = offset_of!(Spi, Reserved2);
    /// UniqueProcessKey (`Reserved3`), right after HandleCount and SessionId.
    pub const UNIQUE_KEY: usize = offset_of!(Spi, Reserved3);
    pub const SESSION: usize = offset_of!(Spi, SessionId);
    pub const WORKING_SET: usize = offset_of!(Spi, WorkingSetSize);
    /// Commit charge, the same figure as `PrivateUsage` from `GetProcessMemoryInfo`.
    pub const PRIVATE: usize = offset_of!(Spi, PagefileUsage);
    /// Read, write and other transfer counts, after the three operation counts.
    pub const IO_BYTES: usize = offset_of!(Spi, Reserved7) + 24;
}

fn bytes_at<const N: usize>(buf: &[u8], at: usize) -> Option<[u8; N]> {
    buf.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn u32_at(buf: &[u8], at: usize) -> Option<u32> {
    bytes_at(buf, at).map(u32::from_ne_bytes)
}

fn u64_at(buf: &[u8], at: usize) -> Option<u64> {
    bytes_at(buf, at).map(u64::from_ne_bytes)
}

fn usize_at(buf: &[u8], at: usize) -> Option<usize> {
    bytes_at(buf, at).map(usize::from_ne_bytes)
}

/// Walks a `SystemProcessInformation` buffer. `base` is the address the
/// buffer had when it was filled, since image names point into it. Entries
/// that run past the end, and names outside the buffer, are skipped.
pub(crate) fn parse_process_list(buf: &[u8], base: usize) -> HashMap<u32, Listed> {
    let mut out = HashMap::new();
    let mut at = 0usize;
    while let Some(entry) = buf.get(at..at.saturating_add(spi::SIZE)) {
        if let Some(listed) = parse_entry(buf, entry, base) {
            // PID 0 is the idle pseudo-process.
            if listed.0 != 0 {
                out.insert(listed.0, listed.1);
            }
        }
        match u32_at(entry, spi::NEXT) {
            Some(next) if next as usize >= spi::SIZE => at += next as usize,
            _ => break,
        }
    }
    out
}

fn parse_entry(buf: &[u8], entry: &[u8], base: usize) -> Option<(u32, Listed)> {
    let pid = u32::try_from(usize_at(entry, spi::PID)?).ok()?;
    let name_len = usize::from(u16::from_ne_bytes(bytes_at(entry, spi::NAME_LEN)?));
    let name_ptr = usize_at(entry, spi::NAME_PTR)?;
    let name = if name_ptr == 0 {
        String::new()
    } else {
        let start = name_ptr.checked_sub(base)?;
        let raw = buf.get(start..start.checked_add(name_len)?)?;
        let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|&c| u16::from_ne_bytes(c)).collect();
        String::from_utf16_lossy(&units)
    };
    let io = spi::IO_BYTES;
    let stats = ProcStats {
        private: usize_at(entry, spi::PRIVATE)? as u64,
        working_set: usize_at(entry, spi::WORKING_SET)? as u64,
        created: u64_at(entry, spi::CREATE_TIME)?,
        cpu_time: u64_at(entry, spi::USER_TIME)?.saturating_add(u64_at(entry, spi::KERNEL_TIME)?),
        io_bytes: u64_at(entry, io)?.saturating_add(u64_at(entry, io + 8)?).saturating_add(u64_at(entry, io + 16)?),
        chromium_child: false,
        listed: true,
    };
    let private_ws = u64_at(entry, spi::PRIVATE_WS)?;
    let parent_pid = u32::try_from(usize_at(entry, spi::PARENT)?).unwrap_or(0);
    let unique_key = usize_at(entry, spi::UNIQUE_KEY)? as u64;
    Some((pid, Listed { name, parent_pid, unique_key, session: u32_at(entry, spi::SESSION)?, stats, private_ws }))
}

fn ticks(t: FILETIME) -> u64 {
    (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64
}

/// Checks the command line for Chromium's `--type=` switch.
/// The command line can hold tokens or private paths, so it is only scanned
/// here and dropped; it is never stored, logged or displayed.
fn has_chromium_type_flag(handle: HANDLE) -> bool {
    let mut len = 0u32;
    unsafe {
        let _ = NtQueryInformationProcess(handle, ProcessCommandLineInformation, std::ptr::null_mut(), 0, &mut len);
    }
    if len == 0 {
        return false;
    }
    // u64 elements keep the buffer aligned for the UNICODE_STRING header.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    let status = unsafe {
        NtQueryInformationProcess(handle, ProcessCommandLineInformation, buf.as_mut_ptr().cast(), len, &mut len)
    };
    if status.0 < 0 {
        return false;
    }
    let text = unsafe { &*(buf.as_ptr() as *const UNICODE_STRING) };
    if text.Buffer.is_null() {
        return false;
    }
    let chars = unsafe { std::slice::from_raw_parts(text.Buffer.0, text.Length as usize / 2) };
    let needle: Vec<u16> = "--type=".encode_utf16().collect();
    chars.windows(needle.len()).any(|w| w == needle.as_slice())
}

/// Process owning the foreground window, if any.
pub fn foreground_pid() -> Option<u32> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Address the fake buffers pretend to have been filled at.
    const BASE: usize = 0x7000_0000;

    struct Fake {
        pid: usize,
        name: &'static str,
        created: u64,
        user: u64,
        kernel: u64,
        private: usize,
        working_set: usize,
        private_ws: u64,
    }

    fn put(buf: &mut [u8], at: usize, bytes: &[u8]) {
        buf[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// Lays entries out like the kernel does: each followed by its name.
    fn buffer(entries: &[Fake]) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut starts = Vec::new();
        for e in entries {
            let at = buf.len();
            starts.push(at);
            buf.resize(at + spi::SIZE, 0);
            let name: Vec<u8> = e.name.encode_utf16().flat_map(u16::to_ne_bytes).collect();
            put(&mut buf, at + spi::PID, &e.pid.to_ne_bytes());
            put(&mut buf, at + spi::SESSION, &3u32.to_ne_bytes());
            put(&mut buf, at + spi::CREATE_TIME, &e.created.to_ne_bytes());
            put(&mut buf, at + spi::USER_TIME, &e.user.to_ne_bytes());
            put(&mut buf, at + spi::KERNEL_TIME, &e.kernel.to_ne_bytes());
            put(&mut buf, at + spi::PRIVATE, &e.private.to_ne_bytes());
            put(&mut buf, at + spi::WORKING_SET, &e.working_set.to_ne_bytes());
            put(&mut buf, at + spi::PRIVATE_WS, &e.private_ws.to_ne_bytes());
            put(&mut buf, at + spi::PARENT, &(e.pid / 2).to_ne_bytes());
            put(&mut buf, at + spi::UNIQUE_KEY, &(e.pid + 0x100).to_ne_bytes());
            for (i, n) in [1u64, 2, 3, 10, 20, 30].iter().enumerate() {
                put(&mut buf, at + spi::IO_BYTES - 24 + i * 8, &n.to_ne_bytes());
            }
            if !name.is_empty() {
                put(&mut buf, at + spi::NAME_LEN, &(name.len() as u16).to_ne_bytes());
                let name_at = BASE + buf.len();
                put(&mut buf, at + spi::NAME_PTR, &name_at.to_ne_bytes());
                buf.extend_from_slice(&name);
            }
            // Entries start on 8-byte boundaries.
            buf.resize(buf.len().next_multiple_of(8), 0);
        }
        for pair in starts.windows(2) {
            put(&mut buf, pair[0] + spi::NEXT, &((pair[1] - pair[0]) as u32).to_ne_bytes());
        }
        buf
    }

    fn fake(pid: usize, name: &'static str) -> Fake {
        Fake { pid, name, created: 1000 + pid as u64, user: 5, kernel: 7, private: 900 << 20, working_set: 40 << 20, private_ws: 30 << 20 }
    }

    #[test]
    fn parses_every_entry_of_the_list() {
        let buf = buffer(&[fake(0, ""), fake(4, "System"), fake(36912, "vmmem")]);
        let list = parse_process_list(&buf, BASE);
        assert_eq!(list.len(), 2, "the idle pseudo-process is skipped");
        let vm = &list[&36912];
        assert_eq!(vm.name, "vmmem");
        assert_eq!(vm.session, 3);
        assert_eq!(vm.stats.created, 1000 + 36912);
        assert_eq!(vm.stats.cpu_time, 12, "user + kernel time");
        assert_eq!(vm.stats.private, 900 << 20);
        assert_eq!(vm.stats.working_set, 40 << 20);
        assert_eq!(vm.private_ws, 30 << 20);
        assert_eq!((vm.parent_pid, vm.unique_key), (36912 / 2, 36912 + 0x100));
        assert_eq!(vm.stats.io_bytes, 60, "transfer counts only, not operation counts");
        assert!(vm.stats.listed);
        assert!(!vm.stats.chromium_child);
        assert_eq!(list[&4].name, "System");
    }

    #[test]
    fn malformed_lists_are_cut_short_safely() {
        let buf = buffer(&[fake(4, "System"), fake(8, "vmmem")]);
        // Truncated inside the second entry: only the first is read.
        let second = u32_at(&buf, spi::NEXT).unwrap() as usize;
        let list = parse_process_list(&buf[..second + spi::SIZE / 2], BASE);
        assert_eq!(list.keys().copied().collect::<Vec<_>>(), [4]);
        // A name pointing outside the buffer drops that entry.
        assert!(parse_process_list(&buf, BASE + 4096).is_empty());
        // An offset shorter than an entry would loop; reading stops instead.
        let mut looping = buf.clone();
        put(&mut looping, spi::NEXT, &8u32.to_ne_bytes());
        assert_eq!(parse_process_list(&looping, BASE).len(), 1);
        assert!(parse_process_list(&[], BASE).is_empty());
    }

    fn info(pid: u32, name: &str, stats: Option<ProcStats>) -> ProcessInfo {
        ProcessInfo { pid, parent_pid: 4, name: name.into(), session: None, stats, private_ws: None }
    }

    fn listed(name: &str, private: u64) -> Listed {
        let stats = ProcStats {
            private,
            working_set: 1,
            created: 2,
            cpu_time: 3,
            io_bytes: 4,
            chromium_child: false,
            listed: true,
        };
        Listed { name: name.into(), parent_pid: 0, unique_key: 0, session: 0, stats, private_ws: private / 2 }
    }

    #[test]
    fn only_unopenable_vm_processes_are_filled_in() {
        let readable = ProcStats {
            private: 7,
            working_set: 7,
            created: 7,
            cpu_time: 7,
            io_bytes: 7,
            chromium_child: false,
            listed: false,
        };
        let mut procs = [
            info(10, "vmmem", None),
            info(11, "vmwp.exe", Some(readable)),
            info(12, "MsMpEng.exe", None),
            info(13, "vmmemWSL", None),
        ];
        let list = HashMap::from([
            (10, listed("vmmem", 900)),
            (11, listed("vmwp.exe", 1)),
            (12, listed("MsMpEng.exe", 1)),
            (13, listed("notepad.exe", 1)),
        ]);
        fill_from_list(&mut procs, list);
        let vm = procs[0].stats.as_ref().unwrap();
        assert!(vm.listed);
        assert_eq!(vm.private, 900);
        assert_eq!(procs[0].session, Some(0));
        assert!(!procs[1].stats.as_ref().unwrap().listed, "readable processes keep their own figures");
        assert!(procs[2].stats.is_none(), "other unreadable processes stay unread");
        assert!(procs[3].stats.is_none(), "a reused PID with another name is not taken");
        // The private working set is taken for every process whose name matches.
        assert_eq!(procs.iter().map(|p| p.private_ws).collect::<Vec<_>>(), [Some(450), Some(0), Some(0), None]);
    }

    /// Diagnostic against this machine, like the audio one:
    /// `cargo test vm_processes -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn vm_processes_on_this_machine() {
        let procs = Collector::default().list().unwrap();
        let filled = procs.iter().filter(|p| p.stats.as_ref().is_some_and(|s| s.listed)).count();
        let (apps, denied) = classify::group(&procs);
        for a in apps.iter().filter(|a| a.category == classify::Category::VirtualMachine) {
            for d in &a.procs {
                let mb = |b: u64| b as f64 / 1048576.0;
                let (private, ws) = (mb(d.private), mb(d.working_set));
                println!("{:<16} pid {:>6} private {private:>8.1} MB  working set {ws:>8.1} MB  listed {}", a.name, d.pid, d.listed);
            }
        }
        println!("filled from the list: {filled}; unreadable: {denied} (would be {} without it)", denied + filled);
    }

    #[test]
    fn real_list_matches_get_process_times() {
        let me = std::process::id();
        let list = Collector::default().system_list().expect("system process list");
        assert!(list.len() > 10);
        let own = &list[&me];
        assert!(own.name.to_ascii_lowercase().ends_with(".exe"), "{}", own.name);
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, me) }.unwrap();
        let (mut c, mut e, mut k, mut u) = Default::default();
        unsafe { GetProcessTimes(handle, &mut c, &mut e, &mut k, &mut u) }.unwrap();
        unsafe { CloseHandle(handle) }.unwrap();
        assert_eq!(own.stats.created, ticks(c), "start time sits where expected");
        assert!(own.stats.cpu_time > 0 && own.stats.cpu_time <= ticks(k) + ticks(u));
        assert!(own.stats.private > 0 && own.stats.working_set > 0);
    }

    /// The private working set's position, checked against
    /// `PROCESS_MEMORY_COUNTERS_EX2` for this process. Both are read a moment
    /// apart, so they only have to agree closely.
    #[test]
    fn real_list_private_working_set_matches_memory_counters() {
        use windows::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS_EX2;
        let me = std::process::id();
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, me) }.unwrap();
        let read = || {
            let mut pmc = PROCESS_MEMORY_COUNTERS_EX2 {
                cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
                ..Default::default()
            };
            unsafe { GetProcessMemoryInfo(handle, &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS, pmc.cb) }.unwrap();
            pmc.PrivateWorkingSetSize as u64
        };
        let before = read();
        let list = Collector::default().system_list().expect("system process list");
        let after = read();
        unsafe { CloseHandle(handle) }.unwrap();
        let own = &list[&me];
        let (lo, hi) = (before.min(after), before.max(after));
        let slack = 4 << 20;
        assert!(own.private_ws > 0 && own.private_ws <= own.stats.working_set);
        assert!(
            own.private_ws + slack >= lo && own.private_ws <= hi + slack,
            "list {} vs counters {before}..{after}",
            own.private_ws
        );
    }
}
