//! Dashboard UI.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Sense, Stroke, Ui, vec2};
use egui_extras::{Column, Size, StripBuilder, TableBuilder};
use egui_plot::{Corner, HLine, Legend, Line, LineStyle, Plot, PlotPoints};
use rust_i18n::t;

use crate::activity::Status;
use crate::bridge::{Bridge, BrowserTabs, Discard};
use crate::classify::{self, AppUsage, Category, ProcDetail};
use crate::close::{self, Closing, Outcome, Refusal};
use crate::composition::{Composition, Part};
use crate::elevate::{Failure, Relaunch};
use crate::growth::{self, Growth};
use crate::history::{History, Range};
use crate::i18n::Lang;
use crate::integration::{self, Integration};
use crate::journal::Journal;
use crate::journalview::{self, JournalView};
use crate::pagefile;
use crate::pfnmap;
use crate::pfnview::PfnView;
use crate::poolview::PoolView;
use crate::priority::Governor;
use crate::process::Instance;
use crate::proctree;
use crate::trim;
use crate::tray::{self, Gate, OnClose, Tray};
use crate::sampler::{self, Snapshot};
use crate::theme::{
    self, AMBER, BLUE, CARD, CARD_BORDER, CRITICAL_PCT, CYAN, GREEN, MUTED, ORANGE, RED, SLATE, TRACK, VIOLET,
};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
/// Height of the history and usage ranking row.
const HISTORY_HEIGHT: f32 = 250.0;
const TOP_N: usize = 6;
const PALETTE: [Color32; 4] = [BLUE, VIOLET, GREEN, AMBER];
/// Wait after the extension reports a discard before measuring the browser
/// again, so exiting renderer processes are gone from the sample.
const DISCARD_SETTLE: Duration = Duration::from_secs(5);
const LANG_KEY: &str = "lang";
const RANGE_KEY: &str = "history_range";
/// "on" when the user turned the journal on.
const JOURNAL_KEY: &str = "journal";
/// How long exiting waits for the last journal record to be written.
const JOURNAL_EXIT_WAIT: Duration = Duration::from_secs(2);
/// "on" when the window's X hides memwarden to the notification area.
const TRAY_KEY: &str = "close_to_tray";
/// "yes" once the user has read the one-time explanation.
const TRAY_HINT_KEY: &str = "tray_hinted";

const MB: f64 = 1024.0 * 1024.0;
const GB: f64 = MB * 1024.0;

pub struct App {
    samples: sampler::Samples,
    latest: Option<Snapshot>,
    started: Instant,
    history: History,
    range: Range,
    filter: Filter,
    lang: Lang,
    governor: Arc<Mutex<Governor>>,
    /// `None` when the pipe could not be created (another memwarden is running).
    bridge: Option<Bridge>,
    browser_switch: BrowserSwitch,
    controls: Controls,
    tree: TreeState,
    /// The physical page map window and its scan, if open.
    pfn: PfnView,
    /// The kernel pool by driver window and its driver scan, if open.
    pool: PoolView,
    /// "Restart as administrator": confirmation and the UAC prompt's outcome.
    elevate: ElevateDialog,
    /// The memory journal switch and its writer (`journal.rs`).
    journal: Journal,
    /// The journal setting as loaded; saved back unchanged when a
    /// verification run turned the journal on.
    journal_kept: Option<bool>,
    /// The journal and comparison window.
    journal_view: JournalView,
    /// "Close to notification area": what the window's X does.
    gate: Gate,
    /// The notification area icon, started the first time memwarden hides.
    tray: Option<Tray>,
    /// The tray settings as loaded; saved back unchanged when a verification
    /// run changed them.
    tray_kept: Option<(bool, bool)>,
    tray_verify: TrayVerify,
    /// Frames shown so far (a verification run hides only after the first
    /// frames, which eframe shows the window for).
    frames: u32,
}

/// Verification only: `MEMWARDEN_TRAY_VERIFY` (comma-separated) `on` / `off`
/// turn "Close to notification area" on or off for this run, `fresh` /
/// `hinted` treat the one-time explanation as not yet shown or already
/// shown, `hint` opens the explanation at start as if X was pressed, and
/// `hide` (implying `on,hinted`) hides to the notification area once the
/// first sample is shown. None of these is saved. Set, memwarden also prints its tray events and
/// close decisions to stderr. Unset, nothing changes.
const TRAY_VERIFY_ENV: &str = "MEMWARDEN_TRAY_VERIFY";

#[derive(Default)]
struct TrayVerify {
    active: bool,
    on: bool,
    off: bool,
    fresh: bool,
    hinted: bool,
    hint: bool,
    hide: bool,
}

impl TrayVerify {
    fn from_env() -> TrayVerify {
        let Ok(text) = std::env::var(TRAY_VERIFY_ENV) else { return TrayVerify::default() };
        let text = text.to_ascii_lowercase();
        let has = |f: &str| text.split(',').any(|x| x.trim() == f);
        TrayVerify {
            active: true,
            on: has("on"),
            off: has("off"),
            fresh: has("fresh"),
            hinted: has("hinted"),
            hint: has("hint"),
            hide: has("hide"),
        }
    }

    /// The setting and the explanation flag for this run; `None` when the
    /// saved values are used (and saved back as changed).
    fn overrides(&self, on: bool, hinted: bool) -> Option<(bool, bool)> {
        let changed = self.on || self.off || self.fresh || self.hinted || self.hide;
        changed.then(|| {
            let on = if self.off { false } else { on || self.on || self.hide };
            let hinted = if self.fresh { false } else { hinted || self.hinted || self.hide };
            (on, hinted)
        })
    }

    fn log(&self, what: &str) {
        if self.active {
            eprintln!("memwarden tray: {what}");
        }
    }
}

/// Verification only: `MEMWARDEN_ELEVATE_VERIFY=confirm` opens the restart
/// dialog at start; `cancelled` or `failed` also shows that outcome, so the
/// screenshots need no click and no UAC prompt. Unset, nothing changes.
const ELEVATE_VERIFY_ENV: &str = "MEMWARDEN_ELEVATE_VERIFY";

/// Restarting memwarden as administrator (`elevate.rs`), asked from the page
/// map window or the applications card. Nothing starts before the user
/// presses Restart in the dialog.
#[derive(Default)]
struct ElevateDialog {
    open: bool,
    /// Waiting for the UAC prompt to be answered.
    running: Option<Relaunch>,
    /// Why the last attempt did not restart (UAC cancelled or an error).
    outcome: Option<Failure>,
    /// The new instance was started; this one is closing.
    started: bool,
}

impl ElevateDialog {
    fn new() -> Self {
        let verify = std::env::var(ELEVATE_VERIFY_ENV).ok().map(|v| v.trim().to_ascii_lowercase());
        let outcome = match verify.as_deref() {
            Some("cancelled") => Some(Failure::Cancelled),
            // The text Windows gives for ERROR_FILE_NOT_FOUND, as an example.
            Some("failed") => Some(Failure::Error("The system cannot find the file specified. (0x80070002)".into())),
            _ => None,
        };
        let open = matches!(verify.as_deref(), Some("confirm" | "cancelled" | "failed"));
        Self { open, outcome, ..Self::default() }
    }

    fn request(&mut self) {
        if self.running.is_none() && !self.started {
            self.open = true;
            self.outcome = None;
        }
    }

    /// After the new instance started, closes this one the normal way, so
    /// `on_exit` restores lowered priorities and `save` keeps the settings.
    /// Returns true when it asked to close.
    fn poll(&mut self, ctx: &egui::Context) -> bool {
        let Some(done) = self.running.as_ref().and_then(Relaunch::poll) else { return false };
        self.running = None;
        match done {
            Ok(()) => {
                self.started = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                true
            }
            Err(failure) => {
                self.outcome = Some(failure);
                false
            }
        }
    }

    fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let busy = self.running.is_some() || self.started;
        let mut restart = false;
        let mut close = false;
        let frame = Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0, CARD_BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(20));
        let modal = egui::Modal::new(egui::Id::unique("elevate")).frame(frame).backdrop_color(Color32::from_black_alpha(160));
        let response = modal.show(ctx, |ui| {
            ui.set_width(500.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(RichText::new(t!("elevate.title")).size(16.0).strong());
            ui.add_space(2.0);
            for key in ["elevate.uac", "elevate.restart", "elevate.lost", "elevate.priority", "elevate.extension"] {
                // Wrapped lines stay indented under the text, not the bullet.
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new("•").color(MUTED));
                    ui.add(egui::Label::new(t!(key)).wrap());
                });
            }
            if self.running.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(t!("elevate.waiting")).color(MUTED));
                });
            } else if self.started {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(t!("elevate.closing")).color(MUTED));
                });
            }
            match &self.outcome {
                Some(Failure::Cancelled) => {
                    ui.label(RichText::new(t!("elevate.cancelled")).color(AMBER));
                }
                Some(Failure::Error(reason)) => {
                    ui.label(RichText::new(t!("elevate.failed", reason = reason)).color(RED));
                }
                None => {}
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                restart = ui.add_enabled(!busy, egui::Button::new(t!("elevate.confirm_yes"))).clicked();
                let label = if self.outcome.is_some() { t!("elevate.close") } else { t!("elevate.cancel") };
                close = ui.add_enabled(!busy, egui::Button::new(label)).clicked();
            });
        });
        if restart {
            self.outcome = None;
            self.running = Some(Relaunch::start(ctx));
        } else if close || (response.should_close() && !busy) {
            self.open = false;
            self.outcome = None;
        }
    }
}

