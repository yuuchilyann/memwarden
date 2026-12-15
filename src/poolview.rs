//! The kernel pool by driver window, opened from the kernel pool card.
//!
//! An egui window like the physical page map: it opens no OS window. It
//! shows the pool tags the sampler read (largest and fastest growing), and,
//! when the user asks, runs a `driverscan` to name the drivers that probably
//! own them. The scan result lives only here and is dropped when the window
//! closes.

use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use egui_extras::{Column, TableBuilder};
use rust_i18n::t;

use crate::driverscan::{self, DriverScan, Found, Running, ScanError};
use crate::pooltag::{self, PoolTags, TagRow, Trend, TrendInfo, VERIFY_ENV};
use crate::theme::{AMBER, CARD_BORDER, MUTED, RED, SLATE, TEXT, TRACK};

// Verification only (`VERIFY_ENV`): a comma-separated list. `open` opens the
// window at start, `scan` also starts the driver scan, `growth` sorts by
// growth, `trend` by trend, `hover=TAG` shows TAG's trend chart as if the
// mouse were on it, `history` (read by `pooltag::Tracker`) fills the trend
// history with made-up points. Any of them but `history` opens the window
// and pins it at `WINDOW_POS`. Unset, nothing changes.
const WINDOW_POS: Pos2 = pos2(40.0, 40.0);
const WIDTH: f32 = 1080.0;
/// The trend column: the small chart and the label.
const SPARK: egui::Vec2 = vec2(80.0, 16.0);
const TREND_WIDTH: f32 = 176.0;
/// The chart shown on hover.
const CHART: egui::Vec2 = vec2(320.0, 120.0);
const ROW_HEIGHT: f32 = 22.0;
/// A change at least this large is highlighted.
const NOTABLE: i64 = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Total,
    Growth,
    Trend,
}

pub struct PoolView {
    open: bool,
    verify: bool,
    /// Verification: the tag whose trend chart is shown without the mouse.
    hover: Option<String>,
    autoscan: bool,
    sort: Sort,
    running: Option<Running>,
    result: Option<Result<DriverScan, ScanError>>,
}

