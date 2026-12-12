//! The physical page map window, opened from the memory composition card.
//!
//! A floating egui window rather than a block inside the dashboard: the map
//! needs about 830 x 700 points, which would push the applications table off
//! screen, and closing the window is a clear moment to drop the scan result
//! (it is never kept anywhere else). It opens no OS window and no extra GL
//! context, so memwarden's own memory stays as it is.
//!
//! Without administrator rights it shows the RAM ranges and address holes
//! from the registry. Scans run only when the user presses the button, on the
//! `pfnmap` thread; this module only draws the result.

use std::sync::Arc;
use std::time::Instant;

use eframe::egui::{
    self, Align, Color32, CornerRadius, Layout, Mesh, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};
use rust_i18n::t;

use crate::pfngrid::{Accumulator, Cell, KernelPart, PfnMap, SIDE, Usage, kernel_parts, share_level, stripes};
use crate::pfnlayout::{PAGE_SIZE, PfnRange, holes};
use crate::pfnmap::{self, Running, Scan, ScanError};
use crate::theme::{AMBER, BLUE, MUTED, ORANGE, RED, TEXT, TRACK, VIOLET};

/// Verification only: `MEMWARDEN_PFNMAP_VERIFY=open` opens the window at
/// start, `scan` also starts a scan (when elevated). Both pin the window at
/// `WINDOW_POS`, show draw timings and ignore the real mouse over the map.
/// Unset, nothing changes. Posted mouse messages proved unreliable (the real
/// cursor wins), so the verification script sets the state instead:
const VERIFY_ENV: &str = "MEMWARDEN_PFNMAP_VERIFY";
/// `program` or `program:N`: the single-program view of program N (default
/// 0, the largest) once a scan is done.
const VERIFY_VIEW_ENV: &str = "MEMWARDEN_PFNMAP_VIEW";
/// `col,row`: the cell whose details the side panel shows.
const VERIFY_HOVER_ENV: &str = "MEMWARDEN_PFNMAP_HOVER";
/// In verification mode the OS window title ends with the map's state, such
/// as `[pfnmap scanned]`, so the script can wait for it and report failures.
/// Not translated: it is read by the script, not by people.
const VERIFY_TITLE: &str = "memwarden [pfnmap {}]";
const SIDE_PANEL: f32 = 270.0;
const AXIS: f32 = 52.0;
const SUMMARY_HEIGHT: f32 = 40.0;
const WINDOW_POS: Pos2 = pos2(40.0, 40.0);

const PRIVATE_COLOR: Color32 = BLUE;
const FILE_COLOR: Color32 = Color32::from_rgb(0x2f, 0xb5, 0xa3);
/// The same pink and navy as kernel and standby in the composition bar.
const KERNEL_COLOR: Color32 = Color32::from_rgb(0xf4, 0x72, 0xb6);
const STANDBY_COLOR: Color32 = Color32::from_rgb(0x2b, 0x4a, 0x6f);
const FREE_COLOR: Color32 = Color32::from_rgb(0x3b, 0x45, 0x56);
const LIST5_COLOR: Color32 = VIOLET;
const NOT_READ_COLOR: Color32 = Color32::from_rgb(0x5b, 0x64, 0x73);
const HOLE_COLOR: Color32 = Color32::from_rgb(0xf1, 0xf5, 0xf9);
/// Program view: absent, then the five fixed steps of `share_level`.
const LEVEL_COLORS: [Color32; 6] = [
    Color32::from_rgb(0x26, 0x2d, 0x3a),
    Color32::from_rgb(0x55, 0x3a, 0x2a),
    Color32::from_rgb(0x84, 0x4f, 0x2c),
    Color32::from_rgb(0xb4, 0x66, 0x2f),
    Color32::from_rgb(0xdc, 0x7c, 0x33),
    ORANGE,
];
const LEVEL_LABELS: [&str; 5] = ["< 1%", "1–3%", "3–10%", "10–30%", "≥ 30%"];

fn usage_color(u: Usage) -> Color32 {
    match u {
        Usage::Private => PRIVATE_COLOR,
        Usage::FileShared => FILE_COLOR,
        Usage::Kernel => KERNEL_COLOR,
        Usage::Standby => STANDBY_COLOR,
        Usage::Free => FREE_COLOR,
        Usage::List5 => LIST5_COLOR,
        Usage::NotRead => NOT_READ_COLOR,
        Usage::Hole => HOLE_COLOR,
    }
}