/// Which application rows show their process tree, kept across samples.
#[derive(Default)]
struct TreeState {
    /// Expanded applications, by lower-case name.
    expanded: HashSet<String>,
    /// Processes whose children are hidden. All others start expanded.
    collapsed: HashSet<Instance>,
}

impl TreeState {
    fn toggle(&mut self, toggle: Toggle) {
        fn flip<T: Eq + std::hash::Hash>(set: &mut HashSet<T>, key: T) {
            if !set.remove(&key) {
                set.insert(key);
            }
        }
        match toggle {
            Toggle::App(key) => flip(&mut self.expanded, key),
            Toggle::Proc(inst) => flip(&mut self.collapsed, inst),
        }
    }

    /// Forgets applications and processes that are gone.
    fn retain(&mut self, apps: &[AppUsage]) {
        let names: HashSet<String> = apps.iter().map(|a| a.name.to_lowercase()).collect();
        self.expanded.retain(|name| names.contains(name));
        let alive: HashSet<Instance> = apps.iter().flat_map(|a| a.instances.iter().copied()).collect();
        self.collapsed.retain(|inst| alive.contains(inst));
    }
}

enum Toggle {
    App(String),
    Proc(Instance),
}

/// One line of the applications table: an application, or one of its
/// processes when the application is expanded.
enum TableLine<'a> {
    App(&'a AppUsage),
    Proc(&'a ProcDetail, proctree::Row),
}

/// The "browser integration" switch in the header.
struct BrowserSwitch {
    integration: Integration,
    /// Read at start and after every change, not every frame.
    state: integration::State,
    error: Option<String>,
}

/// State of the priority and trim controls.
#[derive(Default)]
struct Controls {
    /// Bulk action waiting for confirmation.
    confirm: Option<Bulk>,
    /// Running trim, if any.
    trimming: Option<Receiver<trim::Report>>,
    last_trim: Option<trim::Report>,
    last_discard: Option<DiscardRun>,
    /// Close request waiting for the app to exit; one at a time.
    closing: Option<Closing>,
    last_close: Option<CloseResult>,
    /// Why a suggested app cannot be closed, refreshed with every sample.
    close_blockers: HashMap<String, Refusal>,
}

/// How the latest close request ended.
struct CloseResult {
    name: String,
    /// Private bytes of the app when closing was requested.
    private: u64,
    result: Result<Outcome, Refusal>,
}

/// Latest tab discard request and its measured effect.
struct DiscardRun {
    browser: Instance,
    /// Private bytes of the browser's app group when the request was sent.
    before: u64,
    /// `before` minus private bytes after the discard settled; negative if it grew.
    change: Option<i64>,
}

#[derive(Clone)]
enum Bulk {
    Lower,
    Trim,
    Discard(Instance),
    Close(String),
}

/// User actions, applied after the frame is drawn.
enum Action {
    Lower(String),
    Restore(String),
    LowerAllIdle,
    RestoreAll,
    Trim(String),
    TrimLongIdle,
    DiscardTabs(Instance),
    Close(String),
    /// Ask to restart memwarden as administrator (opens the confirmation).
    Elevate,
}

fn lock(governor: &Mutex<Governor>) -> MutexGuard<'_, Governor> {
    // A panic elsewhere must not prevent restoring priorities.
    governor.lock().unwrap_or_else(|e| e.into_inner())
}

/// Row filter of the applications table.
#[derive(Default)]
struct Filter {
    text: String,
    category: Option<Category>,
    idle_only: bool,
    close_only: bool,
    growth_only: bool,
}

impl Filter {
    fn matches(&self, app: &AppUsage, needle: &str) -> bool {
        (needle.is_empty() || app.name.to_lowercase().contains(needle))
            && self.category.is_none_or(|c| c == app.category)
            && (!self.idle_only || is_idle_candidate(app))
            && (!self.close_only || close::suggested(app))
            && (!self.growth_only || app.growth.is_some())
    }
}

fn is_idle_candidate(app: &AppUsage) -> bool {
    app.category.idle_candidate() && matches!(app.status, Status::Idle(_))
}

/// A growing app is suggested for a restart unless it is idle long enough
/// to be suggested for closing, which the status column shows first.
fn restart_suggested(app: &AppUsage) -> bool {
    growth::suggested(app) && !close::suggested(app)
}

