//! The journal window: records grouped by boot, and one of them compared
//! with now (milestone M11).
//!
//! An egui window like the kernel pool window: it opens no OS window. The
//! list of records is read on a background thread when the window opens;
//! the selected record is read again from its file. Nothing here writes:
//! deleting goes through `Journal::delete_all`, after confirmation.
//!
//! Clicking a pool tag opens its curve across every record (milestone M13),
//! read on a background thread; only the figures it draws are kept, and
//! only until its window or this one closes.

use std::io;
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, Pos2, Rect, RichText, Sense, Shape, Stroke,
    Ui, pos2, vec2,
};
use egui_extras::{Column, TableBuilder};
use rust_i18n::t;

use crate::journal::{self, Boot, Entry, Figure, Index, Journal, Kind, Line, Record, SeriesPoint, Source, TagSeries};
use crate::pooltag::Tag;
use crate::poolview::{fmt_duration, fmt_signed, fmt_size};
use crate::theme::{AMBER, CARD, CARD_BORDER, CYAN, GREEN, MUTED, RED, TEXT, TRACK, VIOLET};

/// Verification only: a comma-separated list. `open` opens the window at
/// start, pinned at `WINDOW_POS`; `on` turns the journal on for this run
/// without saving the setting; `kernel`, `programs`, `ws` (programs by
/// private working set) or `tags` shows that section; `delete` opens the
/// delete confirmation; `curve=TAG` opens TAG's curve, pinned at
/// `CURVE_POS`, with `ref=compression`, `ref=nonpaged` or `ref=paged` as the
/// reference line. Unset, nothing changes.
const VERIFY_ENV: &str = "MEMWARDEN_JOURNAL_VERIFY";
const WINDOW_POS: Pos2 = pos2(40.0, 40.0);
const CURVE_POS: Pos2 = pos2(70.0, 250.0);
const CURVE: egui::Vec2 = egui::vec2(920.0, 280.0);
/// Records further apart than this are not joined by the curve
/// (memwarden was not running, or the journal was off).
const JOIN: i64 = 3 * journal::INTERVAL.as_secs() as i64;
const WIDTH: f32 = 1040.0;
const LIST_WIDTH: f32 = 300.0;
const ROW_HEIGHT: f32 = 22.0;
/// A change at least this large is highlighted.
const NOTABLE: i64 = 100 * 1024 * 1024;
/// A change in memory in use smaller than this reads "about the same".
const SAME: i64 = 50 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    System,
    Kernel,
    Programs,
    Tags,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Metric {
    Private,
    PrivateWs,
}

/// Verification flags from `VERIFY_ENV`.
pub struct Verify {
    pub open: bool,
    pub on: bool,
    section: Option<Section>,
    metric: Metric,
    delete: bool,
    curve: Option<Tag>,
    reference: Reference,
}

impl Verify {
    pub fn from_env() -> Verify {
        let raw = std::env::var(VERIFY_ENV).unwrap_or_default();
        // Tags are case-sensitive; the other flags are not.
        let curve = raw.split(',').find_map(|f| f.trim().strip_prefix("curve=")).and_then(|t| Tag::try_from(t.to_owned()).ok());
        let text = raw.to_ascii_lowercase();
        let flags: Vec<&str> = text.split(',').map(str::trim).filter(|f| !f.is_empty()).collect();
        let has = |f: &str| flags.contains(&f);
        let section = if has("kernel") {
            Some(Section::Kernel)
        } else if has("programs") || has("ws") {
            Some(Section::Programs)
        } else if has("tags") {
            Some(Section::Tags)
        } else {
            None
        };
        Verify {
            open: has("open"),
            on: has("on"),
            section,
            metric: if has("ws") { Metric::PrivateWs } else { Metric::Private },
            delete: has("delete"),
            curve,
            reference: if has("ref=compression") {
                Reference::Compression
            } else if has("ref=nonpaged") {
                Reference::Nonpaged
            } else if has("ref=paged") {
                Reference::Paged
            } else {
                Reference::None
            },
        }
    }
}

struct Loaded {
    index: Index,
    boots: Vec<Boot>,
}

/// The line drawn behind a tag's curve, on its own scale.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reference {
    None,
    Compression,
    Nonpaged,
    Paged,
}