fn usage_key(u: Usage) -> &'static str {
    match u {
        Usage::Private => "pfnmap.usage.private",
        Usage::FileShared => "pfnmap.usage.file_shared",
        Usage::Kernel => "pfnmap.usage.kernel",
        Usage::Standby => "pfnmap.usage.standby",
        Usage::Free => "pfnmap.usage.free",
        Usage::List5 => "pfnmap.usage.list5",
        Usage::NotRead => "pfnmap.usage.not_read",
        Usage::Hole => "pfnmap.usage.hole",
    }
}

fn usage_help_key(u: Usage) -> &'static str {
    match u {
        Usage::Private => "pfnmap.usage.private_help",
        Usage::FileShared => "pfnmap.usage.file_shared_help",
        Usage::Kernel => "pfnmap.usage.kernel_help",
        Usage::Standby => "pfnmap.usage.standby_help",
        Usage::Free => "pfnmap.usage.free_help",
        Usage::List5 => "pfnmap.usage.list5_help",
        Usage::NotRead => "pfnmap.usage.not_read_help",
        Usage::Hole => "pfnmap.usage.hole_help",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Usage,
    Program,
}

/// What the cached mesh was built for.
#[derive(Clone, Copy, PartialEq)]
struct MeshKey {
    origin: Pos2,
    cell: f32,
    generation: u64,
    mode: Mode,
    program: u32,
}

#[derive(Default)]
struct Timing {
    /// Last mesh rebuild.
    build_ms: f32,
    /// Map drawing per frame (cached mesh, hover, labels), smoothed.
    grid_ms: f32,
}

pub struct PfnView {
    open: bool,
    verify: bool,
    autoscan: bool,
    /// Verification: program view to show after the scan, and the pinned cell.
    verify_program: Option<u32>,
    verify_hover: Option<usize>,
    /// Verification: the state last put in the window title.
    verify_state: String,
    /// Verification: what became of the automatic scan, for the title.
    autoscan_note: &'static str,
    /// The registry outline, read when the window opens.
    ranges: Option<Option<Vec<PfnRange>>>,
    outline: Option<PfnMap>,
    running: Option<Running>,
    result: Option<Result<Scan, ScanError>>,
    /// Bumped whenever the drawn map changes.
    generation: u64,
    mode: Mode,
    program: u32,
    mesh: Option<(MeshKey, Arc<Mesh>)>,
    timing: Timing,
    /// Set when the user pressed "Restart as administrator…"; taken by `show`.
    elevate_requested: bool,
}

impl PfnView {
    pub fn new() -> Self {
        let verify = std::env::var(VERIFY_ENV).ok().map(|v| v.trim().to_ascii_lowercase());
        let verify = verify.as_deref();
        PfnView {
            open: matches!(verify, Some("open" | "scan")),
            verify: matches!(verify, Some("open" | "scan")),
            autoscan: verify == Some("scan"),
            verify_program: verify
                .and(std::env::var(VERIFY_VIEW_ENV).ok())
                .and_then(|v| parse_verify_view(&v)),
            verify_hover: verify
                .and(std::env::var(VERIFY_HOVER_ENV).ok())
                .and_then(|v| parse_verify_cell(&v)),
            verify_state: String::new(),
            autoscan_note: if verify == Some("scan") { "autoscan:pending" } else { "" },
            ranges: None,
            outline: None,
            running: None,
            result: None,
            generation: 0,
            mode: Mode::Usage,
            program: 0,
            mesh: None,
            timing: Timing::default(),
            elevate_requested: false,
        }
    }

    pub fn open(&mut self) {
        self.open = true;
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        if self.running.is_some() {
            return;
        }
        match pfnmap::start(ctx.clone()) {
            Ok(r) => self.running = Some(r),
            Err(e) => {
                self.result = Some(Err(e));
                self.generation += 1;
            }
        }
    }

    /// Drops everything the window showed: closing it discards the scan.
    fn discard(&mut self) {
        self.ranges = None;
        self.outline = None;
        self.result = None;
        self.mesh = None;
        self.mode = Mode::Usage;
        self.program = 0;
        self.generation += 1;
    }

    fn map(&self) -> Option<&PfnMap> {
        match &self.result {
            Some(Ok(scan)) => Some(&scan.map),
            _ => self.outline.as_ref(),
        }
    }

    fn scanned(&self) -> Option<&Scan> {
        self.result.as_ref().and_then(|r| r.as_ref().ok())
    }