/// The application group a browser process instance belongs to.
fn app_of(apps: &[AppUsage], browser: Instance) -> Option<&AppUsage> {
    apps.iter().find(|a| a.instances.contains(&browser))
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        // Priority: MEMWARDEN_LANG (for translators) > saved choice > Windows language.
        let lang = std::env::var("MEMWARDEN_LANG")
            .ok()
            .or_else(|| cc.storage.and_then(|s| s.get_string(LANG_KEY)))
            .and_then(|code| Lang::from_code(&code))
            .unwrap_or_else(Lang::detect);
        lang.activate();
        theme::apply(&cc.egui_ctx);
        theme::set_fonts(&cc.egui_ctx, lang);
        let governor = Arc::new(Mutex::new(Governor::new()));
        // Off unless the user turned it on.
        let journal_on = cc.storage.and_then(|s| s.get_string(JOURNAL_KEY)).is_some_and(|v| v == "on");
        let verify = journalview::Verify::from_env();
        let journal = Journal::start(cc.egui_ctx.clone(), journal_on || verify.on);
        // Off unless the user turned it on.
        let tray_on = cc.storage.and_then(|s| s.get_string(TRAY_KEY)).is_some_and(|v| v == "on");
        let hinted = cc.storage.and_then(|s| s.get_string(TRAY_HINT_KEY)).is_some_and(|v| v == "yes");
        let tray_verify = TrayVerify::from_env();
        let (run_on, run_hinted) = tray_verify.overrides(tray_on, hinted).unwrap_or((tray_on, hinted));
        let mut gate = Gate::new(run_on, run_hinted);
        if tray_verify.hint {
            gate.close_requested();
        }
        Self {
            samples: sampler::spawn(cc.egui_ctx.clone(), SAMPLE_INTERVAL, governor.clone(), journal.feed()),
            latest: None,
            started: Instant::now(),
            history: History::default(),
            range: cc
                .storage
                .and_then(|s| s.get_string(RANGE_KEY))
                .and_then(|code| Range::from_code(&code))
                .unwrap_or_default(),
            filter: Filter::default(),
            lang,
            governor,
            bridge: Bridge::start(cc.egui_ctx.clone()),
            browser_switch: {
                let integration = Integration::new();
                BrowserSwitch { state: integration.state(), integration, error: None }
            },
            controls: Controls::default(),
            tree: TreeState::default(),
            pfn: PfnView::new(),
            pool: PoolView::new(),
            elevate: ElevateDialog::new(),
            journal,
            journal_kept: verify.on.then_some(journal_on),
            journal_view: JournalView::new(&verify),
            gate,
            tray: None,
            tray_kept: tray_verify.overrides(tray_on, hinted).map(|_| (tray_on, hinted)),
            tray_verify,
            frames: 0,
        }
    }

    /// The icon's tooltip: memwarden and the physical memory in use.
    fn tray_tip(&self) -> String {
        match &self.latest {
            Some(s) => t!("tray.tip", pct = format!("{:.0}", s.sys.phys_pct())).into_owned(),
            None => "memwarden".to_owned(),
        }
    }

    /// Hides the window and shows the notification area icon. If the icon
    /// cannot be shown, minimizes instead, so memwarden keeps running and
    /// stays reachable from the taskbar.
    fn hide_to_tray(&mut self, ctx: &egui::Context) {
        if self.tray.is_none() {
            match Tray::start(ctx) {
                Ok(t) => self.tray = Some(t),
                Err(e) => self.tray_verify.log(&format!("start failed: {e}")),
            }
        }
        let tip = self.tray_tip();
        if self.tray.as_ref().is_some_and(|t| t.show(&tip)) {
            self.tray_verify.log("hidden");
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        } else {
            self.tray_verify.log("icon refused; minimized instead");
            self.gate.shown();
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    }

    /// Shows the window again from the notification area.
    fn restore_from_tray(&mut self, ctx: &egui::Context) {
        self.tray_verify.log("open");
        self.gate.shown();
        if let Some(t) = &self.tray {
            t.hide();
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    /// The icon's clicks and the window's close requests. Runs every pass,
    /// also while the window is hidden (`App::logic`).
    fn handle_close(&mut self, ctx: &egui::Context) {
        while let Some(event) = self.tray.as_ref().and_then(Tray::poll) {
            match event {
                tray::Event::Open => {
                    if self.gate.hidden() {
                        self.restore_from_tray(ctx);
                    }
                }
                tray::Event::Quit => {
                    self.tray_verify.log("quit");
                    self.gate.quit();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        if self.tray_verify.hide && self.latest.is_some() && self.frames >= 3 {
            self.tray_verify.hide = false;
            if self.gate.close_requested() == OnClose::Hide {
                self.hide_to_tray(ctx);
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            let decision = self.gate.close_requested();
            self.tray_verify.log(&format!("close requested: {decision:?}"));
            match decision {
                OnClose::Exit => {}
                OnClose::Cancel => ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose),
                OnClose::Hide => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.hide_to_tray(ctx);
                }
            }
        }
    }

    /// The one-time explanation shown the first time X hides memwarden.
    fn tray_hint(&mut self, ctx: &egui::Context) {
        if !self.gate.hint_open() {
            return;
        }
        let mut hide = false;
        let mut exit = false;
        let frame = Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0, CARD_BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(20));
        let modal = egui::Modal::new(egui::Id::unique("tray_hint")).frame(frame).backdrop_color(Color32::from_black_alpha(160));
        let response = modal.show(ctx, |ui| {
            ui.set_width(500.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(RichText::new(t!("tray.hint_title")).size(16.0).strong());
            ui.add_space(2.0);
            for key in ["tray.hint_running", "tray.hint_open", "tray.hint_exit"] {
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new("•").color(MUTED));
                    ui.add(egui::Label::new(t!(key)).wrap());
                });
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                hide = ui.button(t!("tray.hint_hide")).clicked();
                exit = ui.button(t!("tray.hint_quit")).clicked();
            });
        });
        if hide {
            self.gate.accept_hint();
            self.hide_to_tray(ctx);
        } else if exit {
            self.gate.quit();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if response.should_close() {
            self.gate.dismiss_hint();
        }
    }

    /// Returns whether a new snapshot arrived.
    fn drain_samples(&mut self) -> bool {
        let (points, snap) = self.samples.take();
        for p in points {
            let t = p.taken.duration_since(self.started).as_secs_f64();
            self.history.push(t, p.physical, p.commit);
        }
        let new = snap.is_some();
        if snap.is_some() {
            self.latest = snap;
        }
        if new && let Some(snap) = &self.latest {
            self.tree.retain(&snap.apps);
        }
        new
    }

    /// Follows a running close request and finds suggested apps that cannot
    /// be closed, once per sample rather than every frame.
    fn update_close(&mut self) {
        let Some(snap) = self.latest.as_ref() else { return };
        let c = &mut self.controls;
        c.close_blockers = snap
            .apps
            .iter()
            .filter(|a| close::suggested(a) || growth::suggested(a))
            .filter_map(|a| close::blocker(&a.instances).map(|r| (a.name.clone(), r)))
            .collect();
        let done = c.closing.as_mut().and_then(|closing| {
            closing.poll(Instant::now()).map(|outcome| CloseResult {
                name: closing.name.clone(),
                private: closing.private,
                result: Ok(outcome),
            })
        });
        if done.is_some() {
            c.last_close = done;
            c.closing = None;
        }
    }

    fn apply(&mut self, actions: Vec<Action>) {
        let Some(snap) = self.latest.as_mut() else { return };
        let mut gov = lock(&self.governor);
        for action in actions {
            match action {
                // Each action checks the category again, so system, security, VM
                // and service processes are never opened whatever the UI sent.
                Action::Lower(name) => {
                    if let Some(app) = snap.apps.iter().find(|a| a.name == name && a.category.idle_candidate()) {
                        gov.lower(app);
                    }
                }
                Action::Restore(name) => gov.restore(&name),
                Action::LowerAllIdle => {
                    let failed: usize = snap
                        .apps
                        .iter()
                        .filter(|a| is_idle_candidate(a) && !a.lowered)
                        .map(|a| gov.lower(a))
                        .sum();
                    gov.failed = failed;
                }
                Action::RestoreAll => gov.restore_all(),
                Action::Trim(name) => {
                    let targets: Vec<_> =
                        snap.apps.iter().filter(|a| a.name == name && a.category.idle_candidate()).cloned().collect();
                    start_trim(&mut self.controls, targets);
                }
                Action::TrimLongIdle => {
                    let targets: Vec<_> = snap.apps.iter().filter(|a| trim::eligible(a)).cloned().collect();
                    start_trim(&mut self.controls, targets);
                }
                Action::DiscardTabs(browser) => {
                    let before = app_of(&snap.apps, browser).map(|a| a.private);
                    if let (Some(bridge), Some(before)) = (&self.bridge, before)
                        && bridge.discard_idle(browser)
                    {
                        self.controls.last_discard = Some(DiscardRun { browser, before, change: None });
                    }
                }
                Action::Elevate => self.elevate.request(),
                Action::Close(name) => {
                    if self.controls.closing.is_none()
                        && let Some(app) = snap
                            .apps
                            .iter()
                            .find(|a| a.name == name && matches!(a.category, Category::Application | Category::WebApp))
                    {
                        let private = app.private;
                        match close::request(app, Instant::now()) {
                            Ok(closing) => {
                                self.controls.last_close = None;
                                self.controls.closing = Some(closing);
                            }
                            Err(refusal) => {
                                self.controls.last_close = Some(CloseResult { name, private, result: Err(refusal) });
                            }
                        }
                    }
                }
            }
        }
        // Show the change now instead of waiting for the next sample.
        for app in &mut snap.apps {
            app.lowered = gov.is_lowered(&app.name);
        }
    }
}

/// Measures the browser once the discard has settled.
fn measure_discard(run: &mut DiscardRun, browsers: &[BrowserTabs], snap: &Snapshot) {
    if run.change.is_some() {
        return;
    }
    let done_at = browsers.iter().find(|b| b.browser == run.browser).and_then(|b| match b.discard {
        Some(Discard::Done { at, .. }) => Some(at),
        _ => None,
    });
    if let Some(at) = done_at
        && snap.taken >= at + DISCARD_SETTLE
        && let Some(app) = app_of(&snap.apps, run.browser)
    {
        run.change = Some(run.before as i64 - app.private as i64);
    }
}

/// Starts a trim unless one is already running.
fn start_trim(controls: &mut Controls, targets: Vec<AppUsage>) {
    if controls.trimming.is_none() && !targets.is_empty() {
        controls.last_trim = None;
        controls.trimming = Some(trim::spawn(targets));
    }
}

impl eframe::App for App {
    /// Runs every pass, also while the window is hidden in the notification
    /// area (then `ui` is not called), so samples keep feeding the history
    /// and the icon's clicks are handled.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.drain_samples() {
            self.update_close();
            if let Some(t) = &self.tray {
                t.set_tip(&self.tray_tip());
            }
        }
        if let Some(report) = self.controls.trimming.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.controls.last_trim = Some(report);
            self.controls.trimming = None;
        }
        self.handle_close(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        self.frames = self.frames.saturating_add(1);
        // Keeps the "updated N s ago" label ticking between samples.
        ui.ctx().request_repaint_after(Duration::from_secs(1));

        let (lowered, failed) = {
            let gov = lock(&self.governor);
            (gov.lowered_count(), gov.failed)
        };
        let (browsers, incompatible) =
            self.bridge.as_ref().map_or((Vec::new(), false), |b| (b.browsers(), b.incompatible()));
        if let (Some(run), Some(snap)) = (self.controls.last_discard.as_mut(), self.latest.as_ref()) {
            measure_discard(run, &browsers, snap);
        }
        let Self { latest, history, range, filter, started, lang, controls, browser_switch, tree, journal, gate, .. } =
            self;

        let (picked, open_journal) = egui::Panel::top("header")
            .frame(Frame::new().fill(theme::BG).inner_margin(Margin::symmetric(20, 14)))
            .show_separator_line(false)
            .show(ui, |ui| header(ui, latest.as_ref(), *lang, lowered, browser_switch, journal, gate))
            .inner;
        if let Some(new_lang) = picked {
            *lang = new_lang;
            new_lang.activate();
            theme::set_fonts(ui.ctx(), new_lang);
        }

        let mut actions = Vec::new();
        let mut open_map = false;
        let mut open_pool = false;
        egui::CentralPanel::default()
            .frame(Frame::new().fill(theme::BG).inner_margin(Margin { left: 20, right: 20, top: 0, bottom: 18 }))
            .show(ui, |ui| {
                let Some(snap) = latest.as_ref() else {
                    ui.centered_and_justified(|ui| ui.spinner());
                    return;
                };
                open_pool = kpi_row(ui, snap);
                open_map = composition_card(ui, &snap.composition);
                if snap.sys.commit_pct() >= CRITICAL_PCT {
                    commit_alert(ui, snap);
                }
                ui.allocate_ui(vec2(ui.available_width(), HISTORY_HEIGHT), |ui| {
                    StripBuilder::new(ui)
                        .size(Size::relative(0.62))
                        .size(Size::remainder())
                        .horizontal(|mut strip| {
                            strip.cell(|ui| history_card(ui, history, range, started.elapsed().as_secs_f64()));
                            strip.cell(|ui| top_card(ui, &snap.apps));
                        });
                });
                let tabs = (browsers.as_slice(), incompatible);
                actions = apps_card(ui, snap, filter, controls, tree, (lowered, failed), tabs);
            });
        if !actions.is_empty() {
            self.apply(actions);
        }
        if open_map {
            self.pfn.open();
        }
        if open_pool {
            self.pool.open();
        }
        if open_journal {
            self.journal_view.open();
        }
        let latest = self.latest.as_ref();
        self.pool.show(ui.ctx(), latest.map(|s| &s.pool), latest.map_or(Duration::ZERO, |s| s.uptime));
        self.journal_view.show(ui.ctx(), &self.journal, latest.map(|s| &s.record));
        if self.pfn.show(ui.ctx(), frame.info().cpu_usage) {
            self.elevate.request();
        }
        if self.elevate.poll(ui.ctx()) {
            // Restarting as administrator closes this instance for real.
            self.gate.quit();
        }
        self.elevate.show(ui.ctx());
        self.tray_hint(ui.ctx());
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(t) = &self.tray {
            t.hide();
        }
        lock(&self.governor).restore_all();
        // The record of a normal exit, when the journal is on.
        self.journal.finish(self.latest.as_ref().map(|s| &s.record), JOURNAL_EXIT_WAIT);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string(LANG_KEY, self.lang.code().to_owned());
        storage.set_string(RANGE_KEY, self.range.code().to_owned());
        let on = self.journal_kept.unwrap_or_else(|| self.journal.enabled());
        storage.set_string(JOURNAL_KEY, if on { "on" } else { "off" }.to_owned());
        let (tray_on, hinted) = self.tray_kept.unwrap_or((self.gate.enabled, self.gate.hinted));
        storage.set_string(TRAY_KEY, if tray_on { "on" } else { "off" }.to_owned());
        storage.set_string(TRAY_HINT_KEY, if hinted { "yes" } else { "no" }.to_owned());
    }
}

