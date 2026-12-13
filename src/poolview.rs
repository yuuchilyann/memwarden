//! The kernel pool by driver window, opened from the kernel pool card.
//!
//! An egui window like the physical page map: it opens no OS window. It
//! shows the pool tags the sampler read (largest and fastest growing), and,
//! when the user asks, runs a `driverscan` to name the drivers that probably
//! own them. The scan result lives only here and is dropped when the window
//! closes.

use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Align, Color32, Layout, Pos2, RichText, Ui, pos2};
use egui_extras::{Column, TableBuilder};
use rust_i18n::t;

use crate::driverscan::{self, DriverScan, Found, Running, ScanError};
use crate::pooltag::{PoolTags, TagRow};
use crate::theme::{AMBER, MUTED, RED, TEXT};

/// Verification only: a comma-separated list. `open` opens the window at
/// start, `scan` also starts the driver scan, `growth` sorts by growth. Any
/// of them pins the window at `WINDOW_POS`. Unset, nothing changes.
const VERIFY_ENV: &str = "MEMWARDEN_POOLTAG_VERIFY";
const WINDOW_POS: Pos2 = pos2(40.0, 40.0);
const WIDTH: f32 = 940.0;
const ROW_HEIGHT: f32 = 22.0;
/// A change at least this large is highlighted.
const NOTABLE: i64 = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Total,
    Growth,
}

pub struct PoolView {
    open: bool,
    verify: bool,
    autoscan: bool,
    sort: Sort,
    running: Option<Running>,
    result: Option<Result<DriverScan, ScanError>>,
}

impl PoolView {
    pub fn new() -> Self {
        let verify = std::env::var(VERIFY_ENV).unwrap_or_default().to_ascii_lowercase();
        let flags: Vec<&str> = verify.split(',').map(str::trim).filter(|f| !f.is_empty()).collect();
        let has = |f: &str| flags.contains(&f);
        PoolView {
            open: !flags.is_empty(),
            verify: !flags.is_empty(),
            autoscan: has("scan"),
            sort: if has("growth") { Sort::Growth } else { Sort::Total },
            running: None,
            result: None,
        }
    }

    pub fn open(&mut self) {
        self.open = true;
    }

    fn start_scan(&mut self, ctx: &egui::Context, pool: &PoolTags) {
        if self.running.is_some() {
            return;
        }
        let tags = pool.rows.iter().map(|r| r.tag).collect();
        match driverscan::start(ctx.clone(), tags) {
            Ok(r) => self.running = Some(r),
            Err(e) => self.result = Some(Err(e)),
        }
    }