impl Reference {
    fn of(self, p: &SeriesPoint) -> Option<u64> {
        match self {
            Reference::None => None,
            Reference::Compression => p.compression,
            Reference::Nonpaged => Some(p.nonpaged_pool),
            Reference::Paged => Some(p.paged_pool),
        }
    }

    fn key(self) -> &'static str {
        match self {
            Reference::None => "journal.curve.ref_none",
            Reference::Compression => "journal.fig.compression",
            Reference::Nonpaged => "journal.fig.nonpaged",
            Reference::Paged => "journal.fig.paged",
        }
    }
}

/// One tag's curve across the journal, while its window is open.
struct Curve {
    tag: Tag,
    loading: Option<Receiver<io::Result<TagSeries>>>,
    data: Option<Result<TagSeries, String>>,
    reference: Reference,
}

pub struct JournalView {
    open: bool,
    pinned: bool,
    loading: Option<Receiver<io::Result<Index>>>,
    /// `Journal::generation` the list was read at.
    generation: u64,
    loaded: Option<Result<Loaded, String>>,
    /// Boot whose records are listed, and the selected record (indexes into
    /// `loaded`).
    boot: Option<usize>,
    selected: Option<usize>,
    then: Option<Result<Record, String>>,
    section: Section,
    metric: Metric,
    confirm_delete: bool,
    curve: Option<Curve>,
    /// Verification: a curve to open once the journal folder is known.
    verify_curve: Option<(Tag, Reference)>,
}

impl JournalView {
    pub fn new(verify: &Verify) -> Self {
        JournalView {
            open: verify.open,
            pinned: verify.open,
            loading: None,
            generation: 0,
            loaded: None,
            boot: None,
            selected: None,
            then: None,
            section: verify.section.unwrap_or(Section::System),
            metric: verify.metric,
            confirm_delete: verify.delete,
            curve: None,
            verify_curve: verify.curve.map(|t| (t, verify.reference)),
        }
    }

    /// Opens a tag's curve and starts reading it.
    fn open_curve(&mut self, journal: &Journal, tag: Tag, reference: Reference) {
        let mut curve = Curve { tag, loading: None, data: None, reference };
        match journal.dir().map(Path::to_path_buf) {
            None => curve.data = Some(Ok(TagSeries::default())),
            Some(dir) => {
                let (tx, rx) = mpsc::channel();
                let spawned = thread::Builder::new().name("journal-tag".into()).spawn(move || {
                    let _ = tx.send(journal::tag_series(&dir, tag));
                });
                match spawned {
                    Ok(_) => curve.loading = Some(rx),
                    Err(e) => curve.data = Some(Err(e.to_string())),
                }
            }
        }
        self.curve = Some(curve);
    }

