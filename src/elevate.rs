//! Restarting memwarden as administrator, only after the user confirms it.
//!
//! The only module that starts a program (tests aside): memwarden's own
//! executable, with the `runas` verb, so Windows shows the User Account
//! Control prompt. It starts nothing else. The only argument it passes is
//! `--after <pid>:<start>`, the old instance, so the new one waits until the
//! old one has exited (and restored lowered priorities) before it opens its
//! window. It reads no other process's command line.
//!
//! Nothing is handed over: history, growth tracking and idle timers live in
//! memory only and start again; language and chart range come back from
//! eframe's storage, which the old instance saves on exit.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use eframe::egui;
use windows::Wdk::System::SystemInformation::SystemProcessInformation;
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, SW_SHOWNORMAL};
use windows::core::{PCWSTR, w};

use crate::process::{self, Instance, Listed};

/// The argument naming the instance to wait for.
pub const AFTER: &str = "--after";
/// How long a new instance waits for the old one before opening anyway.
pub const WAIT: Duration = Duration::from_secs(10);
/// Polling step when the old instance can only be seen in the process list.
const POLL: Duration = Duration::from_millis(100);

/// The value of `--after` for an instance.
fn after_value((pid, start): Instance) -> String {
    format!("{pid}:{start}")
}

/// `<pid>:<start>`, both decimal and non-zero. Anything else is `None`.
fn parse_instance(text: &str) -> Option<Instance> {
    let (pid, start) = text.split_once(':')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(pid) || !digits(start) {
        return None;
    }
    let pid: u32 = pid.parse().ok()?;
    let start: u64 = start.parse().ok()?;
    (pid != 0 && start != 0).then_some((pid, start))
}

/// The instance named by `--after <pid>:<start>` among the arguments (without
/// the program name). Unknown arguments are ignored; a malformed value is
/// ignored and not taken as a value, so it never fails. The last valid one wins.
pub fn parse_after<I, S>(args: I) -> Option<Instance>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<S> = args.into_iter().collect();
    let mut found = None;
    let mut i = 0;
    while i < args.len() {
        if args[i].as_ref() == AFTER
            && let Some(inst) = args.get(i + 1).and_then(|v| v.as_ref().to_str()).and_then(parse_instance)
        {
            found = Some(inst);
            i += 1;
        }
        i += 1;
    }
    found
}

/// How waiting for the previous instance ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waited {
    /// It was running and has exited.
    Exited,
    /// Not running (already gone, PID reused, not memwarden, or ourselves),
    /// or the process list could not be read: nothing to wait for.
    NotFound,
    /// Still running when the time ran out.
    TimedOut,
}

/// Whether the process list has this instance running memwarden's image.
fn is_listed(list: &HashMap<u32, Listed>, (pid, start): Instance, image: &str) -> bool {
    list.get(&pid).is_some_and(|l| l.stats.created == start && l.name.eq_ignore_ascii_case(image))
}

/// Polls `listed` (Some(true) while still there) every `step` until it is
/// gone or `timeout` has been spent sleeping. `None` (list unreadable) stops
/// waiting. Pure apart from the callbacks, so it is unit tested.
fn poll_until_gone(
    mut listed: impl FnMut() -> Option<bool>,
    timeout: Duration,
    step: Duration,
    mut sleep: impl FnMut(Duration),
) -> Waited {
    let mut slept = Duration::ZERO;
    loop {
        match listed() {
            Some(true) => {}
            Some(false) if slept > Duration::ZERO => return Waited::Exited,
            _ => return Waited::NotFound,
        }
        if slept >= timeout {
            return Waited::TimedOut;
        }
        let nap = step.min(timeout - slept);
        sleep(nap);
        slept += nap;
    }
}

/// Waits until the previous memwarden instance has exited, at most `timeout`.
///
/// Only waits on a process that is the given instance (PID and start time)
/// and runs the same image as this one, never on itself. It is opened through
/// `process::open_instance` with `SYNCHRONIZE` only; when it cannot be opened
/// (for example the new instance runs as another administrator account), the
/// system process list is polled instead.
pub fn wait_for_exit(prev: Instance, timeout: Duration) -> Waited {
    if process::current_instance() == Some(prev) {
        return Waited::NotFound;
    }
    let Some(image) = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
    else {
        return Waited::NotFound;
    };
    let mut size = 0usize;
    let mut listed = || process::read_system_list(SystemProcessInformation, &mut size).map(|l| is_listed(&l, prev, &image));
    if listed() != Some(true) {
        return Waited::NotFound;
    }
    if let Some(handle) = process::open_instance(prev, PROCESS_SYNCHRONIZE) {
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
        match unsafe { WaitForSingleObject(handle.raw(), ms) } {
            WAIT_OBJECT_0 => return Waited::Exited,
            WAIT_TIMEOUT => return Waited::TimedOut,
            _ => {}
        }
    }
    poll_until_gone(listed, timeout, POLL, std::thread::sleep)
}