    /// Draws the window when open. `pool` is the latest reading (`None`
    /// before the first sample), `uptime` the time since Windows started.
    pub fn show(&mut self, ctx: &egui::Context, pool: Option<&Result<Arc<PoolTags>, i32>>, uptime: Duration) {
        // A scan that finishes after the window was closed is dropped.
        if let Some(done) = self.running.as_ref().and_then(Running::poll) {
            self.running = None;
            if self.open {
                self.result = Some(done);
            }
        }
        if !self.open {
            return;
        }
        if self.running.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if self.autoscan
            && let Some(Ok(p)) = pool
        {
            self.autoscan = false;
            self.start_scan(ctx, p);
        }
        let mut open = true;
        let mut window = egui::Window::new(t!("pooltag.title"))
            // The title changes with the language; the id must not.
            .id(egui::Id::unique("pooltag"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_pos(WINDOW_POS);
        if self.verify {
            window = window.fixed_pos(WINDOW_POS);
        }
        // Leaves part of the dashboard visible below the window.
        let max_height = (ctx.content_rect().height() - 300.0).clamp(200.0, 620.0);
        window.show(ctx, |ui| {
            ui.set_width(WIDTH);
            match pool {
                None => {
                    ui.spinner();
                }
                Some(Err(status)) => {
                    ui.label(RichText::new(t!("pooltag.unavailable", status = format!("0x{:08X}", *status as u32))).color(RED));
                }
                Some(Ok(p)) => self.contents(ui, p, uptime, max_height),
            }
        });
        if !open {
            self.open = false;
            self.result = None;
        }
    }

    fn contents(&mut self, ui: &mut Ui, pool: &PoolTags, uptime: Duration, max_height: f32) {
        let small = |text: String| RichText::new(text).size(12.0).color(MUTED);
        ui.spacing_mut().item_spacing.y = 8.0;

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add(
                egui::Label::new(small(
                    t!(
                        "pooltag.summary",
                        uptime = fmt_duration(uptime.as_secs()),
                        nonpaged = fmt_size(pool.nonpaged),
                        paged = fmt_size(pool.paged),
                        tags = pool.tags,
                        watched = fmt_duration(pool.watched_secs)
                    )
                    .into_owned(),
                ))
                .selectable(false),
            );
            ui.add(egui::Label::new(RichText::new("ⓘ").size(12.0).color(MUTED)).selectable(false))
                .on_hover_cursor(egui::CursorIcon::Help)
                .on_hover_text(t!("pooltag.help"));
        });

        ui.horizontal(|ui| {
            ui.label(small(t!("pooltag.sort").into_owned()));
            ui.selectable_value(&mut self.sort, Sort::Total, t!("pooltag.sort_total"));
            ui.selectable_value(&mut self.sort, Sort::Growth, t!("pooltag.sort_growth"))
                .on_hover_text(t!("pooltag.sort_growth_help"));
            ui.separator();
            let scanned = matches!(self.result, Some(Ok(_)));
            let label = if scanned { t!("pooltag.rescan") } else { t!("pooltag.scan") };
            let dir = driverscan::drivers_dir().map_or_else(String::new, |d| d.display().to_string());
            if ui
                .add_enabled(self.running.is_none(), egui::Button::new(label))
                .on_hover_text(t!("pooltag.scan_help", dir = dir))
                .clicked()
            {
                self.start_scan(ui.ctx(), pool);
            }
            if let Some(r) = &self.running {
                let (done, total) = r.progress.counts();
                let frac = if total == 0 { 0.0 } else { done as f32 / total as f32 };
                ui.add(egui::ProgressBar::new(frac).desired_width(160.0).show_percentage());
                ui.label(small(t!("pooltag.scanning", done = done, total = total).into_owned()));
            } else {
                match &self.result {
                    Some(Ok(s)) => {
                        let text = t!("pooltag.scanned", files = s.files, secs = format!("{:.1}", s.elapsed.as_secs_f32()));
                        let text = if s.unreadable > 0 {
                            format!("{text} · {}", t!("pooltag.unreadable", count = s.unreadable))
                        } else {
                            text.into_owned()
                        };
                        ui.label(small(text));
                    }
                    Some(Err(e)) => {
                        let text = match e {
                            ScanError::Busy => t!("pooltag.scan_busy"),
                            ScanError::Folder(err) => t!("pooltag.scan_folder", error = err),
                            ScanError::Failed => t!("pooltag.scan_failed"),
                        };
                        ui.label(RichText::new(text).size(12.0).color(RED));
                    }
                    None => {}
                }
            }
        });

        let mut rows: Vec<&TagRow> = pool.rows.iter().collect();
        if self.sort == Sort::Growth {
            rows.sort_by(|a, b| b.change.cmp(&a.change).then(b.total().cmp(&a.total())));
        }
        let scan = self.result.as_ref().and_then(|r| r.as_ref().ok());
        self.table(ui, &rows, scan, max_height);
    }

    fn table(&self, ui: &mut Ui, rows: &[&TagRow], scan: Option<&DriverScan>, max_height: f32) {
        let right = |ui: &mut Ui, text: RichText| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(egui::Label::new(text).selectable(false))
            })
            .inner
        };
        TableBuilder::new(ui)
            .striped(true)
            .auto_shrink([false, true])
            // A window that is not resizable would otherwise cut the table
            // at egui's default window height.
            .min_scrolled_height((rows.len() as f32 * ROW_HEIGHT).min(max_height))
            .max_scroll_height(max_height)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(64.0))
            .column(Column::exact(82.0))
            .column(Column::exact(82.0))
            .column(Column::exact(82.0))
            .column(Column::exact(104.0))
            .column(Column::exact(96.0))
            .column(Column::remainder())
            .header(24.0, |mut h| {
                let head = |key: &str| RichText::new(t!(key)).size(12.0).color(MUTED);
                h.col(|ui| {
                    ui.label(head("pooltag.col.tag"));
                });
                for key in ["pooltag.col.nonpaged", "pooltag.col.paged", "pooltag.col.total"] {
                    h.col(|ui| {
                        right(ui, head(key));
                    });
                }
                h.col(|ui| {
                    right(ui, head("pooltag.col.change")).on_hover_text(t!("pooltag.col.change_help"));
                });
                h.col(|ui| {
                    right(ui, head("pooltag.col.rate")).on_hover_text(t!("pooltag.rate_pending"));
                });
                h.col(|ui| {
                    ui.add_space(12.0);
                    ui.label(head("pooltag.col.source")).on_hover_text(t!("pooltag.source_help"));
                });
            })
            .body(|body| {
                body.rows(ROW_HEIGHT, rows.len(), |mut row| {
                    let r = rows[row.index()];
                    row.col(|ui| {
                        ui.add(egui::Label::new(RichText::new(r.tag.to_string()).monospace().color(TEXT)));
                    });
                    for value in [r.nonpaged, r.paged] {
                        row.col(|ui| {
                            right(ui, RichText::new(fmt_size(value)).color(MUTED));
                        });
                    }
                    row.col(|ui| {
                        right(ui, RichText::new(fmt_size(r.total())).strong());
                    });
                    row.col(|ui| {
                        right(ui, RichText::new(fmt_signed(r.change)).color(change_color(r.change))).on_hover_text(t!(
                            "pooltag.change_since",
                            since = fmt_duration(r.watched_secs)
                        ));
                    });
                    row.col(|ui| match r.per_hour {
                        Some(rate) => {
                            right(ui, RichText::new(fmt_signed(rate)).color(change_color(rate)));
                        }
                        None => {
                            right(ui, RichText::new("—").color(MUTED)).on_hover_text(t!("pooltag.rate_pending"));
                        }
                    });
                    row.col(|ui| {
                        ui.add_space(12.0);
                        source_cell(ui, scan, scan.and_then(|s| s.get(&r.tag)));
                    });
                });
            });
    }
}