    /// The curve window, while open; closing it drops what was read.
    fn show_curve(&mut self, ctx: &egui::Context) {
        let Some(curve) = &mut self.curve else { return };
        if let Some(done) = curve.loading.as_ref().and_then(|rx| rx.try_recv().ok()) {
            curve.loading = None;
            curve.data = Some(done.map_err(|e| e.to_string()));
        }
        if curve.loading.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let mut open = true;
        let mut window = egui::Window::new(t!("journal.curve.title", tag = curve.tag.to_string()))
            .id(egui::Id::unique("journal_curve"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_pos(CURVE_POS);
        if self.pinned {
            window = window.fixed_pos(CURVE_POS);
        }
        window.show(ctx, |ui| {
            ui.set_width(CURVE.x);
            ui.spacing_mut().item_spacing.y = 6.0;
            match &curve.data {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(t!("journal.curve.loading")).color(MUTED));
                    });
                }
                Some(Err(error)) => {
                    ui.label(RichText::new(t!("journal.read_failed", error = error)).color(RED));
                }
                Some(Ok(series)) => curve_contents(ui, curve.tag, series, &mut curve.reference),
            }
        });
        if !open {
            self.curve = None;
        }
    }

    pub fn open(&mut self) {
        self.open = true;
    }

    fn reload(&mut self, journal: &Journal) {
        self.generation = journal.generation();
        self.loaded = None;
        self.then = None;
        self.selected = None;
        self.boot = None;
        let Some(dir) = journal.dir().map(Path::to_path_buf) else { return };
        let (tx, rx) = mpsc::channel();
        let spawned = thread::Builder::new().name("journal-read".into()).spawn(move || {
            let _ = tx.send(journal::load_index(&dir));
        });
        match spawned {
            Ok(_) => self.loading = Some(rx),
            Err(e) => self.loaded = Some(Err(e.to_string())),
        }
    }

    /// Selects a record and reads it.
    fn select(&mut self, i: usize) {
        let Some(Ok(loaded)) = &self.loaded else { return };
        let Some(entry) = loaded.index.entries.get(i) else { return };
        self.boot = loaded.boots.iter().position(|b| b.range.contains(&i));
        self.selected = Some(i);
        self.then = Some(journal::read_record(entry).map_err(|e| e.to_string()));
    }

    /// Draws the window when open. `now` is the latest sample's record.
    pub fn show(&mut self, ctx: &egui::Context, journal: &Journal, now: Option<&Record>) {
        if !self.open {
            return;
        }
        if self.loading.is_none() && (self.loaded.is_none() || self.generation != journal.generation()) {
            self.reload(journal);
        }
        if let Some(done) = self.loading.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.loading = None;
            self.loaded = Some(done.map_err(|e| e.to_string()).map(|index| {
                let boots = journal::group_boots(&index.entries);
                Loaded { index, boots }
            }));
        }
        if self.loading.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if let Some((tag, reference)) = self.verify_curve.take() {
            self.open_curve(journal, tag, reference);
        }
        // The default selection needs the current boot, from the first sample.
        if self.selected.is_none()
            && let (Some(Ok(loaded)), Some(now)) = (&self.loaded, now)
            && let Some(i) = journal::default_selection(&loaded.boots, now.boot)
        {
            self.select(i);
        }

        let mut open = true;
        let mut window = egui::Window::new(t!("journal.title"))
            // The title changes with the language; the id must not.
            .id(egui::Id::unique("journal"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_pos(WINDOW_POS);
        if self.pinned {
            window = window.fixed_pos(WINDOW_POS);
        }
        let max_height = (ctx.content_rect().height() - 330.0).clamp(200.0, 520.0);
        let mut clicked = None;
        window.show(ctx, |ui| {
            ui.set_width(WIDTH);
            ui.spacing_mut().item_spacing.y = 8.0;
            self.top(ui, journal);
            ui.separator();
            clicked = self.body(ui, now, max_height);
        });
        if let Some(tag) = clicked {
            let reference = self.curve.as_ref().map_or(Reference::None, |c| c.reference);
            self.open_curve(journal, tag, reference);
        }
        self.show_curve(ctx);
        if !open {
            self.open = false;
            self.confirm_delete = false;
            self.curve = None;
            // Read again next time; records may have been added meanwhile.
            self.loaded = None;
            self.then = None;
            self.selected = None;
            self.boot = None;
        }
        self.confirm(ctx, journal);
    }

    /// Journal state, folder, reload and delete.
    fn top(&mut self, ui: &mut Ui, journal: &Journal) {
        let small = |text: String| RichText::new(text).size(12.0).color(MUTED);
        let status = journal.status();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let state = if !journal.enabled() {
                t!("journal.state_off")
            } else if let Some(last) = &status.last {
                t!("journal.state_on", count = status.written, last = last)
            } else {
                t!("journal.state_on_none")
            };
            let color = if journal.enabled() { GREEN } else { MUTED };
            ui.add(egui::Label::new(RichText::new(state).size(12.0).color(color)).selectable(false));
            ui.add(egui::Label::new(RichText::new("ⓘ").size(12.0).color(MUTED)).selectable(false))
                .on_hover_cursor(egui::CursorIcon::Help)
                .on_hover_text(t!("journal.help"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_enabled(journal.available(), egui::Button::new(t!("journal.delete"))).clicked() {
                    self.confirm_delete = true;
                }
                if ui.add_enabled(self.loading.is_none(), egui::Button::new(t!("journal.reload"))).clicked() {
                    self.reload(journal);
                }
            });
        });
        let dir = journal.dir().map_or_else(String::new, |d| d.display().to_string());
        ui.add(egui::Label::new(small(t!("journal.folder", dir = dir).into_owned())).truncate());
        if let Some(error) = &status.error {
            ui.label(RichText::new(t!("journal.failed", error = error)).size(12.0).color(RED));
        }
        match &status.deleted {
            Some(Ok(count)) => {
                ui.label(small(t!("journal.deleted", count = count).into_owned()));
            }
            Some(Err(error)) => {
                ui.label(RichText::new(t!("journal.delete_failed", error = error)).size(12.0).color(RED));
            }
            None => {}
        }
    }

    /// The list and the comparison; returns a pool tag that was clicked.
    fn body(&mut self, ui: &mut Ui, now: Option<&Record>, max_height: f32) -> Option<Tag> {
        let loaded = match &self.loaded {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(t!("journal.loading")).color(MUTED));
                });
                return None;
            }
            Some(Err(error)) => {
                ui.label(RichText::new(t!("journal.read_failed", error = error)).color(RED));
                return None;
            }
            Some(Ok(loaded)) => loaded,
        };
        if loaded.index.entries.is_empty() {
            ui.label(RichText::new(t!("journal.empty")).color(MUTED));
            if loaded.index.skipped > 0 {
                ui.label(RichText::new(t!("journal.skipped", count = loaded.index.skipped)).size(12.0).color(AMBER));
            }
            return None;
        }
        let mut pick = None;
        let mut clicked = None;
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(LIST_WIDTH);
                pick = list(ui, loaded, now.map(|n| n.boot), self.boot, self.selected, max_height);
            });
            ui.separator();
            ui.vertical(|ui| match (&self.then, now) {
                (_, None) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(t!("journal.waiting")).color(MUTED));
                    });
                }
                (None, _) => {}
                (Some(Err(error)), _) => {
                    ui.label(RichText::new(t!("journal.record_failed", error = error)).color(RED));
                }
                (Some(Ok(then)), Some(now)) => {
                    clicked = compare(ui, then, now, &mut self.section, &mut self.metric, max_height);
                }
            });
        });
        match pick {
            Some(Pick::Boot(b)) => {
                self.boot = Some(b);
            }
            Some(Pick::Record(i)) => self.select(i),
            None => {}
        }
        clicked
    }

    /// The "delete all records" confirmation.
    fn confirm(&mut self, ctx: &egui::Context, journal: &Journal) {
        if !self.confirm_delete {
            return;
        }
        let frame = Frame::new()
            .fill(CARD)
            .stroke(Stroke::new(1.0, CARD_BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(20));
        let modal =
            egui::Modal::new(egui::Id::unique("journal_delete")).frame(frame).backdrop_color(Color32::from_black_alpha(160));
        let mut delete = false;
        let mut cancel = false;
        let response = modal.show(ctx, |ui| {
            ui.set_width(460.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(RichText::new(t!("journal.delete_title")).size(16.0).strong());
            let dir = journal.dir().map_or_else(String::new, |d| d.display().to_string());
            ui.add(egui::Label::new(t!("journal.delete_body", dir = dir)).wrap());
            if journal.enabled() {
                ui.add(egui::Label::new(RichText::new(t!("journal.delete_still_on")).color(AMBER)).wrap());
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                delete = ui.button(RichText::new(t!("journal.delete_yes")).color(RED)).clicked();
                cancel = ui.button(t!("journal.cancel")).clicked();
            });
        });
        if delete {
            journal.delete_all();
        }
        if delete || cancel || response.should_close() {
            self.confirm_delete = false;
        }
    }
}