    /// Draws the window when open. `frame_cpu` is eframe's CPU time of the
    /// last frame, shown with the draw timings in verification mode.
    /// Returns whether the user asked to restart memwarden as administrator
    /// (the caller asks for confirmation first).
    pub fn show(&mut self, ctx: &egui::Context, frame_cpu: Option<f32>) -> bool {
        // A scan that finishes after the window was closed is dropped.
        if let Some(done) = self.running.as_ref().and_then(Running::poll) {
            self.running = None;
            if self.open {
                if done.is_ok() {
                    self.program = 0;
                    if let Some(p) = self.verify_program {
                        self.mode = Mode::Program;
                        self.program = p;
                    }
                }
                self.result = Some(done);
                self.generation += 1;
            }
        }
        if !self.open {
            return false;
        }
        if self.ranges.is_none() {
            let ranges = pfnmap::registry_ranges();
            self.outline = ranges.as_deref().map(Accumulator::outline);
            self.ranges = Some(ranges);
            self.generation += 1;
        }
        if self.autoscan {
            self.autoscan = false;
            if pfnmap::is_elevated() {
                self.start_scan(ctx);
                self.autoscan_note = if self.running.is_some() { "autoscan:started" } else { "autoscan:refused" };
            } else {
                self.autoscan_note = "autoscan:not-elevated";
            }
        }
        if self.verify {
            let state = self.verify_state_now();
            if state != self.verify_state {
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(VERIFY_TITLE.replace("{}", &state)));
                self.verify_state = state;
            }
        }
        let cell = ((ctx.content_rect().height() - 260.0) / SIDE as f32).floor().clamp(6.0, 10.0);
        let mut open = true;
        let mut window = egui::Window::new(t!("pfnmap.title"))
            // The title changes with the language; the id must not.
            .id(egui::Id::unique("pfnmap"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_pos(WINDOW_POS);
        if self.verify {
            // egui remembers where the window was dragged to; the verification
            // script clicks at fixed points, so it stays put there.
            window = window.fixed_pos(WINDOW_POS);
        }
        window.show(ctx, |ui| self.contents(ui, cell, frame_cpu));
        if !open {
            self.open = false;
            self.discard();
        }
        std::mem::take(&mut self.elevate_requested)
    }

    /// Verification: what the window shows now, for the window title.
    fn verify_state_now(&self) -> String {
        let view = if self.mode == Mode::Program { format!(" program:{}", self.program) } else { String::new() };
        let hover = self.verify_hover.map_or(String::new(), |i| format!(" cell:{},{}", i % SIDE, i / SIDE));
        let state = match (&self.running, &self.result) {
            (Some(_), _) => "scanning".to_string(),
            (None, Some(Ok(_))) => "scanned".to_string(),
            (None, Some(Err(e))) => format!("error-{}", error_code(e)),
            (None, None) if self.outline.is_some() && !pfnmap::is_elevated() => "outline not-elevated".to_string(),
            (None, None) if self.outline.is_some() => "outline".to_string(),
            (None, None) => "no-ranges".to_string(),
        };
        let note = if self.autoscan_note.is_empty() { String::new() } else { format!(" {}", self.autoscan_note) };
        format!("{state}{view}{hover}{note}")
    }

    fn contents(&mut self, ui: &mut Ui, cell: f32, frame_cpu: Option<f32>) {
        let elevated = pfnmap::is_elevated();
        let small = |text: String| RichText::new(text).size(12.0).color(MUTED);
        ui.spacing_mut().item_spacing.y = 8.0;

        // Scan button and its status, on one line.
        ui.horizontal(|ui| {
            let label = if self.scanned().is_some() { t!("pfnmap.rescan") } else { t!("pfnmap.scan") };
            let button = ui
                .add_enabled(elevated && self.running.is_none(), egui::Button::new(label))
                .on_hover_text(t!("pfnmap.scan_help"))
                .on_disabled_hover_text(if elevated { t!("pfnmap.scanning") } else { t!("pfnmap.scan_disabled") });
            if button.clicked() {
                self.start_scan(ui.ctx());
            }
            if !elevated && ui.button(t!("elevate.button")).on_hover_text(t!("elevate.button_help")).clicked() {
                self.elevate_requested = true;
            }
            if let Some(r) = &self.running {
                ui.add(egui::ProgressBar::new(r.progress.fraction()).desired_width(220.0).show_percentage());
                ui.label(small(t!("pfnmap.scanning").into_owned()));
            } else {
                match &self.result {
                    Some(Ok(s)) => {
                        let text = t!(
                            "pfnmap.scanned",
                            time = s.taken,
                            pages = fmt_count(s.pages),
                            secs = format!("{:.1}", s.secs)
                        );
                        ui.label(small(text.into_owned()));
                        if s.failed_batches > 0 {
                            ui.label(RichText::new(t!("pfnmap.failed_batches", count = s.failed_batches)).size(12.0).color(AMBER));
                        }
                    }
                    Some(Err(e)) => {
                        ui.label(RichText::new(error_text(e)).size(12.0).color(RED));
                    }
                    None if elevated => {
                        ui.label(small(t!("pfnmap.ready").into_owned()));
                    }
                    None => {
                        ui.label(RichText::new(t!("pfnmap.need_admin")).size(12.0).color(AMBER));
                    }
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let span = self.map().map_or(0, |m| m.span * PAGE_SIZE);
                ui.add(egui::Label::new(RichText::new("ⓘ").size(13.0).color(MUTED)).selectable(false))
                    .on_hover_cursor(egui::CursorIcon::Help)
                    .on_hover_text(t!("pfnmap.help", cell = fmt_size(span)));
            });
        });

        // View mode and the program picker.
        let owners_known = self.scanned().is_some_and(|s| s.map.owners_known() && !s.map.programs.is_empty());
        if !owners_known {
            self.mode = Mode::Usage;
        }
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.mode, Mode::Usage, t!("pfnmap.mode.usage"));
            ui.add_enabled_ui(owners_known, |ui| {
                ui.radio_value(&mut self.mode, Mode::Program, t!("pfnmap.mode.program"))
                    .on_disabled_hover_text(t!("pfnmap.program_disabled"));
            });
            let mut picked = self.program;
            if self.mode == Mode::Program
                && let Some(scan) = self.scanned()
            {
                let programs = &scan.map.programs;
                let current = programs.get(picked as usize).map_or(String::new(), |p| p.name.clone());
                egui::ComboBox::from_id_salt("pfnmap.program").selected_text(current).width(240.0).show_ui(ui, |ui| {
                    for (i, p) in programs.iter().enumerate() {
                        ui.selectable_value(&mut picked, i as u32, format!("{}  ·  {}", p.name, fmt_size(p.pages * PAGE_SIZE)));
                    }
                });
            }
            self.program = picked;
        });

        // About the whole map. Two lines are kept for it, so the map does not
        // move when the text changes.
        let top = ui.cursor().top();
        ui.horizontal_wrapped(|ui| self.summary(ui));
        let used = ui.cursor().top() - top;
        ui.add_space((SUMMARY_HEIGHT - used).max(0.0));

        let Some(map) = self.map() else {
            ui.label(RichText::new(t!("pfnmap.no_ranges")).size(12.0).color(AMBER));
            return;
        };
        let t0 = Instant::now();
        let mut hovered = None;
        let map_size = vec2(AXIS + SIDE as f32 * cell, SIDE as f32 * cell);
        let key_base = (self.generation, self.mode, self.program);
        let mut rebuilt = None;
        ui.horizontal_top(|ui| {
            let (rect, response) = ui.allocate_exact_size(map_size, Sense::hover());
            let origin = pos2(rect.left() + AXIS, rect.top());
            let key = MeshKey { origin, cell, generation: key_base.0, mode: key_base.1, program: key_base.2 };
            let mesh = match &self.mesh {
                Some((k, m)) if *k == key => m.clone(),
                _ => {
                    let t = Instant::now();
                    let m = Arc::new(build_mesh(map, origin, cell, key.mode, key.program));
                    rebuilt = Some((key, m.clone(), t.elapsed().as_secs_f32() * 1000.0));
                    m
                }
            };
            let painter = ui.painter_at(rect);
            painter.add(egui::Shape::mesh(mesh));
            axis_labels(&painter, map, origin, cell);
            if self.verify {
                hovered = self.verify_hover;
            } else if let Some(pos) = response.hover_pos() {
                let (col, row) = (((pos.x - origin.x) / cell).floor(), ((pos.y - origin.y) / cell).floor());
                if (0.0..SIDE as f32).contains(&col) && (0.0..SIDE as f32).contains(&row) {
                    hovered = Some(row as usize * SIDE + col as usize);
                }
            }
            hovered = hovered.filter(|&i| i < map.cells.len());
            if let Some(i) = hovered {
                let r = cell_rect(origin, cell, i);
                painter.rect_stroke(r.expand(1.0), CornerRadius::ZERO, Stroke::new(1.5, TEXT), StrokeKind::Outside);
            }
            ui.add_space(12.0);
            ui.vertical(|ui| {
                ui.set_width(SIDE_PANEL);
                ui.spacing_mut().item_spacing.y = 4.0;
                match hovered {
                    Some(i) => self.cell_details(ui, map, i),
                    None => {
                        ui.label(small(t!("pfnmap.hover_hint").into_owned()));
                    }
                }
                ui.add_space(10.0);
                ui.separator();
                self.legend(ui, map);
            });
        });
        if let Some((key, mesh, ms)) = rebuilt {
            self.mesh = Some((key, mesh));
            self.timing.build_ms = ms;
        }
        let ms = t0.elapsed().as_secs_f32() * 1000.0;
        self.timing.grid_ms = if self.timing.grid_ms == 0.0 { ms } else { self.timing.grid_ms * 0.9 + ms * 0.1 };

        if !elevated {
            ui.label(RichText::new(t!("pfnmap.need_admin_detail")).size(12.0).color(MUTED));
        }
        if self.verify {
            let text = t!(
                "pfnmap.timing",
                grid = format!("{:.2}", self.timing.grid_ms),
                build = format!("{:.2}", self.timing.build_ms),
                frame = frame_cpu.map_or("-".into(), |s| format!("{:.1}", s * 1000.0))
            );
            ui.label(small(text.into_owned()));
        }
    }

    fn summary(&self, ui: &mut Ui) {
        let small = |text: String| RichText::new(text).size(12.0).color(MUTED);
        let ranges = self.ranges.as_ref().and_then(|r| r.as_ref());
        match self.scanned() {
            Some(scan) if self.mode == Mode::Program => {
                let m = &scan.map;
                let Some(p) = m.programs.get(self.program as usize) else { return };
                let presence = m.presence(self.program);
                let pct_cells = presence.cells as f64 * 100.0 / presence.ram_cells.max(1) as f64;
                let text = t!(
                    "pfnmap.program_summary",
                    size = fmt_size(p.pages * PAGE_SIZE),
                    count = p.processes,
                    cells = format!("{pct_cells:.0}"),
                    max = format!("{:.1}", presence.max_share * 100.0),
                    run = format!("{:.2}", p.pages as f64 / p.runs.max(1) as f64)
                );
                ui.label(RichText::new(text).size(12.5).color(TEXT));
            }
            Some(scan) => {
                let m = &scan.map;
                let ram: u64 = Usage::ALL.iter().filter(|&&u| u != Usage::Hole).map(|u| m.totals[u.index()]).sum();
                ui.label(small(
                    t!("pfnmap.scan_summary", ram = fmt_size(ram * PAGE_SIZE), holes = fmt_size(m.totals[Usage::Hole.index()] * PAGE_SIZE))
                        .into_owned(),
                ));
                let pct = format!("{:.1}", m.coverage() * 100.0);
                if m.owners_known() {
                    let method = m.method.unwrap_or("-");
                    ui.label(small(t!("pfnmap.owners", pct = pct, method = method).into_owned()));
                } else {
                    ui.label(RichText::new(t!("pfnmap.owners_unknown", pct = pct)).size(12.0).color(AMBER));
                }
                if scan.vm_running {
                    ui.label(RichText::new(t!("pfnmap.vm_note")).size(12.0).color(AMBER))
                        .on_hover_text(t!("pfnmap.vm_note_help"));
                }
            }
            None => {
                if let Some(r) = ranges {
                    let ram: u64 = r.iter().map(|x| x.count).sum();
                    let hole: u64 = holes(r).iter().map(|h| h.count).sum();
                    ui.label(small(
                        t!(
                            "pfnmap.outline",
                            ram = fmt_size(ram * PAGE_SIZE),
                            ranges = r.len(),
                            holes = fmt_size(hole * PAGE_SIZE)
                        )
                        .into_owned(),
                    ));
                }
            }
        }
    }

    fn cell_details(&self, ui: &mut Ui, map: &PfnMap, i: usize) {
        let (first, end) = map.cell_pages(i);
        let (from, to) = (first * PAGE_SIZE, end * PAGE_SIZE);
        ui.label(RichText::new(format!("{} – {}", fmt_gb(from), fmt_gb(to))).size(13.0).strong());
        ui.label(RichText::new(format!("{} – {}", fmt_hex(from), fmt_hex(to.saturating_sub(1)))).size(11.5).monospace().color(MUTED));
        let c = &map.cells[i];
        let pages = c.pages().max(1);
        let scanned = self.scanned().is_some();
        for (u, _, _) in stripes(&c.usage) {
            let pct = f64::from(c.usage[u.index()]) * 100.0 / f64::from(pages);
            let label = if !scanned && u == Usage::NotRead { t!("pfnmap.usage.ram") } else { t!(usage_key(u)) };
            legend_row(ui, usage_color(u), &label, &fmt_pct(pct));
        }
        let Some(scan) = self.scanned() else { return };
        if c.ram() == 0 || c.usage[Usage::Private.index()] == 0 {
            return;
        }
        ui.add_space(6.0);
        ui.label(RichText::new(t!("pfnmap.top_owners")).size(12.0).color(MUTED));
        if !scan.map.owners_known() {
            ui.label(RichText::new(t!("pfnmap.no_owners")).size(12.0).color(AMBER));
            return;
        }
        let ram = f64::from(c.ram());
        let line = |ui: &mut Ui, name: &str, n: u32, strong: bool| {
            let text = RichText::new(format!("{name}  {}", fmt_pct(f64::from(n) * 100.0 / ram))).size(12.0);
            ui.label(if strong { text.color(ORANGE).strong() } else { text.color(TEXT) });
        };
        for &(p, n) in top_owners(c) {
            let name = scan.map.programs.get(p as usize).map_or("?", |p| p.name.as_str());
            line(ui, name, n, self.mode == Mode::Program && p == self.program);
        }
        if c.unknown > 0 {
            line(ui, &t!("pfnmap.unknown_owner"), c.unknown, false);
        }
        if self.mode == Mode::Program
            && !top_owners(c).iter().any(|&(p, _)| p == self.program)
            && let Some(p) = scan.map.programs.get(self.program as usize)
        {
            ui.label(RichText::new(t!("pfnmap.selected_share", name = p.name, pct = fmt_pct(c.share(self.program) * 100.0))).size(12.0).color(ORANGE));
        }
    }

    fn legend(&self, ui: &mut Ui, map: &PfnMap) {
        let scanned = self.scanned().is_some();
        if self.mode == Mode::Program && scanned {
            legend_row(ui, LEVEL_COLORS[0], &t!("pfnmap.scale.none"), "");
            for (i, label) in LEVEL_LABELS.iter().enumerate() {
                legend_row(ui, LEVEL_COLORS[i + 1], &t!("pfnmap.scale.share", range = label), "");
            }
            legend_row(ui, HOLE_COLOR, &t!("pfnmap.usage.hole"), "");
            ui.label(RichText::new(t!("pfnmap.scale.help")).size(11.5).color(MUTED));
            return;
        }
        for u in Usage::ALL {
            let n = map.totals[u.index()];
            // Before a scan only RAM (not read) and holes exist; failed batches show only when there are some.
            let show = if scanned { u != Usage::NotRead || n > 0 } else { matches!(u, Usage::NotRead | Usage::Hole) };
            if !show {
                continue;
            }
            let label = if !scanned && u == Usage::NotRead { t!("pfnmap.usage.ram") } else { t!(usage_key(u)) };
            legend_row(ui, usage_color(u), &label, &fmt_size(n * PAGE_SIZE)).on_hover_text(t!(usage_help_key(u)));
            // What the kernel pages are: pools alone are often far less.
            if scanned && u == Usage::Kernel {
                for (part, pages) in kernel_parts(&map.kernel_uses) {
                    ui.horizontal(|ui| {
                        ui.add_space(17.0);
                        let small = |s: String| RichText::new(s).size(11.5).color(MUTED);
                        ui.add(egui::Label::new(small(t!(kernel_part_key(part)).into_owned())).selectable(false));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add(egui::Label::new(small(fmt_size(pages * PAGE_SIZE))).selectable(false));
                        });
                    });
                }
            }
        }
    }
}