// ---------- building blocks ----------

fn card<R>(ui: &mut Ui, fill_height: bool, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, CARD_BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if fill_height {
                ui.set_min_height(ui.available_height());
            }
            add(ui)
        })
        .inner
}

fn card_title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(14.0).strong());
}

/// Thin rounded progress bar.
fn meter(ui: &mut Ui, frac: f64, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(3), TRACK);
    let mut fill = rect;
    fill.set_width(rect.width() * frac.clamp(0.0, 1.0) as f32);
    painter.rect_filled(fill, CornerRadius::same(3), color);
}

fn fmt_bytes(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= GB { format!("{:.1} GB", b / GB) } else { format!("{:.0} MB", b / MB) }
}

/// A decrease as "−X", an increase as "+X".
fn fmt_change(decrease: i64) -> String {
    let sign = if decrease >= 0 { '−' } else { '+' };
    format!("{sign}{}", fmt_bytes(decrease.unsigned_abs()))
}

// ---------- sections ----------

/// Returns the newly picked language, if the user changed it, and whether
/// the journal window was asked for.
fn header(
    ui: &mut Ui,
    latest: Option<&Snapshot>,
    lang: Lang,
    lowered: usize,
    switch: &mut BrowserSwitch,
    journal: &Journal,
    gate: &mut Gate,
) -> (Option<Lang>, bool) {
    let mut picked = lang;
    let mut open_journal = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new("memwarden").size(22.0).strong());
        ui.label(RichText::new(t!("app.subtitle")).size(14.0).color(MUTED));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            egui::ComboBox::from_id_salt("lang")
                .selected_text(lang.native_name())
                .width(110.0)
                .show_ui(ui, |ui| {
                    for l in Lang::ALL {
                        ui.selectable_value(&mut picked, l, l.native_name());
                    }
                });
            ui.add_space(8.0);
            browser_switch(ui, switch);
            ui.add_space(8.0);
            open_journal = journal_switch(ui, journal);
            ui.add_space(8.0);
            ui.checkbox(&mut gate.enabled, t!("tray.toggle")).on_hover_text(t!("tray.toggle_help"));
            ui.add_space(8.0);
            if lowered > 0 {
                ui.label(RichText::new(t!("status.lowered", count = lowered)).size(12.0).color(AMBER));
            } else {
                ui.label(RichText::new(t!("status.read_only")).size(12.0).color(MUTED));
            }
            ui.label(RichText::new("·").color(MUTED));
            match latest {
                Some(s) => {
                    let secs = s.taken.elapsed().as_secs();
                    ui.label(RichText::new(t!("status.updated", secs = secs)).size(12.0).color(MUTED));
                    ui.label(RichText::new(t!("status.live")).size(12.0).color(GREEN));
                }
                None => {
                    ui.label(RichText::new(t!("status.sampling")).size(12.0).color(MUTED));
                }
            }
        });
    });
    ((picked != lang).then_some(picked), open_journal)
}

/// The journal checkbox and the button to its window (laid out right to
/// left). Records are written only while it is on. Returns whether the
/// window was asked for.
fn journal_switch(ui: &mut Ui, journal: &Journal) -> bool {
    let open = ui
        .add(egui::Button::new(RichText::new(t!("journal.open")).size(12.0)).small())
        .on_hover_text(t!("journal.open_help"))
        .clicked();
    let mut on = journal.enabled();
    let dir = journal.dir().map_or_else(String::new, |d| d.display().to_string());
    let response = ui
        .add_enabled(journal.available(), egui::Checkbox::new(&mut on, t!("journal.toggle")))
        .on_hover_text(t!("journal.toggle_help", dir = dir))
        .on_disabled_hover_text(t!("journal.unavailable"));
    if response.changed() {
        journal.set_enabled(on);
    }
    if journal.enabled()
        && let Some(error) = journal.status().error
    {
        ui.label(RichText::new(t!("journal.failed_short")).size(12.0).color(RED))
            .on_hover_text(t!("journal.failed", error = error));
    }
    open
}

/// Checkbox that registers memwarden-host with the browsers. Changes happen
/// only when the user clicks it; turning it off removes everything it wrote.
fn browser_switch(ui: &mut Ui, s: &mut BrowserSwitch) {
    let mut on = s.state == integration::State::Enabled;
    let path = s.integration.manifest_path().map_or_else(String::new, |p| p.display().to_string());
    let response = ui
        .add_enabled(s.integration.available(), egui::Checkbox::new(&mut on, t!("integration.toggle")))
        .on_hover_text(t!("integration.explain", path = path))
        .on_disabled_hover_text(t!("integration.unavailable"));
    if response.changed() {
        let result = if on { s.integration.enable() } else { s.integration.disable() };
        s.error = result.err().map(|e| e.to_string());
        s.state = s.integration.state();
    }
    if let Some(error) = &s.error {
        ui.label(RichText::new(t!("integration.failed", error = error)).size(12.0).color(RED));
    } else if s.state == integration::State::Elsewhere {
        ui.label(RichText::new(t!("integration.elsewhere")).size(12.0).color(AMBER));
    }
}

/// The whole card shows `help` on hover; the ⓘ after the title hints at it.
/// Its text is not selectable, so hovering shows the arrow, not a text cursor.
/// `button` (label, hover text) adds a small button at the right of the
/// title; returns whether it was clicked.
fn kpi(
    ui: &mut Ui,
    title: &str,
    help: &str,
    value: String,
    detail: &str,
    meter_value: Option<(f64, Color32)>,
    button: Option<(&str, &str)>,
) -> bool {
    let text = |ui: &mut Ui, text: RichText| ui.add(egui::Label::new(text).selectable(false));
    let mut clicked = false;
    let mut on_button = false;
    card(ui, false, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            text(ui, RichText::new(title).size(13.0).color(MUTED));
            text(ui, RichText::new("ⓘ").size(12.0).color(MUTED)).on_hover_cursor(egui::CursorIcon::Help);
            if let Some((label, hover)) = button {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let r = ui.add(egui::Button::new(RichText::new(label).size(12.0)).small()).on_hover_text(hover);
                    clicked = r.clicked();
                    on_button = r.hovered();
                });
            }
        });
        text(ui, RichText::new(value).size(28.0).strong());
        text(ui, RichText::new(detail).size(12.5).color(MUTED));
        match meter_value {
            Some((frac, color)) => meter(ui, frac, color),
            None => {
                ui.add_space(6.0);
            }
        }
    });
    // The column holds only this card, so its rect is the card's. Sibling
    // columns share a scope id, so the title keeps the four cards' ids apart.
    let id = ui.scope_id().with(("kpi_help", title));
    let card = ui.interact(ui.min_rect(), id, Sense::hover());
    // Over the button, only the button's own hover text.
    if !on_button {
        card.on_hover_text(help);
    }
    clicked
}

/// Returns whether the kernel pool by driver window was asked for.
fn kpi_row(ui: &mut Ui, snap: &Snapshot) -> bool {
    let s = &snap.sys;
    ui.columns(4, |cols| {
        let phys = s.phys_pct();
        kpi(
            &mut cols[0],
            &t!("kpi.physical.title"),
            &t!("kpi.physical.help"),
            fmt_bytes(s.phys_used()),
            &t!("kpi.physical.detail", total = fmt_bytes(s.phys_total), pct = format!("{phys:.0}")),
            Some((phys / 100.0, theme::level_color(phys))),
            None,
        );
        let commit = s.commit_pct();
        kpi(
            &mut cols[1],
            &t!("kpi.commit.title"),
            &commit_help(snap),
            fmt_bytes(s.commit_total),
            &t!("kpi.commit.detail", limit = fmt_bytes(s.commit_limit), pct = format!("{commit:.0}")),
            Some((commit / 100.0, theme::level_color(commit))),
            None,
        );
        kpi(
            &mut cols[2],
            &t!("kpi.available.title"),
            &t!("kpi.available.help"),
            fmt_bytes(s.phys_avail),
            &t!("kpi.available.detail", cache = fmt_bytes(s.system_cache)),
            Some((s.phys_avail as f64 / s.phys_total as f64, BLUE)),
            None,
        );
        kpi(
            &mut cols[3],
            &t!("kpi.kernel.title"),
            &t!("kpi.kernel.help"),
            fmt_bytes(s.kernel_paged + s.kernel_nonpaged),
            &t!("kpi.kernel.detail", paged = fmt_bytes(s.kernel_paged), nonpaged = fmt_bytes(s.kernel_nonpaged)),
            None,
            Some((&t!("pooltag.open"), &t!("pooltag.open_help"))),
        )
    })
}