enum Pick {
    Boot(usize),
    Record(usize),
}

/// Boots (newest first), then the records of the listed boot (newest first).
fn list(
    ui: &mut Ui,
    loaded: &Loaded,
    now_boot: Option<i64>,
    boot: Option<usize>,
    selected: Option<usize>,
    max_height: f32,
) -> Option<Pick> {
    let mut pick = None;
    let entries = &loaded.index.entries;
    let small = |text: String| RichText::new(text).size(12.0).color(MUTED);
    ui.label(small(t!("journal.count", records = entries.len(), boots = loaded.boots.len()).into_owned()));
    if loaded.index.skipped > 0 {
        ui.label(RichText::new(t!("journal.skipped", count = loaded.index.skipped)).size(12.0).color(AMBER));
    }
    ui.label(RichText::new(t!("journal.boots")).size(13.0).strong());
    let boots_height = (loaded.boots.len() as f32 * ROW_HEIGHT).min(5.0 * ROW_HEIGHT);
    egui::ScrollArea::vertical().id_salt("journal_boots").max_height(boots_height).auto_shrink([false, true]).show(
        ui,
        |ui| {
            for (i, b) in loaded.boots.iter().enumerate().rev() {
                let mut text = t!("journal.boot_row", time = minutes(&b.boot_local), count = b.range.len()).into_owned();
                if now_boot.is_some_and(|n| journal::is_current(b, n)) {
                    text = format!("{text} · {}", t!("journal.current"));
                }
                let first = &entries[b.range.start].local;
                let last = &entries[b.range.end - 1].local;
                let hover = format!("{} – {}", minutes(first), minutes(last));
                if ui.selectable_label(boot == Some(i), text).on_hover_text(hover).clicked() {
                    pick = Some(Pick::Boot(i));
                }
            }
        },
    );
    let Some(b) = boot.and_then(|b| loaded.boots.get(b)) else { return pick };
    ui.label(RichText::new(t!("journal.records")).size(13.0).strong());
    let range = b.range.clone();
    let count = range.len();
    egui::ScrollArea::vertical()
        .id_salt(("journal_records", b.boot))
        .max_height((max_height - 6.0 * ROW_HEIGHT).max(4.0 * ROW_HEIGHT))
        .auto_shrink([false, true])
        .show_rows(ui, ROW_HEIGHT, count, |ui, rows| {
            for row in rows {
                // Newest first.
                let i = range.end - 1 - row;
                let e: &Entry = &entries[i];
                let mut text = seconds(&e.local);
                match e.kind {
                    Kind::Start => text = format!("{text} · {}", t!("journal.kind.start")),
                    Kind::Exit => text = format!("{text} · {}", t!("journal.kind.exit")),
                    Kind::Interval => {}
                }
                let hover = t!("journal.uptime", uptime = fmt_duration(e.uptime));
                if ui.selectable_label(selected == Some(i), text).on_hover_text(hover).clicked() {
                    pick = Some(Pick::Record(i));
                }
            }
        });
    pick
}