/// The five programs holding most of the cell.
fn top_owners(c: &Cell) -> &[(u32, u32)] {
    &c.programs[..c.programs.len().min(5)]
}

fn legend_row(ui: &mut Ui, color: Color32, label: &str, value: &str) -> egui::Response {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (r, _) = ui.allocate_exact_size(vec2(11.0, 11.0), Sense::hover());
        ui.painter().rect_filled(r, CornerRadius::same(2), color);
        ui.painter().rect_stroke(r, CornerRadius::same(2), Stroke::new(1.0, TRACK), StrokeKind::Inside);
        ui.add(egui::Label::new(RichText::new(label).size(12.0).color(TEXT)).selectable(false));
        if !value.is_empty() {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(value).size(12.0).color(MUTED)).selectable(false));
            });
        }
    })
    .response
}

fn cell_rect(origin: Pos2, cell: f32, i: usize) -> Rect {
    let (col, row) = ((i % SIDE) as f32, (i / SIDE) as f32);
    // One point of background between cells.
    Rect::from_min_size(pos2(origin.x + col * cell, origin.y + row * cell), vec2(cell - 1.0, cell - 1.0))
}

/// The whole grid as one mesh, rebuilt only when the map, mode, program or
/// position changes; drawing a cached mesh costs one `Arc` clone per frame.
fn build_mesh(map: &PfnMap, origin: Pos2, cell: f32, mode: Mode, program: u32) -> Mesh {
    let mut mesh = Mesh::default();
    mesh.reserve_vertices(map.cells.len() * 4 * 3);
    mesh.reserve_triangles(map.cells.len() * 2 * 3);
    for (i, c) in map.cells.iter().enumerate() {
        let r = cell_rect(origin, cell, i);
        let x = |f: f32| r.left() + r.width() * f;
        let part = |mesh: &mut Mesh, x0: f32, x1: f32, color: Color32| {
            if x1 > x0 {
                mesh.add_colored_rect(Rect::from_min_max(pos2(x(x0), r.top()), pos2(x(x1), r.bottom())), color);
            }
        };
        match mode {
            Mode::Usage => {
                for (u, x0, x1) in stripes(&c.usage) {
                    part(&mut mesh, x0, x1, usage_color(u));
                }
            }
            Mode::Program => {
                let pages = c.pages();
                if pages == 0 {
                    continue;
                }
                // RAM first, then the address hole, as in the usage view.
                let ram = c.ram() as f32 / pages as f32;
                let color = if c.ram() > 0 && c.usage[Usage::NotRead.index()] == c.ram() {
                    NOT_READ_COLOR
                } else {
                    LEVEL_COLORS[share_level(c.share(program))]
                };
                part(&mut mesh, 0.0, ram, color);
                part(&mut mesh, ram, 1.0, HOLE_COLOR);
            }
        }
    }
    mesh
}