/// Commit card explanation plus what the page file settings allow.
fn commit_help(snap: &Snapshot) -> String {
    let help = t!("kpi.commit.help");
    let Some(pf) = &snap.pagefile else { return help.into_owned() };
    let (current, max) = (fmt_bytes(pf.current()), fmt_bytes(pf.max()));
    let limit = fmt_bytes(pf.potential_limit(snap.sys.commit_limit));
    let note = if pf.0.is_empty() {
        t!("pagefile.none")
    } else if pf.system_managed() {
        t!("pagefile.system", current = current, max = max, limit = limit)
    } else {
        t!("pagefile.custom", current = current, max = max, limit = limit)
    };
    format!("{help}\n\n{note}")
}

fn commit_alert(ui: &mut Ui, snap: &Snapshot) {
    let pct = format!("{:.0}", snap.sys.commit_pct());
    // Windows grows a page file it manages on its own; otherwise only the user can.
    let growable = snap.pagefile.as_ref().filter(|pf| pf.system_managed() && pf.max() > pf.current());
    Frame::new()
        .fill(RED.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0, RED.gamma_multiply(0.6)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if let Some(pf) = growable {
                let limit = fmt_bytes(pf.potential_limit(snap.sys.commit_limit));
                ui.label(RichText::new(t!("alert.commit_auto", pct = pct, limit = limit)).color(RED));
                return;
            }
            ui.label(RichText::new(t!("alert.commit", pct = pct)).color(RED));
            if ui.button(t!("pagefile.open")).on_hover_text(t!("pagefile.open_help")).clicked() {
                // The dialog is part of Windows; if it cannot start there is nothing more to offer.
                let _ = pagefile::open_settings();
            }
        });
}

// System parts of the composition bar. Programs use their category colors,
// as in the applications table.
const OTHER_PROGRAMS_COLOR: Color32 = Color32::from_rgb(0x5b, 0x64, 0x73);
const KERNEL_COLOR: Color32 = Color32::from_rgb(0xf4, 0x72, 0xb6);
const SHARED_COLOR: Color32 = Color32::from_rgb(0x47, 0x55, 0x69);
const STANDBY_COLOR: Color32 = Color32::from_rgb(0x2b, 0x4a, 0x6f);

/// `alt` dims a program that follows another of the same category, so the
/// two stay apart.
fn part_color(part: &Part, alt: bool) -> Color32 {
    match part {
        Part::Program { category, .. } if alt => category_color(*category).gamma_multiply(0.62),
        Part::Program { category, .. } => category_color(*category),
        Part::OtherPrograms { .. } => OTHER_PROGRAMS_COLOR,
        Part::Kernel => KERNEL_COLOR,
        Part::Shared => SHARED_COLOR,
        Part::Modified => ORANGE,
        Part::Standby => STANDBY_COLOR,
        Part::Free | Part::Available => TRACK,
    }
}

fn part_label(part: &Part) -> String {
    match part {
        Part::Program { name, .. } => name.clone(),
        Part::OtherPrograms { programs } => t!("composition.other_programs", count = programs).into_owned(),
        Part::Kernel => t!("composition.kernel").into_owned(),
        Part::Shared => t!("composition.shared").into_owned(),
        Part::Modified => t!("composition.modified").into_owned(),
        Part::Standby => t!("composition.standby").into_owned(),
        Part::Free => t!("composition.free").into_owned(),
        Part::Available => t!("composition.available").into_owned(),
    }
}

fn part_help(part: &Part) -> String {
    match part {
        Part::Program { count, .. } => t!("composition.program_help", count = count),
        Part::OtherPrograms { .. } => t!("composition.other_programs_help"),
        Part::Kernel => t!("composition.kernel_help"),
        Part::Shared => t!("composition.shared_help"),
        Part::Modified => t!("composition.modified_help"),
        Part::Standby => t!("composition.standby_help"),
        Part::Free => t!("composition.free_help"),
        Part::Available => t!("composition.available_help"),
    }
    .into_owned()
}

/// Dark text on light segments, light text on dark ones.
fn text_on(fill: Color32) -> Color32 {
    let [r, g, b, _] = fill.to_array();
    let luma = (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000;
    if luma > 130 { theme::BG } else { theme::TEXT }
}

/// Small colored square for the legend; programs get a striped one, since
/// their segments have several colors.
fn swatch(ui: &mut Ui, colors: &[Color32]) {
    let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
    let w = rect.width() / colors.len() as f32;
    for (i, &c) in colors.iter().enumerate() {
        let x = rect.left() + w * i as f32;
        let r = egui::Rect::from_min_max(egui::pos2(x, rect.top()), egui::pos2(x + w, rect.bottom()));
        ui.painter().rect_filled(r, CornerRadius::ZERO, c);
    }
}

/// Full-width stacked bar of what physical memory holds, with a legend.
/// A row of its own rather than part of the physical memory card: that card
/// is a quarter of the width, too narrow for a dozen labeled segments.
/// Returns whether the physical page map was asked for.
fn composition_card(ui: &mut Ui, c: &Composition) -> bool {
    let pct = |bytes: u64| format!("{:.1}", bytes as f64 * 100.0 / c.total.max(1) as f64);
    let mut open_map = false;
    card(ui, false, |ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            card_title(ui, &t!("composition.title"));
            let mut help = t!("composition.help").into_owned();
            if c.scaled {
                help = format!("{help}\n\n{}", t!("composition.scaled"));
            }
            ui.add(egui::Label::new(RichText::new("ⓘ").size(12.0).color(MUTED)).selectable(false))
                .on_hover_cursor(egui::CursorIcon::Help)
                .on_hover_text(help);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                open_map = ui
                    .add(egui::Button::new(RichText::new(t!("pfnmap.open")).size(12.0)).small())
                    .on_hover_text(t!("pfnmap.open_help"))
                    .clicked();
                ui.label(RichText::new("·").size(12.0).color(MUTED));
                if let Some(reserved) = c.reserved.filter(|&r| r > 0) {
                    ui.add(
                        egui::Label::new(
                            RichText::new(t!("composition.reserved", size = fmt_bytes(reserved))).size(12.0).color(MUTED),
                        )
                        .selectable(false),
                    )
                    .on_hover_text(t!("composition.reserved_help"));
                    ui.label(RichText::new("·").size(12.0).color(MUTED));
                }
                ui.label(RichText::new(t!("composition.total", size = fmt_bytes(c.total))).size(12.0).color(MUTED));
            });
        });

        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
        let painter = ui.painter_at(bar);
        let font = egui::FontId::proportional(11.5);
        let mut before = 0u64;
        let mut last_category = None;
        let last = c.segments.len().saturating_sub(1);
        for (i, s) in c.segments.iter().enumerate() {
            // Edges from running totals, so rounding never leaves gaps.
            let x = |bytes: u64| bar.left() + bar.width() * (bytes as f64 / c.total.max(1) as f64) as f32;
            let rect = egui::Rect::from_min_max(egui::pos2(x(before), bar.top()), egui::pos2(x(before + s.bytes), bar.bottom()));
            before += s.bytes;
            let category = match &s.part {
                Part::Program { category, .. } => Some(*category),
                _ => None,
            };
            let alt = category.is_some() && category == last_category;
            last_category = if alt { None } else { category };
            let fill = part_color(&s.part, alt);
            let radius = CornerRadius {
                nw: if i == 0 { 4 } else { 0 },
                sw: if i == 0 { 4 } else { 0 },
                ne: if i == last { 4 } else { 0 },
                se: if i == last { 4 } else { 0 },
            };
            painter.rect_filled(rect, radius, fill);
            // A thin line between segments.
            if i > 0 {
                painter.vline(rect.left(), bar.y_range(), Stroke::new(1.0, CARD));
            }
            let label = part_label(&s.part);
            let galley = painter.layout_no_wrap(label.clone(), font.clone(), text_on(fill));
            if galley.size().x + 8.0 <= rect.width() {
                let pos = rect.center() - galley.size() / 2.0;
                painter.galley(pos, galley, text_on(fill));
            }
            let tip = format!("{label}\n{} · {}%\n{}", fmt_bytes(s.bytes), pct(s.bytes), part_help(&s.part));
            ui.interact(rect, ui.scope_id().with(("composition", i)), Sense::hover()).on_hover_text(tip);
        }

        // Legend: the three parts of "in use", then the page lists.
        let programs: u64 = c
            .segments
            .iter()
            .filter(|s| matches!(s.part, Part::Program { .. } | Part::OtherPrograms { .. }))
            .map(|s| s.bytes)
            .sum();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let small = |text: String| RichText::new(text).size(12.0).color(MUTED);
            let item = |ui: &mut Ui, colors: &[Color32], label: String, bytes: u64| {
                swatch(ui, colors);
                ui.label(small(format!("{label} {}", fmt_bytes(bytes))));
                ui.add_space(8.0);
            };
            ui.label(small(t!("composition.in_use", size = fmt_bytes(c.in_use)).into_owned()));
            ui.add_space(4.0);
            item(ui, &[BLUE, CYAN, AMBER], t!("composition.programs").into_owned(), programs);
            for part in [Part::Kernel, Part::Shared] {
                item(ui, &[part_color(&part, false)], part_label(&part), sum_part(c, &part));
            }
            ui.label(small("|".into()));
            ui.add_space(4.0);
            let lists: &[Part] = if c.segments.iter().any(|s| s.part == Part::Available) {
                &[Part::Modified, Part::Available]
            } else {
                &[Part::Modified, Part::Standby, Part::Free]
            };
            for part in lists {
                item(ui, &[part_color(part, false)], part_label(part), sum_part(c, part));
            }
        });
    });
    open_map
}