/// `YYYY-MM-DD HH:MM` of a stored local time.
fn minutes(local: &str) -> &str {
    local.get(..16).unwrap_or(local)
}

/// `MM-DD HH:MM:SS` of a stored local time.
fn seconds(local: &str) -> String {
    local.get(5..19).unwrap_or(local).to_owned()
}

/// Then, now, the summary, and the table of one section. Returns a pool tag
/// that was clicked.
fn compare(
    ui: &mut Ui,
    then: &Record,
    now: &Record,
    section: &mut Section,
    metric: &mut Metric,
    max_height: f32,
) -> Option<Tag> {
    let small = |text: String| RichText::new(text).size(12.0).color(MUTED);
    ui.label(small(
        t!("journal.then", time = minutes(&then.local), uptime = fmt_duration(then.uptime)).into_owned(),
    ));
    ui.label(small(t!("journal.now", time = minutes(&now.local), uptime = fmt_duration(now.uptime)).into_owned()));

    let s = journal::summarize(then, now);
    let size = fmt_size;
    let parts = [
        ("kernel", fmt_signed(s.kernel)),
        ("programs", fmt_signed(s.programs)),
        ("other", fmt_signed(s.other)),
    ];
    let text = if s.in_use.abs() < SAME {
        t!(
            "journal.summary_same",
            then = size(then.in_use()),
            now = size(now.in_use()),
            kernel = parts[0].1,
            programs = parts[1].1,
            other = parts[2].1
        )
    } else {
        let part = match s.mainly {
            Source::Kernel => t!("journal.part.kernel"),
            Source::Programs => t!("journal.part.programs"),
            Source::Other => t!("journal.part.other"),
        };
        t!(
            "journal.summary",
            then = size(then.in_use()),
            now = size(now.in_use()),
            change = fmt_signed(s.in_use),
            part = part,
            kernel = parts[0].1,
            programs = parts[1].1,
            other = parts[2].1
        )
    };
    ui.add(egui::Label::new(RichText::new(text).size(13.5).strong().color(TEXT)).wrap())
        .on_hover_text(t!("journal.summary_help"));

    ui.horizontal(|ui| {
        ui.selectable_value(section, Section::System, t!("journal.section.system"));
        ui.selectable_value(section, Section::Kernel, t!("journal.section.kernel"));
        ui.selectable_value(section, Section::Programs, t!("journal.section.programs"));
        ui.selectable_value(section, Section::Tags, t!("journal.section.tags"));
        if *section == Section::Programs {
            ui.separator();
            ui.selectable_value(metric, Metric::Private, t!("journal.metric.private"));
            ui.selectable_value(metric, Metric::PrivateWs, t!("journal.metric.private_ws"));
        }
    });

    let (head, lines, top): (&str, Vec<(String, Line)>, usize) = match section {
        Section::System | Section::Kernel => {
            let which: &[Figure] = if *section == Section::System { &Figure::SYSTEM } else { &Figure::KERNEL };
            let lines = journal::figures(then, now, which)
                .into_iter()
                .map(|(f, a, b)| (t!(figure_key(f)).into_owned(), Line { key: String::new(), then: a, now: b }))
                .collect();
            ("journal.col.item", lines, 0)
        }
        Section::Programs => {
            let mut lines: Vec<Line> = journal::program_lines(then, now)
                .into_iter()
                .map(|p| if *metric == Metric::Private { p.private } else { p.private_ws })
                .collect();
            journal::sort_by_change(&mut lines);
            ("journal.col.program", lines.into_iter().map(|l| (l.key.clone(), l)).collect(), journal::TOP_PROGRAMS)
        }
        Section::Tags => {
            let lines = journal::tag_lines(then, now).into_iter().map(|l| (l.key.clone(), l)).collect();
            ("journal.col.tag", lines, journal::TOP_TAGS)
        }
    };
    if *section == Section::Tags {
        ui.label(RichText::new(t!("journal.curve.hint")).size(12.0).color(MUTED));
    }
    table(ui, head, &lines, top, max_height).and_then(|key| Tag::try_from(key).ok())
}