/// Physical address at the start of every eighth row.
fn axis_labels(painter: &egui::Painter, map: &PfnMap, origin: Pos2, cell: f32) {
    let font = egui::FontId::proportional(10.5);
    for row in (0..SIDE).step_by(8) {
        let i = row * SIDE;
        if i >= map.cells.len() {
            break;
        }
        let addr = map.cell_pages(i).0 * PAGE_SIZE;
        let pos = pos2(origin.x - 6.0, origin.y + row as f32 * cell + (cell - 1.0) / 2.0);
        painter.text(pos, egui::Align2::RIGHT_CENTER, fmt_gb(addr), font.clone(), MUTED);
    }
}

fn kernel_part_key(p: KernelPart) -> &'static str {
    match p {
        KernelPart::PageTable => "pfnmap.kernel.page_table",
        KernelPart::PagedPool => "pfnmap.kernel.paged_pool",
        KernelPart::NonPagedPool => "pfnmap.kernel.nonpaged_pool",
        KernelPart::SystemPte => "pfnmap.kernel.system_pte",
        KernelPart::SessionPrivate => "pfnmap.kernel.session_private",
        KernelPart::Awe => "pfnmap.kernel.awe",
        KernelPart::DriverLocked => "pfnmap.kernel.driver_locked",
        KernelPart::KernelStack => "pfnmap.kernel.kernel_stack",
        KernelPart::Other => "pfnmap.kernel.other",
    }
}