/// Why the restart did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The user answered No in the User Account Control prompt.
    Cancelled,
    /// Any other error, with the system's message.
    Error(String),
}

/// A restart request: the UAC prompt runs on its own thread so the window
/// keeps drawing (`ShellExecuteExW` blocks until the prompt is answered).
pub struct Relaunch {
    rx: Receiver<Result<(), Failure>>,
}

impl Relaunch {
    /// Starts memwarden's own executable as administrator. Call only after
    /// the user confirmed it.
    pub fn start(ctx: &egui::Context) -> Self {
        let owner = own_foreground_window();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("elevate".into())
            .spawn(move || {
                let _ = tx.send(relaunch(owner));
                ctx.request_repaint();
            })
            .map_or_else(
                |e| {
                    let (tx, rx) = mpsc::channel();
                    let _ = tx.send(Err(Failure::Error(e.to_string())));
                    Self { rx }
                },
                |_| Self { rx },
            )
    }

    /// The result once the prompt was answered and the new instance started.
    pub fn poll(&self) -> Option<Result<(), Failure>> {
        self.rx.try_recv().ok()
    }
}

/// memwarden's window if it is in front (the user just clicked in it), as
/// the owner of the UAC prompt so the prompt does not open behind it.
/// Passed between threads as a number.
fn own_foreground_window() -> Option<isize> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid == std::process::id()).then_some(hwnd.0 as isize)
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn relaunch(owner: Option<isize>) -> Result<(), Failure> {
    let exe = std::env::current_exe().map_err(|e| Failure::Error(e.to_string()))?;
    let me = process::current_instance().ok_or_else(|| Failure::Error("GetProcessTimes".into()))?;
    let file = wide(exe.as_os_str());
    let params = wide(OsStr::new(&format!("{AFTER} {}", after_value(me))));
    let dir = exe.parent().map(|d| wide(d.as_os_str()));
    // The shell may hand the request to COM objects; NOASYNC because this
    // thread ends right after the call.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        hwnd: HWND(owner.unwrap_or(0) as *mut _),
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    let result = unsafe { ShellExecuteExW(&mut info) };
    if com {
        unsafe { CoUninitialize() };
    }
    result.map_err(|e| {
        if e.code() == ERROR_CANCELLED.to_hresult() {
            Failure::Cancelled
        } else {
            Failure::Error(format!("{} (0x{:08X})", e.message().trim(), e.code().0 as u32))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use std::time::Instant;

    #[test]
    fn after_round_trips() {
        let inst = (4242, 134_000_000_000_000_000);
        let value = after_value(inst);
        assert_eq!(value, "4242:134000000000000000");
        assert_eq!(parse_after([AFTER, value.as_str()]), Some(inst));
    }

    #[test]
    fn parse_after_ignores_unknown_and_malformed() {
        assert_eq!(parse_after::<[&str; 0], &str>([]), None);
        assert_eq!(parse_after(["--verbose", "x"]), None);
        assert_eq!(parse_after(["--verbose", AFTER, "12:34", "extra"]), Some((12, 34)));
        // Missing or malformed values never fail and are not taken as values.
        for bad in ["", "12", "12:", ":34", "0:34", "12:0", "-1:34", "+12:34", "12:34:56", "a:b", " 12:34", "99999999999:1"]
        {
            assert_eq!(parse_after([AFTER, bad]), None, "{bad:?}");
        }
        assert_eq!(parse_after([AFTER]), None);
        assert_eq!(parse_after([AFTER, AFTER, "5:6"]), Some((5, 6)));
        assert_eq!(parse_after([AFTER, "bad", "--other", AFTER, "7:8"]), Some((7, 8)));
        assert_eq!(parse_after([AFTER, "1:2", AFTER, "3:4"]), Some((3, 4)));
        assert_eq!(parse_after(["--after=1:2"]), None);
    }

    #[test]
    fn parse_after_skips_non_unicode() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        let broken = OsString::from_wide(&[0xD800, b'1' as u16]);
        assert_eq!(parse_after([OsString::from(AFTER), broken]), None);
    }

    fn scripted(seq: &[Option<bool>]) -> impl FnMut() -> Option<bool> + '_ {
        let mut i = 0;
        move || {
            let v = seq[i.min(seq.len() - 1)];
            i += 1;
            v
        }
    }

    #[test]
    fn polling_outcomes() {
        let step = Duration::from_millis(100);
        let timeout = Duration::from_millis(350);
        let mut naps = Vec::new();
        let r = poll_until_gone(scripted(&[Some(true), Some(true), Some(false)]), timeout, step, |d| naps.push(d));
        assert_eq!(r, Waited::Exited);
        assert_eq!(naps.len(), 2);

        let mut naps = Vec::new();
        let r = poll_until_gone(scripted(&[Some(true)]), timeout, step, |d| naps.push(d));
        assert_eq!(r, Waited::TimedOut);
        assert_eq!(naps.iter().sum::<Duration>(), timeout);
        assert_eq!(naps.last(), Some(&Duration::from_millis(50)));

        assert_eq!(poll_until_gone(scripted(&[Some(false)]), timeout, step, |_| {}), Waited::NotFound);
        assert_eq!(poll_until_gone(scripted(&[None]), timeout, step, |_| {}), Waited::NotFound);
        // Unreadable list while waiting: stop rather than wait blindly.
        assert_eq!(poll_until_gone(scripted(&[Some(true), None]), timeout, step, |_| {}), Waited::NotFound);
        // Zero timeout: one look only.
        assert_eq!(poll_until_gone(scripted(&[Some(true)]), Duration::ZERO, step, |_| {}), Waited::TimedOut);
    }

    #[test]
    fn listed_needs_pid_start_and_image() {
        let mut size = 0;
        let list = process::read_system_list(SystemProcessInformation, &mut size).expect("process list");
        let me = process::current_instance().expect("own instance");
        let image = list[&me.0].name.clone();
        assert!(is_listed(&list, me, &image));
        assert!(is_listed(&list, me, &image.to_uppercase()));
        assert!(!is_listed(&list, (me.0, me.1 + 1), &image));
        assert!(!is_listed(&list, me, "notepad.exe"));
    }

    #[test]
    fn never_waits_on_itself_or_a_stranger() {
        let me = process::current_instance().expect("own instance");
        let t = Instant::now();
        assert_eq!(wait_for_exit(me, Duration::from_secs(5)), Waited::NotFound);
        assert_eq!(wait_for_exit((me.0, me.1 + 1), Duration::from_secs(5)), Waited::NotFound);
        // A child running another image (cmd.exe) is not waited for either.
        let mut child = Command::new("cmd")
            .args(["/c", "ping -n 30 127.0.0.1 >nul"])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()
            .unwrap();
        let mut size = 0;
        let list = process::read_system_list(SystemProcessInformation, &mut size).unwrap();
        let start = list[&child.id()].stats.created;
        assert_eq!(wait_for_exit((child.id(), start), Duration::from_secs(5)), Waited::NotFound);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    const SLEEP_ENV: &str = "MEMWARDEN_TEST_ELEVATE_SLEEP";

    /// Child for `waits_for_a_previous_instance`: the test binary is the same
    /// image as `current_exe`, so it stands in for an old memwarden.
    #[test]
    fn sleeping_child() {
        if std::env::var_os(SLEEP_ENV).is_some() {
            std::thread::sleep(Duration::from_secs(30));
        }
    }

    fn spawn_same_image() -> (std::process::Child, Instance) {
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "elevate::tests::sleeping_child", "--test-threads", "1"])
            .env(SLEEP_ENV, "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .unwrap();
        let pid = child.id();
        let mut size = 0;
        let start = process::read_system_list(SystemProcessInformation, &mut size).unwrap()[&pid].stats.created;
        (child, (pid, start))
    }

    #[test]
    fn waits_for_a_previous_instance() {
        let (mut child, inst) = spawn_same_image();
        assert_eq!(wait_for_exit(inst, Duration::from_millis(300)), Waited::TimedOut);
        let killer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            child.kill().unwrap();
            child.wait().unwrap();
        });
        let t = Instant::now();
        assert_eq!(wait_for_exit(inst, Duration::from_secs(10)), Waited::Exited);
        assert!(t.elapsed() < Duration::from_secs(5));
        killer.join().unwrap();
        // Gone now; the same PID and start time are not waited for again.
        assert_eq!(wait_for_exit(inst, Duration::from_secs(10)), Waited::NotFound);
    }
}