fn change_color(change: i64) -> Color32 {
    if change >= NOTABLE { AMBER } else { MUTED }
}

/// The possible sources of one tag, with details on hover.
fn source_cell(ui: &mut Ui, scan: Option<&DriverScan>, found: Option<&Found>) {
    let muted = |ui: &mut Ui, text: String, help: String| {
        ui.add(egui::Label::new(RichText::new(text).color(MUTED)).truncate()).on_hover_text(help);
    };
    let Some(found) = found else {
        let help = if scan.is_some() { t!("pooltag.source.after_scan") } else { t!("pooltag.source.not_scanned") };
        muted(ui, "—".to_owned(), help.into_owned());
        return;
    };
    if found.count == 0 {
        muted(ui, t!("pooltag.source.none").into_owned(), t!("pooltag.source.none_help").into_owned());
        return;
    }
    let mut text = match found.sources.as_slice() {
        [only] => match only.description.as_deref().or(only.company.as_deref()) {
            Some(what) => format!("{} · {what}", only.file),
            None => only.file.clone(),
        },
        many => many.iter().map(|s| s.file.as_str()).collect::<Vec<_>>().join(", "),
    };
    if found.count > found.sources.len() {
        text = format!("{text} · {}", t!("pooltag.source.more", count = found.count));
    }
    let mut help: Vec<String> = found
        .sources
        .iter()
        .map(|s| {
            let company = s.company.clone().unwrap_or_else(|| t!("pooltag.source.no_version").into_owned());
            match &s.description {
                Some(d) => format!("{} — {d} ({company})", s.file),
                None => format!("{} ({company})", s.file),
            }
        })
        .collect();
    if found.count > found.sources.len() {
        help.push(t!("pooltag.source.more", count = found.count).into_owned());
    }
    help.push(String::new());
    help.push(t!("pooltag.source_help").into_owned());
    let help = help.join("\n");
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        if found.windows {
            ui.add(egui::Label::new(RichText::new(t!("pooltag.source.windows")).size(11.0).color(MUTED)).selectable(false))
                .on_hover_text(t!("pooltag.source.windows_help"));
        }
        ui.add(egui::Label::new(RichText::new(text).color(if found.windows { MUTED } else { TEXT })).truncate())
            .on_hover_text(help);
    });
}

/// Sizes from KB up: pool tags range from a few KB to hundreds of MB.
pub fn fmt_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= 10.0 * MB {
        format!("{:.0} MB", b / MB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.0} KB", b / KB)
    }
}

/// "+X" for growth, "−X" for a decrease, "0" for none.
pub fn fmt_signed(bytes: i64) -> String {
    match bytes {
        0 => "0".to_owned(),
        b if b > 0 => format!("+{}", fmt_size(b.unsigned_abs())),
        b => format!("−{}", fmt_size(b.unsigned_abs())),
    }
}

/// Days and hours, hours and minutes, or minutes.
pub fn fmt_duration(secs: u64) -> String {
    let (days, hours, minutes) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60);
    if days > 0 {
        t!("pooltag.dur.days", d = days, h = hours).into_owned()
    } else if hours > 0 {
        t!("pooltag.dur.hours", h = hours, m = minutes).into_owned()
    } else {
        t!("pooltag.dur.minutes", m = minutes).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes_and_changes() {
        assert_eq!(fmt_size(0), "0 KB");
        assert_eq!(fmt_size(512 * 1024), "512 KB");
        assert_eq!(fmt_size(3 * 1024 * 1024 + 300 * 1024), "3.3 MB");
        assert_eq!(fmt_size(144 * 1024 * 1024), "144 MB");
        assert_eq!(fmt_size(3 * 1024 * 1024 * 1024 / 2), "1.50 GB");
        assert_eq!(fmt_signed(0), "0");
        assert_eq!(fmt_signed(2 * 1024 * 1024), "+2.0 MB");
        assert_eq!(fmt_signed(-20 * 1024 * 1024), "−20 MB");
    }

    #[test]
    fn formats_durations() {
        rust_i18n::set_locale("en");
        assert_eq!(fmt_duration(59), "0 min");
        assert_eq!(fmt_duration(4 * 3600 + 5 * 60), "4 h 5 min");
        assert_eq!(fmt_duration(2 * 86_400 + 3 * 3600 + 59), "2 d 3 h");
    }
}
