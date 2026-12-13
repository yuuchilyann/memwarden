//! "Close to the notification area" (M12): the notification area icon and
//! the close decision.
//!
//! This is the only module that calls `Shell_NotifyIconW`. It creates one
//! hidden window of its own on its own thread, only to receive the icon's
//! clicks and Explorer's `TaskbarCreated` broadcast; clicks reach the UI as
//! [`Event`]s through a channel. It touches no other process, and writes no
//! registry value or file. The icon is shown only while memwarden's window
//! is hidden.
//!
//! [`Gate`] is the close decision as plain logic: the window's X either
//! exits (the setting is off, or the user chose Exit), hides the window, or
//! first explains once that memwarden keeps running.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use eframe::egui;
use rust_i18n::t;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_SELECT,
    NOTIFY_ICON_MESSAGE, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DispatchMessageW, GetMessageW, GetSystemMetrics, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LoadIconW,
    LoadImageW, MF_STRING, MSG, MSGFLT_ALLOW, PostMessageW, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON,
    SM_CYSMICON, SetForegroundWindow, SetMenuDefaultItem, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage,
    WINDOW_EX_STYLE, WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_OVERLAPPED,
};
use windows::core::{HSTRING, PCWSTR, w};

// ---------- the close decision ----------

/// What to do with a close request of the main window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnClose {
    /// Let it close: `on_exit` writes the journal's closing record and
    /// restores lowered priorities.
    Exit,
    /// Cancel the close and keep the window as it is.
    Cancel,
    /// Cancel the close and hide the window to the notification area.
    Hide,
}

/// The close-to-notification-area setting and where the window stands.
#[derive(Debug, Default)]
pub struct Gate {
    /// "Close to notification area" is checked.
    pub enabled: bool,
    /// The one-time explanation was shown and accepted.
    pub hinted: bool,
    hint_open: bool,
    hidden: bool,
    quitting: bool,
}

impl Gate {
    pub fn new(enabled: bool, hinted: bool) -> Gate {
        Gate { enabled, hinted, ..Gate::default() }
    }

    /// The window's X was pressed (or something sent `WM_CLOSE`).
    pub fn close_requested(&mut self) -> OnClose {
        if self.quitting || !self.enabled {
            OnClose::Exit
        } else if self.hidden {
            // Already in the notification area: stay there.
            OnClose::Cancel
        } else if !self.hinted {
            self.hint_open = true;
            OnClose::Cancel
        } else {
            self.hidden = true;
            OnClose::Hide
        }
    }

    /// The one-time explanation is showing.
    pub fn hint_open(&self) -> bool {
        self.hint_open
    }

    pub fn hidden(&self) -> bool {
        self.hidden
    }

    /// The user read the explanation and chose to keep running.
    pub fn accept_hint(&mut self) -> OnClose {
        self.hint_open = false;
        self.hinted = true;
        self.hidden = true;
        OnClose::Hide
    }

    /// The explanation was closed without a choice: nothing happens, and it
    /// is shown again at the next X.
    pub fn dismiss_hint(&mut self) {
        self.hint_open = false;
    }

    /// The user chose Exit (from the icon's menu or the explanation), or
    /// memwarden restarts itself: the next close request exits.
    pub fn quit(&mut self) {
        self.hint_open = false;
        self.quitting = true;
    }

    /// The window is visible again (restored from the icon, or hiding
    /// failed and it stayed on screen).
    pub fn shown(&mut self) {
        self.hidden = false;
    }
}

// ---------- the notification area icon ----------

/// What the user asked for from the icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Show the window again (left click, Enter, or "Open memwarden").
    Open,
    /// "Exit" in the icon's menu.
    Quit,
}

/// The message the shell sends for clicks on the icon.
const CALLBACK: u32 = WM_APP + 1;
const ICON_ID: u32 = 1;
/// `NIN_SELECT | NINF_KEY` (not in the `windows` crate).
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
const MENU_OPEN: usize = 1;
const MENU_QUIT: usize = 2;
const CLASS: PCWSTR = w!("memwarden-tray");
/// `TaskbarCreated`, registered once Explorer has (re)started its taskbar.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// The icon as the shell should show it; guarded so that the UI thread and
/// a `TaskbarCreated` on the tray thread never add or remove it at once.
struct Shared {
    shown: bool,
    tip: String,
}

/// The tray thread's window and icon handles, kept as integers because
/// `HWND` and `HICON` are not `Send`.
#[derive(Clone, Copy)]
struct Handles {
    hwnd: isize,
    icon: isize,
}