fn figure_key(f: Figure) -> &'static str {
    match f {
        Figure::InUse => "journal.fig.in_use",
        Figure::Available => "journal.fig.available",
        Figure::Standby => "journal.fig.standby",
        Figure::Modified => "journal.fig.modified",
        Figure::Free => "journal.fig.free",
        Figure::Compression => "journal.fig.compression",
        Figure::Commit => "journal.fig.commit",
        Figure::CommitLimit => "journal.fig.commit_limit",
        Figure::Total => "journal.fig.total",
        Figure::PagedPool => "journal.fig.paged",
        Figure::PagedResident => "journal.fig.paged_resident",
        Figure::NonpagedPool => "journal.fig.nonpaged",
        Figure::KernelInRam => "journal.fig.kernel_in_ram",
    }
}

/// Name, then, now, change. `top` is how many the records keep (0: system
/// figures), for the explanation of a missing value. Pool tag names can be
/// clicked; returns the one that was.
fn table(ui: &mut Ui, head: &str, lines: &[(String, Line)], top: usize, max_height: f32) -> Option<String> {
    let mut clicked = None;
    let right = |ui: &mut Ui, text: RichText| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.add(egui::Label::new(text).selectable(false))).inner
    };
    let missing = if top == 0 { t!("journal.missing_figure") } else { t!("journal.missing", count = top) };
    TableBuilder::new(ui)
        .id_salt("journal_table")
        .striped(true)
        .auto_shrink([false, true])
        // A window that is not resizable would otherwise cut the table at
        // egui's default window height.
        .min_scrolled_height(max_height)
        .max_scroll_height(max_height)
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::remainder())
        .column(Column::exact(110.0))
        .column(Column::exact(110.0))
        .column(Column::exact(120.0))
        .header(24.0, |mut h| {
            let label = |key: &str| RichText::new(t!(key)).size(12.0).color(MUTED);
            h.col(|ui| {
                ui.label(label(head));
            });
            for key in ["journal.col.then", "journal.col.now", "journal.col.change"] {
                h.col(|ui| {
                    right(ui, label(key));
                });
            }
        })
        .body(|body| {
            body.rows(ROW_HEIGHT, lines.len(), |mut row| {
                let (name, l) = &lines[row.index()];
                row.col(|ui| {
                    if head_is_tag(head) {
                        let link = ui.add(egui::Link::new(RichText::new(name).monospace()));
                        if link.on_hover_text(t!("journal.curve.open")).clicked() {
                            clicked = Some(name.clone());
                        }
                    } else {
                        ui.add(egui::Label::new(RichText::new(name).color(TEXT)).truncate());
                    }
                });
                for value in [l.then, l.now] {
                    row.col(|ui| match value {
                        Some(v) => {
                            right(ui, RichText::new(fmt_size(v)).color(MUTED));
                        }
                        None => {
                            right(ui, RichText::new("—").color(MUTED)).on_hover_text(missing.as_ref());
                        }
                    });
                }
                row.col(|ui| {
                    let change = l.change();
                    let color = if change.abs() >= NOTABLE { AMBER } else { TEXT };
                    let text = if l.then.is_none() && l.now.is_none() { "—".to_owned() } else { fmt_signed(change) };
                    right(ui, RichText::new(text).strong().color(color));
                });
            });
        });
    clicked
}