fn sum_part(c: &Composition, part: &Part) -> u64 {
    c.segments.iter().filter(|s| &s.part == part).map(|s| s.bytes).sum()
}

fn history_card(ui: &mut Ui, history: &History, range: &mut Range, now: f64) {
    card(ui, true, |ui| {
        ui.horizontal(|ui| {
            card_title(ui, &t!("history.title"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                for r in Range::ALL.into_iter().rev() {
                    let label = t!(match r {
                        Range::Minutes10 => "history.range_10m",
                        Range::Hour1 => "history.range_1h",
                        Range::Hours6 => "history.range_6h",
                    });
                    let button = ui.selectable_value(range, r, label);
                    if r != Range::Minutes10 {
                        button.on_hover_text(t!("history.peak_help"));
                    }
                }
            });
        });
        // x axis relative to now (negative = past), in hours for the longest range.
        let (unit, unit_key) = if *range == Range::Hours6 { (3_600.0, "history.hours") } else { (60.0, "history.minutes") };
        let points = history.points(*range, now);
        let series = |idx: usize| -> PlotPoints { points.iter().map(|p| [(p[0] - now) / unit, p[idx]]).collect() };
        Plot::new("history")
            .legend(Legend::default().position(Corner::LeftTop))
            .show_grid([false, true])
            .include_x(-range.seconds() / unit)
            .include_x(0.0)
            .include_y(0.0)
            .include_y(100.0)
            .allow_drag(false)
            .allow_zoom(false)
            .allow_scroll(false)
            .allow_boxed_zoom(false)
            .allow_axis_zoom_drag(false)
            .show_background(false)
            .x_axis_formatter(move |mark, _| {
                // Whole units only, so finer grid marks never repeat a label.
                if mark.value.fract().abs() > 1e-6 {
                    return String::new();
                }
                t!(unit_key, n = format!("{:.0}", mark.value)).into_owned()
            })
            .y_axis_formatter(|mark, _| format!("{:.0}%", mark.value))
            .show(ui, |plot| {
                plot.line(Line::new(t!("history.physical"), series(1)).color(BLUE).width(2.0).fill(0.0));
                plot.line(Line::new(t!("history.commit"), series(2)).color(VIOLET).width(2.0));
                plot.hline(
                    HLine::new(t!("history.critical"), CRITICAL_PCT)
                        .color(RED.gamma_multiply(0.7))
                        .style(LineStyle::dashed_loose()),
                );
            });
    });
}

fn top_card(ui: &mut Ui, apps: &[AppUsage]) {
    card(ui, true, |ui| {
        card_title(ui, &t!("top.title"));
        ui.spacing_mut().item_spacing.y = 4.0;
        let max = apps.first().map_or(1, |a| a.private.max(1)) as f64;
        for (i, a) in apps.iter().take(TOP_N).enumerate() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&a.name).size(12.5));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(fmt_bytes(a.private)).size(12.5).color(MUTED));
                });
            });
            meter(ui, a.private as f64 / max, PALETTE[i % PALETTE.len()]);
        }
    });
}

fn category_color(c: Category) -> Color32 {
    match c {
        Category::Application => AMBER,
        Category::WebApp => CYAN,
        Category::Browser => BLUE,
        Category::Service => SLATE,
        Category::VirtualMachine => VIOLET,
        Category::Security => GREEN,
        Category::System => MUTED,
    }
}

/// Small rounded label with a tinted background.
fn chip(ui: &mut Ui, text: &str, color: Color32) -> egui::Response {
    Frame::new()
        .fill(color.gamma_multiply(0.16))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| ui.label(RichText::new(text).size(11.5).color(color)))
        .response
}

fn status_text(app: &AppUsage) -> RichText {
    if !app.category.idle_candidate() {
        return RichText::new("—").color(MUTED);
    }
    let (text, color) = match (&app.growth, app.status) {
        _ if close::suggested(app) => (t!("close.status"), RED),
        (Some(g), _) => (t!("growth.status", size = fmt_bytes(g.increase())), ORANGE),
        (None, Status::Active) => (t!("activity.active"), GREEN),
        (None, Status::Inactive) => (t!("activity.inactive"), MUTED),
        (None, Status::Idle(quiet)) => (t!("activity.idle", min = quiet.as_secs() / 60), AMBER),
    };
    // A note marks apps with an active audio session; an arrow marks apps
    // whose memory priority memwarden lowered.
    let text = if app.audio { format!("♪ {text}") } else { text.into_owned() };
    if app.lowered { RichText::new(format!("↓ {text}")).color(VIOLET) } else { RichText::new(text).color(color) }
}