impl Handles {
    fn hwnd(self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    fn icon(self) -> HICON {
        HICON(self.icon as *mut _)
    }
}

/// What the tray thread's window procedure needs.
struct Proc {
    handles: Handles,
    shared: Arc<Mutex<Shared>>,
    events: Sender<Event>,
    ctx: egui::Context,
}

thread_local! {
    static PROC: RefCell<Option<Proc>> = const { RefCell::new(None) };
}

/// The notification area icon, its hidden window and its thread. Started
/// the first time memwarden hides; the thread lives until memwarden exits.
pub struct Tray {
    handles: Handles,
    shared: Arc<Mutex<Shared>>,
    events: Receiver<Event>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

impl Tray {
    /// Creates the hidden window on its own thread. The icon is not shown
    /// until [`Tray::show`].
    pub fn start(ctx: &egui::Context) -> Result<Tray, String> {
        let shared = Arc::new(Mutex::new(Shared { shown: false, tip: String::new() }));
        let (event_tx, events) = mpsc::channel();
        let (ready_tx, ready) = mpsc::channel();
        let proc_shared = shared.clone();
        let ctx = ctx.clone();
        thread::Builder::new()
            .name("tray".into())
            .spawn(move || match create_window() {
                Ok(handles) => {
                    PROC.with(|p| {
                        *p.borrow_mut() = Some(Proc { handles, shared: proc_shared, events: event_tx, ctx });
                    });
                    let _ = ready_tx.send(Ok(handles));
                    pump();
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| e.to_string())?;
        let handles = ready.recv().map_err(|e| e.to_string())??;
        Ok(Tray { handles, shared, events })
    }

    /// Adds the icon. Returns false if the shell refused it, so the caller
    /// can keep the window reachable some other way.
    pub fn show(&self, tip: &str) -> bool {
        let mut s = lock(&self.shared);
        s.tip = tip.to_owned();
        if s.shown {
            return true;
        }
        s.shown = add(self.handles, &s.tip);
        s.shown
    }

    /// Removes the icon, if shown.
    pub fn hide(&self) {
        let mut s = lock(&self.shared);
        if s.shown {
            notify(NIM_DELETE, self.handles, "");
            s.shown = false;
        }
    }

    /// Updates the icon's tooltip, if it changed.
    pub fn set_tip(&self, tip: &str) {
        let mut s = lock(&self.shared);
        if s.tip != tip {
            s.tip = tip.to_owned();
            if s.shown {
                notify(NIM_MODIFY, self.handles, &s.tip);
            }
        }
    }

    /// The next click or menu choice, if any.
    pub fn poll(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }
}

/// Adds the icon and asks for the version 4 callbacks (keyboard selection
/// and the menu key arrive as their own events).
fn add(handles: Handles, tip: &str) -> bool {
    if !notify(NIM_ADD, handles, tip) {
        return false;
    }
    let mut data = icon_data(handles, tip);
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    // SAFETY: `data` is a fully initialised NOTIFYICONDATAW.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
    }
    true
}

fn icon_data(handles: Handles, tip: &str) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: handles.hwnd(),
        uID: ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: CALLBACK,
        hIcon: handles.icon(),
        ..Default::default()
    };
    copy_wide(&mut data.szTip, tip);
    data
}

fn notify(message: NOTIFY_ICON_MESSAGE, handles: Handles, tip: &str) -> bool {
    let data = icon_data(handles, tip);
    // SAFETY: `data` is a fully initialised NOTIFYICONDATAW for our own window.
    unsafe { Shell_NotifyIconW(message, &data) }.as_bool()
}

/// Copies `text` into a fixed UTF-16 buffer, cut to fit and NUL-terminated.
fn copy_wide(buf: &mut [u16], text: &str) {
    let mut n = 0;
    for unit in text.encode_utf16().take(buf.len().saturating_sub(1)) {
        buf[n] = unit;
        n += 1;
    }
    // Do not leave half of a surrogate pair at the end.
    if n > 0 && (0xD800..0xDC00).contains(&buf[n - 1]) {
        n -= 1;
    }
    buf[n] = 0;
}

fn create_window() -> Result<Handles, String> {
    // SAFETY: plain Win32 calls with valid arguments; the class and window
    // belong to this process and this thread.
    unsafe {
        let module = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: module.into(), lpszClassName: CLASS, ..Default::default() };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread().to_string());
        }
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        // A hidden top-level window (not message-only, which would miss the
        // TaskbarCreated broadcast); never shown, and kept off the taskbar.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WINDOW_EX_STYLE(0),
            CLASS,
            w!("memwarden"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        )
        .map_err(|e| e.to_string())?;
        // When memwarden runs as administrator, let Explorer (a normal
        // process) reach this window with the icon's clicks and the
        // TaskbarCreated broadcast. Only these two messages; menu commands
        // are not allowed through.
        for message in [CALLBACK, TASKBAR_CREATED.load(Ordering::Relaxed)] {
            let _ = ChangeWindowMessageFilterEx(hwnd, message, MSGFLT_ALLOW, None);
        }
        Ok(Handles { hwnd: hwnd.0 as isize, icon: load_icon(module.into()).0 as isize })
    }
}