/// `program` or `program:N`.
fn parse_verify_view(v: &str) -> Option<u32> {
    match v.split_once(':') {
        None if v == "program" => Some(0),
        Some(("program", n)) => n.parse().ok(),
        _ => None,
    }
}

/// `col,row` within the 64 x 64 grid, as a cell index.
fn parse_verify_cell(v: &str) -> Option<usize> {
    let (c, r) = v.split_once(',')?;
    let (c, r): (usize, usize) = (c.trim().parse().ok()?, r.trim().parse().ok()?);
    (c < SIDE && r < SIDE).then_some(r * SIDE + c)
}

/// Short code of a scan error for the verification title.
fn error_code(e: &ScanError) -> String {
    match e {
        ScanError::Busy => "busy".into(),
        ScanError::NotElevated => "not-elevated".into(),
        ScanError::Privilege(_) => "privilege".into(),
        ScanError::Unsupported(status) => format!("unsupported-{status}"),
        ScanError::Failed => "failed".into(),
    }
}

fn error_text(e: &ScanError) -> String {
    match e {
        ScanError::Busy => t!("pfnmap.error.busy").into_owned(),
        ScanError::NotElevated => t!("pfnmap.scan_disabled").into_owned(),
        ScanError::Privilege(detail) => t!("pfnmap.error.privilege", detail = detail).into_owned(),
        ScanError::Unsupported(status) => t!("pfnmap.error.unsupported", status = status).into_owned(),
        ScanError::Failed => t!("pfnmap.error.failed").into_owned(),
    }
}