/// `priority` is `(lowered app count, processes that failed in the last action)`;
/// `tabs` is `(browsers connected through the extension, incompatible extension seen)`.
fn apps_card(
    ui: &mut Ui,
    snap: &Snapshot,
    filter: &mut Filter,
    controls: &mut Controls,
    tree: &mut TreeState,
    priority: (usize, usize),
    tabs: (&[BrowserTabs], bool),
) -> Vec<Action> {
    let mut actions = Vec::new();
    card(ui, true, |ui| {
        let (idle_count, idle_bytes) = snap
            .apps
            .iter()
            .filter(|a| is_idle_candidate(a))
            .fold((0usize, 0u64), |acc, a| (acc.0 + 1, acc.1 + a.private));
        let (trim_count, trim_bytes) = snap
            .apps
            .iter()
            .filter(|a| trim::eligible(a))
            .fold((0usize, 0u64), |acc, a| (acc.0 + 1, acc.1 + a.working_set));
        let (close_count, close_bytes) = snap
            .apps
            .iter()
            .filter(|a| close::suggested(a))
            .fold((0usize, 0u64), |acc, a| (acc.0 + 1, acc.1 + a.private));
        let (growth_count, growth_bytes) = snap
            .apps
            .iter()
            .filter(|a| restart_suggested(a))
            .filter_map(|a| a.growth.as_ref())
            .fold((0usize, 0u64), |acc, g| (acc.0 + 1, acc.1 + g.increase()));
        let (lowered, failed) = priority;
        let trimming = controls.trimming.is_some();

        ui.horizontal(|ui| {
            card_title(ui, &t!("apps.title"));
            ui.label(RichText::new(t!("apps.entries", count = snap.apps.len())).size(12.0).color(MUTED));
            if idle_count > 0 {
                chip(ui, &t!("apps.idle_summary", count = idle_count, size = fmt_bytes(idle_bytes)), AMBER);
            }
            if close_count > 0 {
                let help = t!(
                    "close.summary_help",
                    min = close::SUGGEST_AFTER.as_secs() / 60,
                    mb = close::SUGGEST_MIN_PRIVATE / (1024 * 1024)
                );
                // Apps with only a tray icon count too, but the user has to quit them there.
                let tray = controls.close_blockers.values().filter(|&&r| r == Refusal::NoWindow).count();
                let size = fmt_bytes(close_bytes);
                let summary = if tray > 0 {
                    t!("close.summary_tray", count = close_count, size = size, tray = tray)
                } else {
                    t!("close.summary", count = close_count, size = size)
                };
                chip(ui, &summary, RED).on_hover_text(help);
            }
            if growth_count > 0 {
                let help = t!(
                    "growth.summary_help",
                    min = growth::MIN_OBSERVED_MINUTES,
                    mb = growth::MIN_INCREASE / (1024 * 1024),
                    ratio = growth::MIN_RATIO,
                    rise = growth::MIN_RISE / (1024 * 1024)
                );
                let summary = t!("growth.summary", count = growth_count, size = fmt_bytes(growth_bytes));
                chip(ui, &summary, ORANGE).on_hover_text(help);
            }
            if let Some(r) = &controls.last_trim {
                chip(ui, &t!("trim.result", count = r.apps, size = fmt_bytes(r.freed)), GREEN);
                if r.failed > 0 {
                    ui.label(RichText::new(t!("priority.failed", count = r.failed)).size(12.0).color(MUTED));
                }
            }
            if snap.denied > 0 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // Right to left: the restart link ends the line.
                    if !pfnmap::is_elevated()
                        && ui.small_button(t!("elevate.button")).on_hover_text(t!("elevate.button_help")).clicked()
                    {
                        actions.push(Action::Elevate);
                    }
                    ui.label(RichText::new(t!("apps.unreadable", count = snap.denied)).size(12.0).color(MUTED));
                });
            }
        });
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut filter.text).hint_text(t!("apps.filter")).desired_width(220.0));
            let selected = filter.category.map_or_else(|| t!("category.all"), |c| t!(c.label_key()));
            egui::ComboBox::from_id_salt("category")
                .selected_text(selected)
                .width(170.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut filter.category, None, t!("category.all"));
                    for c in Category::ALL {
                        ui.selectable_value(&mut filter.category, Some(c), t!(c.label_key()));
                    }
                });
            ui.checkbox(&mut filter.idle_only, t!("apps.idle_only"));
            ui.checkbox(&mut filter.close_only, t!("apps.close_only"));
            ui.checkbox(&mut filter.growth_only, t!("apps.growth_only"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(bulk) = controls.confirm.clone() {
                    if ui.button(t!("priority.cancel")).clicked() {
                        controls.confirm = None;
                    }
                    let (yes, question, action) = match bulk {
                        Bulk::Lower => (
                            t!("priority.confirm_yes"),
                            t!("priority.confirm", count = idle_count, size = fmt_bytes(idle_bytes)),
                            Action::LowerAllIdle,
                        ),
                        Bulk::Trim => (
                            t!("trim.confirm_yes"),
                            t!(
                                "trim.confirm",
                                count = trim_count,
                                min = trim::TRIM_AFTER.as_secs() / 60,
                                size = fmt_bytes(trim_bytes)
                            ),
                            Action::TrimLongIdle,
                        ),
                        Bulk::Discard(browser) => {
                            let name = app_of(&snap.apps, browser).map_or("", |a| a.name.as_str());
                            let count = tabs.0.iter().find(|b| b.browser == browser).map_or(0, |b| b.tabs.candidates);
                            (
                                t!("tabs.confirm_yes"),
                                t!("tabs.confirm", name = name, count = count),
                                Action::DiscardTabs(browser),
                            )
                        }
                        Bulk::Close(name) => {
                            // A growing app is closed to be reopened; memwarden cannot reopen it.
                            let restart = snap.apps.iter().any(|a| a.name == name && restart_suggested(a));
                            let key = if restart { "growth.confirm" } else { "close.confirm" };
                            (t!("close.confirm_yes"), t!(key, name = name.as_str()), Action::Close(name))
                        }
                    };
                    if ui.button(RichText::new(yes).color(AMBER)).clicked() {
                        actions.push(action);
                        controls.confirm = None;
                    }
                    ui.label(question);
                    return;
                }
                let trim_all = ui
                    .add_enabled(
                        trim_count > 0 && !trimming,
                        egui::Button::new(t!("trim.all", count = trim_count)),
                    )
                    .on_hover_text(t!("trim.explain", min = trim::TRIM_AFTER.as_secs() / 60));
                if trim_all.clicked() {
                    controls.confirm = Some(Bulk::Trim);
                }
                if lowered > 0 && ui.button(t!("priority.restore_all", count = lowered)).clicked() {
                    actions.push(Action::RestoreAll);
                }
                let lower_all = ui
                    .add_enabled(idle_count > 0, egui::Button::new(t!("priority.lower_all", count = idle_count)))
                    .on_hover_text(t!("priority.explain"));
                if lower_all.clicked() {
                    controls.confirm = Some(Bulk::Lower);
                }
                if trimming {
                    ui.label(RichText::new(t!("trim.running")).size(12.0).color(MUTED));
                    ui.spinner();
                }
                if failed > 0 {
                    ui.label(RichText::new(t!("priority.failed", count = failed)).size(12.0).color(MUTED));
                }
            });
        });

        tabs_rows(ui, snap, tabs, controls);
        close_row(ui, controls);

        // The filter matches applications; an expanded one brings all its processes.
        let needle = filter.text.to_lowercase();
        let mut lines = Vec::new();
        for a in snap.apps.iter().filter(|a| filter.matches(a, &needle)) {
            lines.push(TableLine::App(a));
            if tree.expanded.contains(&a.name.to_lowercase()) {
                let shape = proctree::build(&a.procs);
                let rows = proctree::rows(&a.procs, &shape, &tree.collapsed);
                lines.extend(rows.into_iter().map(|r| TableLine::Proc(&a.procs[r.proc], r)));
            }
        }
        let mut toggle = None;
        let total = snap.sys.phys_total as f64;
        // Bars are scaled to the largest application so small differences stay visible.
        let max = snap.apps.first().map_or(1, |a| a.private.max(1)) as f64;

        let right = |ui: &mut Ui, text: RichText| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(text));
        };
        TableBuilder::new(ui)
            .striped(true)
            .auto_shrink([false, false])
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::remainder().at_least(140.0))
            .column(Column::exact(140.0))
            .column(Column::exact(70.0))
            .column(Column::exact(64.0))
            .column(Column::exact(96.0))
            .column(Column::exact(100.0))
            .column(Column::exact(124.0))
            .column(Column::exact(210.0))
            .column(Column::exact(110.0))
            .header(26.0, |mut h| {
                for (key, align_right) in [
                    ("col.name", false),
                    ("col.category", false),
                    ("col.processes", true),
                    ("col.cpu", true),
                    ("col.private", true),
                    ("col.working_set", true),
                ] {
                    h.col(|ui| {
                        let text = RichText::new(t!(key)).color(MUTED);
                        if align_right {
                            right(ui, text);
                        } else {
                            ui.label(text);
                        }
                    });
                }
                h.col(|ui| {
                    ui.add_space(16.0);
                    ui.label(RichText::new(t!("col.status")).color(MUTED));
                });
                h.col(|ui| {
                    ui.label(RichText::new(t!("col.action")).color(MUTED));
                });
                h.col(|ui| {
                    ui.label(RichText::new(t!("col.share")).color(MUTED));
                });
            })
            .body(|body| {
                let heights = lines.iter().map(|l| if matches!(l, TableLine::App(_)) { APP_ROW } else { PROC_ROW });
                body.heterogeneous_rows(heights, |mut row| {
                    let a = match &lines[row.index()] {
                        TableLine::App(a) => *a,
                        TableLine::Proc(d, r) => {
                            proc_row(&mut row, d, r, total, max, &mut toggle);
                            return;
                        }
                    };
                    row.col(|ui| {
                        let key = a.name.to_lowercase();
                        let open = tree.expanded.contains(&key);
                        if expander(ui, open, egui::Id::unique(("app-tree", &key))).clicked() {
                            toggle = Some(Toggle::App(key));
                        }
                        let name = ui.label(&a.name);
                        if let Some(help) = vm_help(a) {
                            let icon = ui.add(egui::Label::new(RichText::new("ⓘ").size(12.0).color(MUTED)).selectable(false));
                            icon.on_hover_cursor(egui::CursorIcon::Help).on_hover_text(&help);
                            name.on_hover_text(help);
                        }
                    });
                    row.col(|ui| {
                        chip(ui, &t!(a.category.label_key()), category_color(a.category));
                    });
                    row.col(|ui| right(ui, RichText::new(a.count.to_string())));
                    row.col(|ui| right(ui, RichText::new(format!("{:.1}%", a.cpu_pct))));
                    row.col(|ui| right(ui, RichText::new(fmt_bytes(a.private))));
                    row.col(|ui| right(ui, RichText::new(fmt_bytes(a.working_set))));
                    row.col(|ui| {
                        ui.add_space(16.0);
                        let status = ui.label(status_text(a));
                        if let (true, Status::Idle(quiet)) = (close::suggested(a), a.status) {
                            let size = fmt_bytes(a.private);
                            status.on_hover_text(t!("close.status_help", min = quiet.as_secs() / 60, size = size));
                        } else if let Some(g) = &a.growth {
                            status.on_hover_ui(|ui| growth_help(ui, g));
                        }
                    });
                    row.col(|ui| {
                        if a.lowered {
                            if ui.small_button(t!("priority.restore")).clicked() {
                                actions.push(Action::Restore(a.name.clone()));
                            }
                        } else if a.category.idle_candidate() && a.status != Status::Active {
                            let button = ui.small_button(t!("priority.lower")).on_hover_text(t!("priority.explain"));
                            if button.clicked() {
                                actions.push(Action::Lower(a.name.clone()));
                            }
                        }
                        if trim::eligible(a) {
                            let button = ui
                                .add_enabled(!trimming, egui::Button::new(t!("trim.button")).small())
                                .on_hover_text(t!("trim.explain", min = trim::TRIM_AFTER.as_secs() / 60));
                            if button.clicked() {
                                actions.push(Action::Trim(a.name.clone()));
                            }
                        }
                        if close::suggested(a) || growth::suggested(a) {
                            let blocker = controls.close_blockers.get(&a.name).copied();
                            let enabled = blocker.is_none() && controls.closing.is_none() && controls.confirm.is_none();
                            let mut button = ui
                                .add_enabled(enabled, egui::Button::new(t!("close.button")).small())
                                .on_hover_text(t!("close.explain"));
                            if let Some(refusal) = blocker {
                                button = button.on_disabled_hover_text(t!(refusal_key(refusal)));
                            }
                            if button.clicked() {
                                controls.confirm = Some(Bulk::Close(a.name.clone()));
                            }
                        }
                    });
                    row.col(|ui| {
                        let share = a.private as f64 / total;
                        ui.label(RichText::new(format!("{:>4.1}%", share * 100.0)).size(12.0).color(MUTED));
                        meter(ui, a.private as f64 / max, BLUE);
                    });
                });
            });
        if let Some(toggle) = toggle {
            tree.toggle(toggle);
        }
    });
    actions
}