/// memwarden's own icon (resource 1, embedded by build.rs) at the small
/// icon size; the generic application icon if it is missing (test builds).
unsafe fn load_icon(module: windows::Win32::Foundation::HINSTANCE) -> HICON {
    // SAFETY: loads a resource of our own module, or a system icon.
    unsafe {
        let (cx, cy) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        let resource = PCWSTR(std::ptr::without_provenance(1)); // MAKEINTRESOURCE(1)
        match LoadImageW(Some(module), resource, IMAGE_ICON, cx, cy, LR_DEFAULTCOLOR) {
            Ok(handle) => HICON(handle.0),
            Err(_) => LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
        }
    }
}

fn pump() {
    let mut msg = MSG::default();
    // SAFETY: a standard message loop for this thread's window.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn emit(event: Event) {
    PROC.with(|p| {
        if let Some(p) = p.borrow().as_ref() {
            let _ = p.events.send(event);
            // Wakes the UI even while its window is hidden (`App::logic`).
            p.ctx.request_repaint();
        }
    });
}

/// Explorer restarted (or, since Windows 10, the taskbar's DPI changed and
/// the old icon may still be there): add the icon again if it should be
/// showing, removing any old one first so the add cannot fail on it.
fn readd() {
    PROC.with(|p| {
        if let Some(p) = p.borrow().as_ref() {
            let mut s = lock(&p.shared);
            if s.shown {
                notify(NIM_DELETE, p.handles, "");
                s.shown = add(p.handles, &s.tip);
            }
        }
    });
}