fn head_is_tag(head: &str) -> bool {
    head == "journal.col.tag"
}

/// The curve window's contents: what was found, the reference switch, the
/// chart and how to read it.
fn curve_contents(ui: &mut Ui, tag: Tag, series: &TagSeries, reference: &mut Reference) {
    let small = |text: String| RichText::new(text).size(12.0).color(MUTED);
    let (Some(first), Some(last)) = (series.points.first(), series.points.last()) else {
        ui.label(RichText::new(t!("journal.empty")).color(MUTED));
        return;
    };
    let local = |unix: i64| journal::local_text(unix, series.offset);
    ui.label(small(
        t!(
            "journal.curve.found",
            present = series.present(),
            records = series.points.len(),
            boots = series.boots.len(),
            from = minutes(&local(first.time)),
            to = minutes(&local(last.time)),
            top = journal::TOP_TAGS
        )
        .into_owned(),
    ));
    if series.skipped > 0 {
        ui.label(RichText::new(t!("journal.skipped", count = series.skipped)).size(12.0).color(AMBER));
    }
    ui.horizontal(|ui| {
        ui.label(small(t!("journal.curve.reference").into_owned()));
        for r in [Reference::None, Reference::Compression, Reference::Nonpaged, Reference::Paged] {
            ui.selectable_value(reference, r, t!(r.key()));
        }
    });
    if series.present() == 0 {
        ui.label(RichText::new(t!("journal.curve.never", tag = tag.to_string(), top = journal::TOP_TAGS)).color(AMBER));
    }
    curve_chart(ui, tag, series, *reference);
    ui.add(egui::Label::new(small(t!("journal.curve.gaps", top = journal::TOP_TAGS).into_owned())).wrap());
}