const APP_ROW: f32 = 30.0;
const PROC_ROW: f32 = 24.0;
/// Width of the expand arrow; process rows draw their tree lines from its centre.
const ARROW: f32 = 14.0;
/// Horizontal step per tree level.
const INDENT: f32 = 16.0;

/// Hover text for virtual machine rows: what guest memory is, and where the
/// figures come from when memwarden could not open the processes.
fn vm_help(app: &AppUsage) -> Option<String> {
    let mut parts = Vec::new();
    if classify::is_guest_memory(&app.name) {
        parts.push(t!("vm.guest_help"));
    }
    if app.procs.iter().any(|d| d.listed) {
        parts.push(t!("vm.listed_help"));
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// Expand/collapse arrow with a tooltip.
fn expander(ui: &mut Ui, open: bool, id: egui::Id) -> egui::Response {
    let (rect, _) = ui.allocate_exact_size(vec2(ARROW, ARROW), Sense::hover());
    expander_at(ui, rect, open, id)
}

fn expander_at(ui: &mut Ui, rect: egui::Rect, open: bool, id: egui::Id) -> egui::Response {
    let response = ui.interact(rect, id, Sense::click());
    egui::collapsing_header::paint_default_icon(ui, if open { 1.0 } else { 0.0 }, &response);
    response.on_hover_text(if open { t!("tree.collapse") } else { t!("tree.expand") })
}

/// One process below an expanded application: tree lines, PID and figures in
/// muted text. Actions stay on the application row.
fn proc_row(
    row: &mut egui_extras::TableRow<'_, '_>,
    d: &ProcDetail,
    r: &proctree::Row,
    total: f64,
    max: f64,
    toggle: &mut Option<Toggle>,
) {
    let small = |text: String| RichText::new(text).size(12.0).color(MUTED);
    let right = |ui: &mut Ui, text: RichText| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(text));
    };
    row.col(|ui| {
        let depth = r.guides.len();
        let cell = ui.max_rect();
        let (rect, _) = ui.allocate_exact_size(vec2((depth + 1) as f32 * INDENT + ARROW, cell.height()), Sense::hover());
        // Level k runs under the arrow of the ancestor at depth k - 1; level 0
        // under the application's arrow.
        let x = |level: usize| rect.left() + ARROW / 2.0 + level as f32 * INDENT;
        // Rows are separated by item spacing; reach into it so the lines join.
        let gap = ui.spacing().item_spacing.y / 2.0;
        let (top, mid, bottom) = (cell.top() - gap, rect.center().y, cell.bottom() + gap);
        let stroke = Stroke::new(1.0, MUTED.gamma_multiply(0.5));
        let painter = ui.painter().with_clip_rect(ui.clip_rect().expand2(vec2(0.0, gap)));
        for (level, &continues) in r.guides.iter().enumerate() {
            if continues {
                painter.vline(x(level), top..=bottom, stroke);
            }
        }
        let own = x(depth);
        painter.vline(own, top..=if r.last { mid } else { bottom }, stroke);
        let arrow_centre = x(depth + 1);
        let end = if r.has_children { arrow_centre - ARROW / 2.0 + 2.0 } else { arrow_centre + 2.0 };
        painter.hline(own..=end, mid, stroke);
        if r.has_children {
            let icon = egui::Rect::from_center_size(egui::pos2(arrow_centre, mid), vec2(ARROW, ARROW));
            let id = egui::Id::unique(("proc-tree", d.pid, d.created));
            if expander_at(ui, icon, r.open, id).clicked() {
                *toggle = Some(Toggle::Proc((d.pid, d.created)));
            }
        }
        ui.label(small(t!("tree.pid", pid = d.pid).into_owned()))
            .on_hover_text(t!("tree.parent", pid = d.parent_pid));
        if let Some(exe) = &d.exe {
            ui.label(small(exe.clone()));
        }
    });
    row.col(|_| {});
    row.col(|_| {});
    row.col(|ui| right(ui, small(format!("{:.1}%", d.cpu_pct))));
    row.col(|ui| right(ui, small(fmt_bytes(d.private))));
    row.col(|ui| right(ui, small(fmt_bytes(d.working_set))));
    row.col(|_| {});
    row.col(|_| {});
    row.col(|ui| {
        let share = d.private as f64 / total;
        ui.label(small(format!("{:>4.1}%", share * 100.0)));
        meter(ui, d.private as f64 / max, SLATE.gamma_multiply(0.6));
    });
}

/// One line per browser connected through the extension: tab counts, the
/// discard button and the last result. Nothing is shown without the extension.
fn tabs_rows(ui: &mut Ui, snap: &Snapshot, (browsers, incompatible): (&[BrowserTabs], bool), controls: &mut Controls) {
    if incompatible {
        ui.label(RichText::new(t!("tabs.incompatible")).size(12.0).color(MUTED));
    }
    for b in browsers {
        let Some(app) = app_of(&snap.apps, b.browser) else { continue };
        let t = b.tabs;
        ui.horizontal(|ui| {
            let summary =
                t!("tabs.summary", name = app.name, total = t.total, discarded = t.discarded, candidates = t.candidates);
            chip(ui, &summary, BLUE);
            let running = b.discard == Some(Discard::Running);
            let button = ui
                .add_enabled(
                    t.candidates > 0 && !running && controls.confirm.is_none(),
                    egui::Button::new(t!("tabs.discard", count = t.candidates)).small(),
                )
                .on_hover_text(t!("tabs.explain"));
            if button.clicked() {
                controls.confirm = Some(Bulk::Discard(b.browser));
            }
            let run = controls.last_discard.as_ref().filter(|r| r.browser == b.browser);
            match (b.discard, run.map(|r| r.change)) {
                (Some(Discard::Running), _) => {
                    ui.spinner();
                    ui.label(RichText::new(t!("tabs.running")).size(12.0).color(MUTED));
                }
                (Some(Discard::Done { discarded, .. }), Some(Some(change))) => {
                    chip(ui, &t!("tabs.result", count = discarded, change = fmt_change(change)), GREEN);
                }
                (Some(Discard::Done { discarded, .. }), Some(None)) => {
                    ui.label(RichText::new(t!("tabs.measuring", count = discarded)).size(12.0).color(MUTED));
                }
                _ => {}
            }
        });
    }
}

/// How a growing app's floor rose, with a small chart of the per-minute floors.
fn growth_help(ui: &mut Ui, g: &Growth) {
    let minutes = g.span.as_secs() / 60;
    ui.label(t!(
        "growth.status_help",
        h = minutes / 60,
        m = minutes % 60,
        low = fmt_bytes(g.low),
        current = fmt_bytes(g.current)
    ));
    let (rect, _) = ui.allocate_exact_size(vec2(280.0, 56.0), Sense::hover());
    let (Some(&(first, _)), Some(&(last, _))) = (g.floors.first(), g.floors.last()) else { return };
    // Scaled from zero, so the height shows how much of the app's memory is growth.
    let max = g.floors.iter().map(|&(_, b)| b).max().unwrap_or(1).max(1) as f32;
    let span = (last - first).max(1) as f32;
    let points = g
        .floors
        .iter()
        .map(|&(m, b)| {
            egui::pos2(
                rect.left() + rect.width() * (m - first) as f32 / span,
                rect.bottom() - rect.height() * b as f32 / max,
            )
        })
        .collect();
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(4), TRACK);
    painter.add(egui::Shape::line(points, Stroke::new(1.5, ORANGE)));
}

/// Progress or result of the latest close request.
fn close_row(ui: &mut Ui, controls: &Controls) {
    if let Some(closing) = &controls.closing {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new(t!("close.running", name = closing.name)).size(12.0).color(MUTED));
        });
    } else if let Some(r) = &controls.last_close {
        let name = r.name.as_str();
        ui.horizontal(|ui| {
            let note = match r.result {
                Ok(Outcome::Closed) => {
                    chip(ui, &t!("close.closed", name = name, size = fmt_bytes(r.private)), GREEN);
                    return;
                }
                Ok(Outcome::InBackground) => t!("close.in_background", name = name),
                Ok(Outcome::StillOpen) => t!("close.still_open", name = name),
                Err(refusal) => t!("close.refused", name = name, reason = t!(refusal_key(refusal))),
            };
            ui.label(RichText::new(note).size(12.0).color(AMBER));
        });
    }
}

fn refusal_key(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::NoWindow => "close.no_window",
        Refusal::NotResponding => "close.not_responding",
        Refusal::Denied => "close.denied",
    }
}