/// The icon's menu: "Open memwarden" (default) and "Exit". The choice comes
/// back as `WM_COMMAND`.
fn menu(hwnd: HWND, anchor: WPARAM) {
    // With version 4 the anchor point (screen coordinates) is in wParam.
    let x = (anchor.0 & 0xFFFF) as u16 as i16 as i32;
    let y = ((anchor.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    // SAFETY: a popup menu owned by this thread, destroyed before returning.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, &HSTRING::from(t!("tray.menu_open").as_ref()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, &HSTRING::from(t!("tray.menu_quit").as_ref()));
        let _ = SetMenuDefaultItem(menu, MENU_OPEN as u32, 0);
        // Without this the menu does not close when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, x, y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        CALLBACK => {
            // Version 4: the event is in the low word of lParam.
            match (lparam.0 as u32) & 0xFFFF {
                NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONDBLCLK => emit(Event::Open),
                WM_CONTEXTMENU => menu(hwnd, wparam),
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            match wparam.0 & 0xFFFF {
                MENU_OPEN => emit(Event::Open),
                MENU_QUIT => emit(Event::Quit),
                _ => {}
            }
            LRESULT(0)
        }
        _ if msg != 0 && msg == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            readd();
            LRESULT(0)
        }
        // SAFETY: default handling for this window's other messages.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_closes_as_before() {
        let mut gate = Gate::new(false, false);
        assert_eq!(gate.close_requested(), OnClose::Exit);
        assert!(!gate.hint_open());
        let mut gate = Gate::new(false, true);
        assert_eq!(gate.close_requested(), OnClose::Exit);
    }

    #[test]
    fn first_close_explains_once() {
        let mut gate = Gate::new(true, false);
        assert_eq!(gate.close_requested(), OnClose::Cancel);
        assert!(gate.hint_open());
        assert!(!gate.hidden());
        // Pressing X again while it shows changes nothing.
        assert_eq!(gate.close_requested(), OnClose::Cancel);
        assert_eq!(gate.accept_hint(), OnClose::Hide);
        assert!(gate.hinted && gate.hidden() && !gate.hint_open());
        // Next time: straight to the notification area.
        gate.shown();
        assert_eq!(gate.close_requested(), OnClose::Hide);
        assert!(!gate.hint_open());
    }

    #[test]
    fn dismissed_hint_comes_back() {
        let mut gate = Gate::new(true, false);
        gate.close_requested();
        gate.dismiss_hint();
        assert!(!gate.hint_open() && !gate.hidden() && !gate.hinted);
        assert_eq!(gate.close_requested(), OnClose::Cancel);
        assert!(gate.hint_open());
    }

    #[test]
    fn hides_and_stays_hidden() {
        let mut gate = Gate::new(true, true);
        assert_eq!(gate.close_requested(), OnClose::Hide);
        assert!(gate.hidden());
        // A WM_CLOSE while hidden keeps it in the notification area.
        assert_eq!(gate.close_requested(), OnClose::Cancel);
        assert!(gate.hidden());
        gate.shown();
        assert!(!gate.hidden());
    }

    #[test]
    fn exit_from_the_menu_closes() {
        let mut gate = Gate::new(true, true);
        assert_eq!(gate.close_requested(), OnClose::Hide);
        gate.quit();
        assert_eq!(gate.close_requested(), OnClose::Exit);
    }

    #[test]
    fn exit_from_the_hint_closes() {
        let mut gate = Gate::new(true, false);
        gate.close_requested();
        gate.quit();
        assert!(!gate.hint_open());
        assert_eq!(gate.close_requested(), OnClose::Exit);
    }

    #[test]
    fn turning_it_off_closes() {
        let mut gate = Gate::new(true, true);
        gate.enabled = false;
        assert_eq!(gate.close_requested(), OnClose::Exit);
    }

    #[test]
    fn tooltip_is_cut_and_terminated() {
        let mut buf = [0xFFFFu16; 8];
        copy_wide(&mut buf, "memwarden");
        assert_eq!(String::from_utf16(&buf[..7]).unwrap(), "memward");
        assert_eq!(buf[7], 0);
        let mut buf = [0xFFFFu16; 4];
        copy_wide(&mut buf, "ab😀");
        // The emoji does not fit whole, so neither half is kept.
        assert_eq!(&buf[..3], &[u16::from(b'a'), u16::from(b'b'), 0]);
        let mut buf = [0xFFFFu16; 4];
        copy_wide(&mut buf, "");
        assert_eq!(buf[0], 0);
    }

    fn wait_for(tray: &Tray) -> Option<Event> {
        for _ in 0..100 {
            if let Some(e) = tray.poll() {
                return Some(e);
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }

    /// Creates the real window and posts it what the shell and the menu
    /// would send. The icon is not added, so nothing appears in the
    /// notification area.
    #[test]
    fn its_window_turns_clicks_into_events() {
        let tray = Tray::start(&egui::Context::default()).expect("tray window");
        assert!(tray.handles.hwnd != 0);
        assert!(tray.handles.icon != 0);
        assert!(tray.poll().is_none());
        let post = |msg: u32, wparam: usize, lparam: isize| {
            // SAFETY: posting to the test's own window.
            unsafe { PostMessageW(Some(tray.handles.hwnd()), msg, WPARAM(wparam), LPARAM(lparam)) }.expect("post");
        };
        // A left click and a keyboard selection on the icon (version 4: the
        // icon ID is in the high word of lParam).
        post(CALLBACK, 0, (NIN_SELECT | (ICON_ID << 16)) as isize);
        assert_eq!(wait_for(&tray), Some(Event::Open));
        post(CALLBACK, 0, (NIN_KEYSELECT | (ICON_ID << 16)) as isize);
        assert_eq!(wait_for(&tray), Some(Event::Open));
        // The menu's choices.
        post(WM_COMMAND, MENU_QUIT, 0);
        assert_eq!(wait_for(&tray), Some(Event::Quit));
        post(WM_COMMAND, MENU_OPEN, 0);
        assert_eq!(wait_for(&tray), Some(Event::Open));
        // Mouse moves and Explorer restarting while hidden-icon state is
        // off produce nothing (and add no icon).
        post(CALLBACK, 0, 0x200 /* WM_MOUSEMOVE */);
        post(TASKBAR_CREATED.load(Ordering::Relaxed), 0, 0);
        assert_eq!(wait_for(&tray), None);
        assert!(!lock(&tray.shared).shown);
    }

    /// Diagnostic on a real desktop: shows the icon for 5 seconds with a
    /// tooltip, then removes it.
    /// `cargo test tray_icon_on -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn tray_icon_on_this_machine() {
        let tray = Tray::start(&egui::Context::default()).expect("tray window");
        assert!(tray.show("memwarden · test"), "the shell refused the icon");
        tray.set_tip("memwarden · test 2");
        // Explorer restarting: the icon is added again.
        // SAFETY: posting to the test's own window.
        unsafe { PostMessageW(Some(tray.handles.hwnd()), TASKBAR_CREATED.load(Ordering::Relaxed), WPARAM(0), LPARAM(0)) }
            .expect("post");
        thread::sleep(std::time::Duration::from_secs(5));
        assert!(lock(&tray.shared).shown, "re-adding after TaskbarCreated failed");
        println!("event while shown: {:?}", tray.poll());
        tray.hide();
        assert!(!lock(&tray.shared).shown);
    }
}