const GB: f64 = 1024.0 * 1024.0 * 1024.0;

fn fmt_gb(bytes: u64) -> String {
    format!("{:.2} GB", bytes as f64 / GB)
}

fn fmt_size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= 1024.0 * 1024.0 {
        format!("{:.1} MB", b / (1024.0 * 1024.0))
    } else {
        format!("{:.0} KB", b / 1024.0)
    }
}

/// "0x3_1000_0000": hexadecimal in groups of four digits.
fn fmt_hex(v: u64) -> String {
    let digits = format!("{v:X}");
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(4) {
            out.push('_');
        }
        out.push(ch);
    }
    format!("0x{out}")
}

/// A percentage with one decimal; shares too small to show as 0.1 are "<0.1%".
fn fmt_pct(pct: f64) -> String {
    if pct > 0.0 && pct < 0.05 { "<0.1%".into() } else { format!("{pct:.1}%") }
}

/// "8,348,127".
fn fmt_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_formats() {
        assert_eq!(fmt_hex(0x3_1000_0000), "0x3_1000_0000");
        assert_eq!(fmt_hex(0xFFF), "0xFFF");
        assert_eq!(fmt_hex(0), "0x0");
        assert_eq!(fmt_count(8_348_127), "8,348,127");
        assert_eq!(fmt_count(999), "999");
        assert_eq!(fmt_size(8 << 20), "8.0 MB");
        assert_eq!(fmt_gb(3 << 30), "3.00 GB");
        assert_eq!(fmt_pct(0.0), "0.0%");
        assert_eq!(fmt_pct(0.01), "<0.1%");
        assert_eq!(fmt_pct(9.64), "9.6%");
    }

    #[test]
    fn verify_settings_parse() {
        assert_eq!(parse_verify_view("program"), Some(0));
        assert_eq!(parse_verify_view("program:3"), Some(3));
        assert_eq!(parse_verify_view("usage"), None);
        assert_eq!(parse_verify_cell("20,30"), Some(30 * 64 + 20));
        assert_eq!(parse_verify_cell("64,0"), None);
        assert_eq!(parse_verify_cell("x"), None);
    }

    #[test]
    fn level_colors_brighten_with_share() {
        let luma = |c: Color32| u32::from(c.r()) * 3 + u32::from(c.g()) * 6 + u32::from(c.b());
        assert!(LEVEL_COLORS.windows(2).all(|w| luma(w[0]) < luma(w[1])));
        assert_eq!(LEVEL_LABELS.len() + 1, LEVEL_COLORS.len());
    }

    /// Mesh building for a full 4,096-cell map with every usage in every
    /// cell (the worst case), and its size. Run with `--nocapture` for timings.
    #[test]
    fn full_map_mesh_cost() {
        let mut acc = Accumulator::new(8 << 20);
        let mut u1s = Vec::new();
        for list in [0u8, 2, 5, 6] {
            for use_desc in [0u8, 1, 5] {
                u1s.push(u64::from(use_desc) | (u64::from(list) << 4) | ((use_desc as u64 + 1) << 9));
            }
        }
        for p in 0..(8u64 << 20) {
            acc.add_page(p, p, u1s[(p % u1s.len() as u64) as usize]);
        }
        acc.add_span(0, 512, Usage::Hole);
        let res = crate::pfngrid::Resolution { key_pid: [(1, 1)].into(), method: None };
        let names = [(1u32, "a.exe".to_string())].into();
        let map = acc.finish(&res, &names);
        for mode in [Mode::Usage, Mode::Program] {
            let t = Instant::now();
            let mesh = build_mesh(&map, Pos2::ZERO, 10.0, mode, 0);
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            println!("{} vertices, built in {ms:.2} ms", mesh.vertices.len());
            assert!(mesh.vertices.len() <= map.cells.len() * Usage::COUNT * 4);
            assert!(mesh.is_valid());
        }
    }
}