/// A time axis and two value axes: the tag on the left, the reference (its
/// own scale) on the right.
fn curve_chart(ui: &mut Ui, tag: Tag, series: &TagSeries, reference: Reference) {
    let (response, painter) = ui.allocate_painter(CURVE, Sense::hover());
    let rect = response.rect;
    painter.rect_filled(rect, 4.0, TRACK);
    let font = FontId::proportional(11.0);
    let plot = Rect::from_min_max(rect.min + vec2(58.0, 20.0), rect.max - vec2(64.0, 20.0));
    let points = &series.points;
    let (t0, t1) = (points[0].time, points[points.len() - 1].time.max(points[0].time + 1));
    let x = |t: i64| plot.left() + (t - t0) as f32 / (t1 - t0) as f32 * plot.width();
    let scale = |values: &mut dyn Iterator<Item = u64>| {
        let (lo, hi) = values.fold((u64::MAX, 0), |(lo, hi), v| (lo.min(v), hi.max(v)));
        if lo > hi {
            return None;
        }
        let pad = ((hi - lo) / 10).max(512 * 1024);
        Some((lo.saturating_sub(pad), hi + pad))
    };
    let y = |v: u64, (lo, hi): (u64, u64)| plot.bottom() - (v - lo) as f32 / (hi - lo) as f32 * plot.height();

    // Local midnights.
    let day = 86_400;
    let mut midnight = (t0 + series.offset).div_euclid(day) * day + day - series.offset;
    while midnight < t1 {
        let mx = x(midnight);
        painter.vline(mx, plot.y_range(), Stroke::new(1.0, CARD_BORDER));
        let date = journal::local_text(midnight, series.offset);
        painter.text(pos2(mx, plot.bottom() + 3.0), Align2::CENTER_TOP, date.get(5..10).unwrap_or(&date), font.clone(), MUTED);
        midnight += day;
    }
    // Boots after the first.
    for b in series.boots.iter().skip(1) {
        let bx = x(points[b.first].time);
        painter.extend(Shape::dashed_line(&[pos2(bx, plot.top()), pos2(bx, plot.bottom())], Stroke::new(1.2, RED), 4.0, 3.0));
        let label = t!("journal.curve.boot", time = seconds(&b.boot_local).get(..11).unwrap_or_default());
        painter.text(pos2(bx + 3.0, rect.top() + 3.0), Align2::LEFT_TOP, label, font.clone(), RED);
    }
    // The reference, on its own scale at the right.
    let ref_scale = scale(&mut points.iter().filter_map(|p| reference.of(p)));
    if let Some(range) = ref_scale {
        draw_series(&painter, points, |p| reference.of(p), |p| x(p.time), |v| y(v, range), Stroke::new(1.2, VIOLET));
        painter.text(rect.right_top() + vec2(-6.0, 20.0), Align2::RIGHT_TOP, fmt_size(range.1), font.clone(), VIOLET);
        painter.text(rect.right_bottom() + vec2(-6.0, -20.0), Align2::RIGHT_BOTTOM, fmt_size(range.0), font.clone(), VIOLET);
    }
    // The tag, and a dot at the bottom for each record without it.
    let tag_scale = scale(&mut points.iter().filter_map(|p| p.value));
    for p in points.iter().filter(|p| p.value.is_none()) {
        painter.circle_filled(pos2(x(p.time), plot.bottom() - 2.0), 1.2, MUTED);
    }
    if let Some(range) = tag_scale {
        draw_series(&painter, points, |p| p.value, |p| x(p.time), |v| y(v, range), Stroke::new(1.8, CYAN));
        painter.text(rect.left_top() + vec2(6.0, 20.0), Align2::LEFT_TOP, fmt_size(range.1), font.clone(), CYAN);
        painter.text(rect.left_bottom() + vec2(6.0, -20.0), Align2::LEFT_BOTTOM, fmt_size(range.0), font.clone(), CYAN);
    }
    painter.text(rect.left_top() + vec2(6.0, 3.0), Align2::LEFT_TOP, tag.to_string(), font.clone(), CYAN);
    if reference != Reference::None {
        painter.text(rect.right_top() + vec2(-6.0, 3.0), Align2::RIGHT_TOP, t!(reference.key()), font, VIOLET);
    }

    // The record under the pointer.
    let Some(pointer) = response.hover_pos() else { return };
    let at = t0 + ((pointer.x - plot.left()) / plot.width() * (t1 - t0) as f32) as i64;
    let i = points.partition_point(|p| p.time < at);
    let nearest = [i.saturating_sub(1), i.min(points.len() - 1)]
        .into_iter()
        .min_by_key(|&j| (points[j].time - at).abs())
        .unwrap_or(0);
    let p = &points[nearest];
    painter.vline(x(p.time), plot.y_range(), Stroke::new(1.0, MUTED));
    let value = p.value.map_or_else(|| t!("journal.curve.absent", top = journal::TOP_TAGS).into_owned(), fmt_size);
    let mut text = format!("{} · {tag} {value}", seconds(&journal::local_text(p.time, series.offset)));
    if let Some(r) = reference.of(p) {
        text = format!("{text} · {} {}", t!(reference.key()), fmt_size(r));
    }
    response.on_hover_ui_at_pointer(|ui| {
        ui.label(text);
    });
}

/// One line of the chart, broken where a value is missing, between boots,
/// and where records are more than `JOIN` apart.
fn draw_series(
    painter: &egui::Painter,
    points: &[SeriesPoint],
    value: impl Fn(&SeriesPoint) -> Option<u64>,
    x: impl Fn(&SeriesPoint) -> f32,
    y: impl Fn(u64) -> f32,
    stroke: Stroke,
) {
    let mut run: Vec<Pos2> = Vec::new();
    let flush = |run: &mut Vec<Pos2>| {
        match run.len() {
            0 => {}
            1 => {
                painter.circle_filled(run[0], 1.5, stroke.color);
            }
            _ => {
                painter.line(std::mem::take(run), stroke);
            }
        }
        run.clear();
    };
    for (i, p) in points.iter().enumerate() {
        let joined = i > 0 && points[i - 1].boot == p.boot && p.time - points[i - 1].time <= JOIN;
        if !joined {
            flush(&mut run);
        }
        match value(p) {
            Some(v) => run.push(pos2(x(p), y(v))),
            None => flush(&mut run),
        }
    }
    flush(&mut run);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_stored_times() {
        assert_eq!(minutes("2026-12-13 09:30:15"), "2026-12-13 09:30");
        assert_eq!(seconds("2026-12-13 09:30:15"), "12-13 09:30:15");
        assert_eq!(minutes("bad"), "bad");
        assert_eq!(seconds("bad"), "bad");
    }
}
