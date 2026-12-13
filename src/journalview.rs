//! The journal window: records grouped by boot, and one of them compared
//! with now (milestone M11).
//!
//! An egui window like the kernel pool window: it opens no OS window. The
//! list of records is read on a background thread when the window opens;
//! the selected record is read again from its file. Nothing here writes:
//! deleting goes through `Journal::delete_all`, after confirmation.

use std::io;
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Layout, Margin, Pos2, RichText, Stroke, Ui, pos2};
use egui_extras::{Column, TableBuilder};
use rust_i18n::t;

use crate::journal::{self, Boot, Entry, Figure, Index, Journal, Kind, Line, Record, Source};
use crate::poolview::{fmt_duration, fmt_signed, fmt_size};
use crate::theme::{AMBER, CARD, CARD_BORDER, GREEN, MUTED, RED, TEXT};

/// Verification only: a comma-separated list. `open` opens the window at
/// start, pinned at `WINDOW_POS`; `on` turns the journal on for this run
/// without saving the setting; `kernel`, `programs`, `ws` (programs by
/// private working set) or `tags` shows that section; `delete` opens the
/// delete confirmation. Unset, nothing changes.
const VERIFY_ENV: &str = "MEMWARDEN_JOURNAL_VERIFY";
const WINDOW_POS: Pos2 = pos2(40.0, 40.0);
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
}

impl Verify {
    pub fn from_env() -> Verify {
        let text = std::env::var(VERIFY_ENV).unwrap_or_default().to_ascii_lowercase();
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
        }
    }
}

struct Loaded {
    index: Index,
    boots: Vec<Boot>,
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
        window.show(ctx, |ui| {
            ui.set_width(WIDTH);
            ui.spacing_mut().item_spacing.y = 8.0;
            self.top(ui, journal);
            ui.separator();
            self.body(ui, now, max_height);
        });
        if !open {
            self.open = false;
            self.confirm_delete = false;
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

    fn body(&mut self, ui: &mut Ui, now: Option<&Record>, max_height: f32) {
        let loaded = match &self.loaded {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(t!("journal.loading")).color(MUTED));
                });
                return;
            }
            Some(Err(error)) => {
                ui.label(RichText::new(t!("journal.read_failed", error = error)).color(RED));
                return;
            }
            Some(Ok(loaded)) => loaded,
        };
        if loaded.index.entries.is_empty() {
            ui.label(RichText::new(t!("journal.empty")).color(MUTED));
            if loaded.index.skipped > 0 {
                ui.label(RichText::new(t!("journal.skipped", count = loaded.index.skipped)).size(12.0).color(AMBER));
            }
            return;
        }
        let mut pick = None;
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
                (Some(Ok(then)), Some(now)) => compare(ui, then, now, &mut self.section, &mut self.metric, max_height),
            });
        });
        match pick {
            Some(Pick::Boot(b)) => {
                self.boot = Some(b);
            }
            Some(Pick::Record(i)) => self.select(i),
            None => {}
        }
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

/// Then, now, the summary, and the table of one section.
fn compare(ui: &mut Ui, then: &Record, now: &Record, section: &mut Section, metric: &mut Metric, max_height: f32) {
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
    table(ui, head, &lines, top, max_height);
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
/// figures), for the explanation of a missing value.
fn table(ui: &mut Ui, head: &str, lines: &[(String, Line)], top: usize, max_height: f32) {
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
                    let text = RichText::new(name).color(TEXT);
                    let text = if head_is_tag(head) { text.monospace() } else { text };
                    ui.add(egui::Label::new(text).truncate());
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
}

fn head_is_tag(head: &str) -> bool {
    head == "journal.col.tag"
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