impl PoolView {
    pub fn new() -> Self {
        let raw = std::env::var(VERIFY_ENV).unwrap_or_default();
        // Tags are case-sensitive; the other flags are not.
        let hover = raw.split(',').find_map(|f| f.trim().strip_prefix("hover=")).map(str::to_owned);
        let verify = raw.to_ascii_lowercase();
        let flags: Vec<&str> = verify.split(',').map(str::trim).filter(|f| !f.is_empty()).collect();
        let has = |f: &str| flags.contains(&f);
        // `history` alone leaves the window closed (to measure its memory).
        let shown = flags.iter().any(|f| *f != "history");
        let sort = if has("growth") {
            Sort::Growth
        } else if has("trend") {
            Sort::Trend
        } else {
            Sort::Total
        };
        PoolView {
            open: shown,
            verify: shown,
            hover,
            autoscan: has("scan"),
            sort,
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
        trend_summary(ui, pool);

        ui.horizontal(|ui| {
            ui.label(small(t!("pooltag.sort").into_owned()));
            ui.selectable_value(&mut self.sort, Sort::Total, t!("pooltag.sort_total"));
            ui.selectable_value(&mut self.sort, Sort::Growth, t!("pooltag.sort_growth"))
                .on_hover_text(t!("pooltag.sort_growth_help"));
            ui.selectable_value(&mut self.sort, Sort::Trend, t!("pooltag.sort_trend"))
                .on_hover_text(t!("pooltag.sort_trend_help"));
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
        match self.sort {
            Sort::Total => {}
            Sort::Growth => rows.sort_by(|a, b| b.change.cmp(&a.change).then(b.total().cmp(&a.total()))),
            Sort::Trend => sort_by_trend(&mut rows),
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
            .column(Column::exact(TREND_WIDTH))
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
                    right(ui, head("pooltag.col.rate")).on_hover_text(t!("pooltag.col.rate_help"));
                });
                h.col(|ui| {
                    ui.add_space(12.0);
                    ui.label(head("pooltag.col.trend")).on_hover_text(t!("pooltag.col.trend_help"));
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
                        let response = trend_cell(ui, r);
                        if self.hover.as_deref() == Some(r.tag.to_string().as_str()) {
                            // Verification: the hover chart without the mouse.
                            egui::Area::new(egui::Id::unique("pooltag_trend_verify"))
                                .order(egui::Order::Tooltip)
                                .fixed_pos(response.rect.left_bottom() + vec2(0.0, 4.0))
                                .interactable(false)
                                .show(ui.ctx(), |ui| {
                                    egui::Frame::popup(ui.style()).show(ui, |ui| trend_tooltip(ui, r));
                                });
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

/// Rising first, the one that rose most first; then the rest by change
/// since start.
fn sort_by_trend(rows: &mut [&TagRow]) {
    let rise = |r: &TagRow| r.trend.filter(|t| t.trend == Trend::Rising).map(|t| t.rise);
    rows.sort_by(|a, b| {
        rise(b).cmp(&rise(a)).then(b.change.cmp(&a.change)).then(b.total().cmp(&a.total())).then(a.tag.cmp(&b.tag))
    });
}

/// "N tags keep growing", "none", or how long until there is enough data.
fn trend_summary(ui: &mut Ui, pool: &PoolTags) {
    let (text, color) = if pool.history_points < pooltag::TREND_MIN_POINTS {
        let left = (pooltag::TREND_MIN_POINTS - pool.history_points) as u64 * pooltag::HISTORY_STEP.as_secs();
        (t!("pooltag.trend.summary_wait", left = fmt_duration(left)), MUTED)
    } else if pool.rising > 0 {
        (t!("pooltag.trend.summary_rising", count = pool.rising), AMBER)
    } else {
        (t!("pooltag.trend.summary_none"), MUTED)
    };
    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(color)).selectable(false))
        .on_hover_text(t!("pooltag.trend.summary_help", tags = pool.history_tags));
}

fn trend_key(trend: Trend) -> &'static str {
    match trend {
        Trend::Rising => "pooltag.trend.rising",
        Trend::Falling => "pooltag.trend.falling",
        Trend::Flat => "pooltag.trend.flat",
        Trend::Fluctuating => "pooltag.trend.fluctuating",
        Trend::Insufficient => "pooltag.trend.insufficient",
    }
}

/// Only a tag that keeps growing gets the accent colour.
fn trend_color(trend: Trend) -> Color32 {
    match trend {
        Trend::Rising => AMBER,
        Trend::Fluctuating | Trend::Falling => SLATE,
        Trend::Flat | Trend::Insufficient => MUTED,
    }
}

/// The small chart and the label; the larger chart on hover.
fn trend_cell(ui: &mut Ui, r: &TagRow) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(TREND_WIDTH - 16.0, ROW_HEIGHT), Sense::hover());
    let painter = ui.painter_at(rect);
    let (Some(info), Some(points)) = (r.trend, r.history.as_deref()) else {
        painter.text(rect.left_center(), Align2::LEFT_CENTER, "—", FontId::proportional(13.0), MUTED);
        return response.on_hover_text(t!("pooltag.trend.none_help"));
    };
    let color = trend_color(info.trend);
    let spark = Rect::from_min_size(pos2(rect.left(), rect.center().y - SPARK.y / 2.0), SPARK);
    draw_line(&painter, spark, &downsample(points, SPARK.x as usize), Some(spark_range(points)), Stroke::new(1.2, color));
    painter.text(
        pos2(spark.right() + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        t!(trend_key(info.trend)),
        FontId::proportional(12.5),
        if info.trend == Trend::Rising { AMBER } else { MUTED },
    );
    response.on_hover_ui(|ui| trend_tooltip(ui, r))
}

/// The vertical range of a small chart (KB): at least the size a rise must
/// reach to count (2 MB or 5%), so a flat line does not look like a swing.
fn spark_range(points: &[u32]) -> (u32, u32) {
    let lo = points.iter().copied().min().unwrap_or(0);
    let hi = points.iter().copied().max().unwrap_or(0);
    let mean = (points.iter().map(|&v| u64::from(v)).sum::<u64>() / points.len().max(1) as u64) as u32;
    let span = (2 * 1024).max(mean / 20);
    if hi - lo >= span {
        return (lo, hi);
    }
    let lo = (lo / 2 + hi / 2).saturating_sub(span / 2);
    (lo, lo + span)
}

/// At most `width` points: the mean of each bucket, so a spike still shows.
fn downsample(points: &[u32], width: usize) -> Vec<u32> {
    if points.len() <= width || width == 0 {
        return points.to_vec();
    }
    (0..width)
        .map(|i| {
            // More points than columns: every bucket has at least one.
            let bucket = &points[i * points.len() / width..(i + 1) * points.len() / width];
            (bucket.iter().map(|&v| u64::from(v)).sum::<u64>() / bucket.len() as u64) as u32
        })
        .collect()
}

/// The points (KB) as a line across `rect`, scaled to `range` (KB; the
/// points' own range when `None`). A flat line sits in the middle.
fn draw_line(painter: &egui::Painter, rect: Rect, points: &[u32], range: Option<(u32, u32)>, stroke: Stroke) {
    let (lo, hi) = range.unwrap_or_else(|| {
        (points.iter().copied().min().unwrap_or(0), points.iter().copied().max().unwrap_or(0))
    });
    let y = |v: u32| {
        if hi == lo { rect.center().y } else { rect.bottom() - (v - lo) as f32 / (hi - lo) as f32 * rect.height() }
    };
    let n = points.len();
    let x = |i: usize| if n < 2 { rect.right() } else { rect.left() + i as f32 / (n - 1) as f32 * rect.width() };
    let line: Vec<Pos2> = points.iter().enumerate().map(|(i, &v)| pos2(x(i), y(v.clamp(lo, hi)))).collect();
    if line.len() == 1 {
        painter.circle_filled(line[0], 1.5, stroke.color);
    } else {
        painter.line(line, stroke);
    }
}

/// The hover chart of one tag: time range, chart, low, high and now, and
/// what the trend means.
fn trend_tooltip(ui: &mut Ui, r: &TagRow) {
    let (Some(info), Some(points)) = (r.trend, r.history.as_deref()) else { return };
    ui.set_max_width(CHART.x + 20.0);
    ui.spacing_mut().item_spacing.y = 4.0;
    let small = |text: String| RichText::new(text).size(12.0).color(MUTED);
    ui.label(RichText::new(format!("{} · {}", r.tag, t!(trend_key(info.trend)))).strong().color(trend_color(info.trend)));
    ui.label(small(
        t!("pooltag.trend.range", span = fmt_duration(info.span_secs), points = points.len()).into_owned(),
    ));
    let (rect, _) = ui.allocate_exact_size(CHART, Sense::hover());
    chart(ui.painter(), rect, points, info);
    let to_bytes = |kb: u32| u64::from(kb) * 1024;
    let lo = points.iter().copied().min().unwrap_or(0);
    let hi = points.iter().copied().max().unwrap_or(0);
    let now = points.last().copied().unwrap_or(0);
    ui.label(
        RichText::new(t!(
            "pooltag.trend.stats",
            min = fmt_size(to_bytes(lo)),
            max = fmt_size(to_bytes(hi)),
            now = fmt_size(to_bytes(now))
        ))
        .size(12.0)
        .color(TEXT),
    );
    let why = match info.trend {
        Trend::Rising => t!("pooltag.trend.why_rising", rise = fmt_signed(info.rise)),
        Trend::Falling => t!("pooltag.trend.why_falling"),
        Trend::Flat => t!("pooltag.trend.why_flat"),
        Trend::Fluctuating => t!("pooltag.trend.why_fluctuating"),
        Trend::Insufficient => {
            let left = pooltag::TREND_MIN_POINTS.saturating_sub(points.len()) as u64 * pooltag::HISTORY_STEP.as_secs();
            t!("pooltag.trend.why_insufficient", left = fmt_duration(left))
        }
    };
    ui.add(egui::Label::new(RichText::new(why).size(12.0).color(TEXT)).wrap());
    if r.tag.0.starts_with(b"sm") {
        ui.add(egui::Label::new(small(t!("pooltag.trend.sm_note").into_owned())).wrap());
    }
    if points.len() >= pooltag::TREND_MIN_POINTS {
        ui.add(egui::Label::new(small(t!("pooltag.trend.chart_note").into_owned())).wrap());
    }
}

/// The hover chart: the line, each quarter's low as a short dashed line,
/// the quarter boundaries, and the high, low and time labels.
fn chart(painter: &egui::Painter, rect: Rect, points: &[u32], info: TrendInfo) {
    painter.rect_filled(rect, 4.0, TRACK);
    let font = FontId::proportional(11.0);
    let label_h = 14.0;
    let plot = Rect::from_min_max(rect.min + vec2(6.0, label_h), rect.max - vec2(6.0, label_h));
    let lo = points.iter().copied().min().unwrap_or(0);
    let hi = points.iter().copied().max().unwrap_or(0);
    // Pad a flat line so it does not look like a big swing.
    let pad = ((hi - lo) / 10).max(64);
    let range = (lo.saturating_sub(pad), hi + pad);
    let y = |v: u32| plot.bottom() - (v - range.0) as f32 / (range.1 - range.0) as f32 * plot.height();
    let n = points.len();
    if n >= pooltag::TREND_MIN_POINTS {
        let x = |i: usize| plot.left() + i as f32 / (n - 1) as f32 * plot.width();
        for q in 0..4 {
            let (a, b) = (q * n / 4, (q + 1) * n / 4);
            if q > 0 {
                painter.vline(x(a), plot.y_range(), Stroke::new(1.0, CARD_BORDER));
            }
            let low = points[a..b].iter().copied().min().unwrap_or(0);
            let seg = [pos2(x(a) + 2.0, y(low)), pos2(x(b - 1) - 2.0, y(low))];
            painter.extend(egui::Shape::dashed_line(&seg, Stroke::new(1.0, MUTED), 3.0, 3.0));
        }
    }
    draw_line(painter, plot, points, Some(range), Stroke::new(1.6, trend_color(info.trend)));
    let kb = |v: u32| fmt_size(u64::from(v) * 1024);
    painter.text(rect.left_top() + vec2(6.0, 1.0), Align2::LEFT_TOP, kb(hi), font.clone(), MUTED);
    painter.text(rect.left_bottom() + vec2(6.0, -1.0), Align2::LEFT_BOTTOM, kb(lo), font.clone(), MUTED);
    painter.text(
        rect.right_bottom() + vec2(-6.0, -1.0),
        Align2::RIGHT_BOTTOM,
        format!("−{} … {}", fmt_duration(info.span_secs), t!("pooltag.trend.now")),
        font,
        MUTED,
    );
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
    fn small_charts_keep_a_minimum_span() {
        // 50 MB ± 100 KB: drawn within a 2.5 MB (5%) span, around the middle.
        let flat = [50 * 1024 - 100, 50 * 1024 + 100, 50 * 1024];
        assert_eq!(spark_range(&flat), (50 * 1024 - 1280, 50 * 1024 + 1280));
        // A real swing keeps its own range.
        assert_eq!(spark_range(&[10 * 1024, 30 * 1024]), (10 * 1024, 30 * 1024));
        // Small tags: at least 2 MB, never below 0.
        assert_eq!(spark_range(&[100, 200]), (0, 2048));
        assert_eq!(downsample(&[1, 3, 5, 7], 2), [2, 6]);
        assert_eq!(downsample(&[1, 3], 80), [1, 3]);
    }

    #[test]
    fn sorts_rising_first_then_by_change() {
        let row = |t: &[u8; 4], change: i64, rise: Option<i64>| TagRow {
            tag: crate::pooltag::Tag(*t),
            paged: 1 << 20,
            nonpaged: 0,
            change,
            watched_secs: 0,
            per_hour: None,
            trend: Some(TrendInfo {
                trend: if rise.is_some() { Trend::Rising } else { Trend::Fluctuating },
                rise: rise.unwrap_or(0),
                span_secs: 0,
            }),
            history: None,
        };
        let rows = [row(b"BIGC", 50 << 20, None), row(b"SLOW", 0, Some(3 << 20)), row(b"FAST", 1, Some(9 << 20)), row(b"LOW ", 5, None)];
        let mut sorted: Vec<&TagRow> = rows.iter().collect();
        sort_by_trend(&mut sorted);
        let tags: Vec<String> = sorted.iter().map(|r| r.tag.to_string()).collect();
        assert_eq!(tags, ["FAST", "SLOW", "BIGC", "LOW "]);
    }

    #[test]
    fn formats_durations() {
        rust_i18n::set_locale("en");
        assert_eq!(fmt_duration(59), "0 min");
        assert_eq!(fmt_duration(4 * 3600 + 5 * 60), "4 h 5 min");
        assert_eq!(fmt_duration(2 * 86_400 + 3 * 3600 + 59), "2 d 3 h");
    }
}
