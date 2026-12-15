//! Kernel pool usage per pool tag (read-only).
//!
//! Drivers label every kernel pool allocation with a four-byte tag, and the
//! kernel keeps running totals per tag. `NtQuerySystemInformation` with
//! `SystemPoolTagInformation` returns them without administrator rights.
//! The sampler thread reads them once a minute; `Tracker` remembers when
//! memwarden first saw each tag and how much it held then, so the window can
//! show what grew since memwarden started. Nothing is written to disk.
//!
//! The rows a snapshot carries (`PoolTags`) are plain numbers and tags, and
//! serialize as they are (the tag as a short string), for a journal to keep.
//!
//! `Tracker` also keeps a short history per tag (milestone M13), in memory
//! only: one point every `HISTORY_EVERY` reads (5 minutes), at most
//! `HISTORY_POINTS` (24 hours), for tags that have held `HISTORY_FROM` or
//! more. `classify` tells a tag that keeps growing from one that goes up and
//! down. The trend and the points ride on the rows but are never serialized.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH;

/// `SystemPoolTagInformation`.
const POOL_TAG_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(22);
/// How often the sampler reads the tags.
pub const INTERVAL: Duration = Duration::from_secs(60);
/// A tag's hourly rate is shown once it has been watched this long.
pub const RATE_AFTER: Duration = Duration::from_secs(30 * 60);
/// Rows a snapshot carries: the largest tags, plus the fastest growing ones.
pub const TOP_TOTAL: usize = 30;
pub const TOP_GROWTH: usize = 10;
/// Tags that keep growing are always carried, up to this many.
pub const TOP_RISING: usize = 10;
/// History: one point every this many reads (every 5 minutes)...
pub const HISTORY_EVERY: u64 = 5;
/// ...nominally this far apart...
pub const HISTORY_STEP: Duration = Duration::from_secs(INTERVAL.as_secs() * HISTORY_EVERY);
/// ...at most this many points (24 hours)...
pub const HISTORY_POINTS: usize = 288;
/// ...for tags whose total has reached this at a point.
pub const HISTORY_FROM: u64 = 1024 * 1024;
/// A trend needs this many points (2 hours).
pub const TREND_MIN_POINTS: usize = 24;

/// `SYSTEM_POOLTAG_INFORMATION` on x64: `Count: u32`, padded to 8, then the
/// entries. Each `SYSTEM_POOLTAG` is `Tag[4]`, `PagedAllocs u32`,
/// `PagedFrees u32`, padding, `PagedUsed usize` (+16), `NonPagedAllocs u32`
/// (+24), `NonPagedFrees u32` (+28), `NonPagedUsed usize` (+32): 40 bytes.
const HEADER: usize = 8;
const ENTRY: usize = 40;
const PAGED_USED: usize = 16;
const NONPAGED_USED: usize = 32;

/// A pool tag: four bytes, usually ASCII letters and spaces. Shown and
/// serialized as text; bytes outside printable ASCII, and the backslash, as
/// `\xNN`, so the text converts back to the same bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Tag(pub [u8; 4]);

impl fmt::Display for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for &b in &self.0 {
            if (0x20..0x7f).contains(&b) && b != b'\\' {
                write!(f, "{}", b as char)?;
            } else {
                write!(f, "\\x{b:02X}")?;
            }
        }
        Ok(())
    }
}

impl fmt::Debug for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Tag(\"{self}\")")
    }
}

impl From<Tag> for String {
    fn from(tag: Tag) -> String {
        tag.to_string()
    }
}

impl TryFrom<String> for Tag {
    type Error = String;

    fn try_from(text: String) -> Result<Tag, String> {
        let mut bytes = Vec::with_capacity(4);
        let mut rest = text.as_bytes();
        while let Some((&b, tail)) = rest.split_first() {
            if b == b'\\' {
                let hex = tail.strip_prefix(b"x").and_then(|t| t.get(..2)).ok_or_else(|| format!("bad tag {text:?}"))?;
                let hex = std::str::from_utf8(hex).map_err(|_| format!("bad tag {text:?}"))?;
                bytes.push(u8::from_str_radix(hex, 16).map_err(|_| format!("bad tag {text:?}"))?);
                rest = &tail[3..];
            } else {
                bytes.push(b);
                rest = tail;
            }
        }
        <[u8; 4]>::try_from(bytes).map(Tag).map_err(|_| format!("bad tag {text:?}"))
    }
}

/// One tag's current usage, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TagUsage {
    pub tag: Tag,
    pub paged: u64,
    pub nonpaged: u64,
}

impl TagUsage {
    pub fn total(&self) -> u64 {
        self.paged + self.nonpaged
    }
}

fn read_u64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"))
}

/// Parses a `SYSTEM_POOLTAG_INFORMATION` buffer (x64 layout). `None` when
/// the buffer is shorter than its count says.
pub fn parse(bytes: &[u8]) -> Option<Vec<TagUsage>> {
    let count = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    let end = count.checked_mul(ENTRY)?.checked_add(HEADER)?;
    let body = bytes.get(HEADER..end)?;
    Some(
        body.as_chunks::<ENTRY>()
            .0
            .iter()
            .map(|e| TagUsage {
                tag: Tag([e[0], e[1], e[2], e[3]]),
                paged: read_u64(e, PAGED_USED),
                nonpaged: read_u64(e, NONPAGED_USED),
            })
            .collect(),
    )
}

/// Reads the pool tag list. Keeps the last buffer size, so later reads
/// usually need one call. The error is the NTSTATUS of the refusal.
#[derive(Default)]
pub struct Reader {
    size: usize,
}

impl Reader {
    pub fn read(&mut self) -> Result<Vec<TagUsage>, i32> {
        let mut want = self.size.max(128 * 1024);
        for _ in 0..4 {
            // u64 elements keep the entries aligned.
            let mut buf = vec![0u64; want.div_ceil(8)];
            let mut needed = 0u32;
            let status = unsafe {
                NtQuerySystemInformation(POOL_TAG_INFORMATION, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut needed)
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                // New tags may appear before the next call; leave some room.
                want = (needed as usize).max(want) + 8 * 1024;
                continue;
            }
            if status.is_err() {
                return Err(status.0);
            }
            self.size = needed as usize + 8 * 1024;
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), buf.len() * 8) };
            return parse(bytes).ok_or(STATUS_INFO_LENGTH_MISMATCH.0);
        }
        Err(STATUS_INFO_LENGTH_MISMATCH.0)
    }
}

/// One tag as a snapshot carries it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TagRow {
    pub tag: Tag,
    pub paged: u64,
    pub nonpaged: u64,
    /// Bytes gained (negative: released) since memwarden first saw the tag.
    pub change: i64,
    /// How long memwarden has watched this tag.
    pub watched_secs: u64,
    /// `change` per hour, once watched for `RATE_AFTER`.
    pub per_hour: Option<i64>,
    /// The trend of the history; `None` for a tag without one (it never
    /// held `HISTORY_FROM`). Not serialized: journal records stay as they were.
    #[serde(skip)]
    pub trend: Option<TrendInfo>,
    /// The history, oldest first, in KB: one point per `HISTORY_STEP`. Shared
    /// with the tracker until the next point, so snapshots copy no points.
    #[serde(skip)]
    pub history: Option<Arc<[u32]>>,
}

impl TagRow {
    pub fn total(&self) -> u64 {
        self.paged + self.nonpaged
    }
}

/// The kernel pool by tag at one reading.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PoolTags {
    /// Sums over every tag, not only `rows`.
    pub paged: u64,
    pub nonpaged: u64,
    /// Number of tags in use.
    pub tags: usize,
    /// How long memwarden has been reading the tags.
    pub watched_secs: u64,
    /// The largest `TOP_TOTAL` tags, the `TOP_GROWTH` that grew most and up
    /// to `TOP_RISING` that keep growing, largest first.
    pub rows: Vec<TagRow>,
    /// History points taken so far (at most `HISTORY_POINTS`).
    #[serde(skip)]
    pub history_points: usize,
    /// Tags with a history.
    #[serde(skip)]
    pub history_tags: usize,
    /// Tags whose trend is `Trend::Rising`, among all, not only `rows`.
    #[serde(skip)]
    pub rising: usize,
}

struct Baseline {
    seen: Instant,
    total: u64,
}

/// One tag's history.
struct History {
    /// KB, oldest first.
    kb: VecDeque<u32>,
    /// `kb` as the rows share it; dropped when a point is added.
    shared: Option<Arc<[u32]>>,
    trend: TrendInfo,
}

impl History {
    fn new() -> History {
        History {
            kb: VecDeque::with_capacity(HISTORY_POINTS),
            shared: None,
            trend: TrendInfo { trend: Trend::Insufficient, rise: 0, span_secs: 0 },
        }
    }

    fn push(&mut self, kb: u32) {
        if self.kb.len() == HISTORY_POINTS {
            self.kb.pop_front();
        }
        self.kb.push_back(kb);
        self.shared = None;
    }

    fn shared(&mut self) -> Arc<[u32]> {
        self.shared.get_or_insert_with(|| self.kb.iter().copied().collect()).clone()
    }
}

/// Remembers each tag's first reading. Tags that disappear keep theirs, so
/// one that comes back is still measured from the first time.
#[derive(Default)]
pub struct Tracker {
    started: Option<Instant>,
    first: HashMap<Tag, Baseline>,
    /// Reads so far.
    reads: u64,
    /// When each history point was taken, in seconds since `started`
    /// (negative for verification points), oldest first.
    times: VecDeque<i64>,
    history: HashMap<Tag, History>,
    /// Verification: fill the history with made-up points at the first read.
    seed: bool,
}

impl Tracker {
    /// A tracker whose history is filled with made-up points at the first
    /// read when the verification flag `history` is set (see `verify_series`).
    pub fn from_env() -> Tracker {
        let flags = std::env::var(VERIFY_ENV).unwrap_or_default().to_ascii_lowercase();
        Tracker { seed: flags.split(',').any(|f| f.trim() == "history"), ..Tracker::default() }
    }

    pub fn update(&mut self, usage: &[TagUsage], now: Instant) -> PoolTags {
        let started = *self.started.get_or_insert(now);
        let at = now.saturating_duration_since(started).as_secs() as i64;
        if std::mem::take(&mut self.seed) {
            self.seed(usage, at);
        } else if self.reads.is_multiple_of(HISTORY_EVERY) {
            self.add_point(usage, at);
        }
        self.reads += 1;
        let mut rows: Vec<TagRow> = usage
            .iter()
            .map(|u| {
                let base = self.first.entry(u.tag).or_insert(Baseline { seen: now, total: u.total() });
                let watched = now.saturating_duration_since(base.seen);
                let change = u.total() as i64 - base.total as i64;
                TagRow {
                    tag: u.tag,
                    paged: u.paged,
                    nonpaged: u.nonpaged,
                    change,
                    watched_secs: watched.as_secs(),
                    per_hour: per_hour(change, watched),
                    trend: self.history.get(&u.tag).map(|h| h.trend),
                    history: None,
                }
            })
            .collect();
        let rising = rows.iter().filter(|r| r.trend.is_some_and(|t| t.trend == Trend::Rising)).count();
        rows = select(rows, TOP_TOTAL, TOP_GROWTH, TOP_RISING);
        for r in &mut rows {
            r.history = self.history.get_mut(&r.tag).map(History::shared);
        }
        PoolTags {
            paged: usage.iter().map(|u| u.paged).sum(),
            nonpaged: usage.iter().map(|u| u.nonpaged).sum(),
            tags: usage.len(),
            watched_secs: now.saturating_duration_since(started).as_secs(),
            rows,
            history_points: self.times.len(),
            history_tags: self.history.len(),
            rising,
        }
    }

    /// Adds a point to every history: the tag's total, or 0 for a tag that
    /// is gone. A tag at `HISTORY_FROM` or more starts a history here.
    fn add_point(&mut self, usage: &[TagUsage], at: i64) {
        if self.times.len() == HISTORY_POINTS {
            self.times.pop_front();
        }
        self.times.push_back(at);
        let mut seen = 0;
        for u in usage {
            let total = u.total();
            let history = match self.history.get_mut(&u.tag) {
                Some(h) => h,
                None if total >= HISTORY_FROM => self.history.entry(u.tag).or_insert_with(History::new),
                None => continue,
            };
            history.push(kb(total));
            seen += 1;
        }
        if seen < self.history.len() {
            let present: std::collections::HashSet<Tag> = usage.iter().map(|u| u.tag).collect();
            for (tag, h) in &mut self.history {
                if !present.contains(tag) {
                    h.push(0);
                }
            }
        }
        self.refresh_trends();
    }

    fn refresh_trends(&mut self) {
        let times = &self.times;
        for h in self.history.values_mut() {
            h.trend = trend_of(times, &h.kb);
        }
    }

    /// Verification only: a full day of made-up points for every tag of at
    /// least `HISTORY_FROM`, ending at its current total (see `verify_series`).
    fn seed(&mut self, usage: &[TagUsage], at: i64) {
        let step = HISTORY_STEP.as_secs() as i64;
        self.times = (0..HISTORY_POINTS as i64).map(|i| at - (HISTORY_POINTS as i64 - 1 - i) * step).collect();
        let mut big: Vec<&TagUsage> = usage.iter().filter(|u| u.total() >= HISTORY_FROM).collect();
        big.sort_by(|a, b| b.total().cmp(&a.total()).then(a.tag.cmp(&b.tag)));
        for (rank, u) in big.into_iter().enumerate() {
            let mut h = History::new();
            h.kb.extend(verify_series(u.tag, rank, kb(u.total())));
            self.history.insert(u.tag, h);
        }
        self.refresh_trends();
    }
}

/// The trend of one history; `times` are the tracker's point times, the
/// last `kb.len()` of which are this history's.
fn trend_of(times: &VecDeque<i64>, kb: &VecDeque<u32>) -> TrendInfo {
    let (trend, rise) = match kb.as_slices() {
        (all, []) => classify(all),
        _ => classify(&kb.iter().copied().collect::<Vec<_>>()),
    };
    let span_secs = match (times.back(), times.len().checked_sub(kb.len())) {
        (Some(last), Some(first)) if !kb.is_empty() => (last - times[first]).max(0) as u64,
        _ => 0,
    };
    TrendInfo { trend, rise: rise * 1024, span_secs }
}

/// Verification flags, shared with `poolview`.
pub const VERIFY_ENV: &str = "MEMWARDEN_POOLTAG_VERIFY";

fn kb(bytes: u64) -> u32 {
    (bytes / 1024).min(u64::from(u32::MAX)) as u32
}

/// What a tag's history looks like.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Trend {
    /// Every quarter's low is at or above the one before, and the last is
    /// clearly above the first: it does not come back down.
    Rising,
    /// The mirror image: every quarter's high at or below the one before.
    Falling,
    /// Hardly moves.
    Flat,
    /// Goes up and comes back down.
    Fluctuating,
    /// Less than `TREND_MIN_POINTS` points.
    Insufficient,
}

/// A tag's trend, as the rows carry it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrendInfo {
    pub trend: Trend,
    /// Bytes from the first quarter's low to the last quarter's low.
    pub rise: i64,
    /// Seconds from the first point of the history to the last.
    pub span_secs: u64,
}

/// Classifies a history (KB, oldest first; at most a day of it). Returns
/// the trend and the rise from the first quarter's low to the last one's,
/// in KB.
///
/// The history is cut into four equal quarters with lows `m1..m4` and highs
/// `M1..M4`. With `d = max(2 MB, 5% of m1)` and a tolerance
/// `e = max(256 KB, 1% of m1)`: rising when every low is at least the one
/// before (less `e`) and `m4 - m1 >= d`; falling when every high is at most
/// the one before (plus `e`) and `M1 - M4 >= d`; flat when the whole range
/// is under `max(1 MB, 2% of the mean)`; otherwise fluctuating.
pub fn classify(kb: &[u32]) -> (Trend, i64) {
    let n = kb.len();
    if n < TREND_MIN_POINTS {
        return (Trend::Insufficient, 0);
    }
    let quarter = |i: usize| &kb[i * n / 4..(i + 1) * n / 4];
    let lows: Vec<i64> = (0..4).map(|i| i64::from(*quarter(i).iter().min().expect("non-empty"))).collect();
    let highs: Vec<i64> = (0..4).map(|i| i64::from(*quarter(i).iter().max().expect("non-empty"))).collect();
    let rise = lows[3] - lows[0];
    let d = (2 * 1024).max(lows[0] * 5 / 100);
    let e = 256.max(lows[0] / 100);
    if lows.windows(2).all(|w| w[0] <= w[1] + e) && rise >= d {
        return (Trend::Rising, rise);
    }
    if highs.windows(2).all(|w| w[1] <= w[0] + e) && highs[0] - highs[3] >= d {
        return (Trend::Falling, rise);
    }
    let (min, max) = (lows.iter().min().copied().unwrap_or(0), highs.iter().max().copied().unwrap_or(0));
    let mean = kb.iter().map(|&v| i64::from(v)).sum::<i64>() / n as i64;
    if max - min < 1024.max(mean * 2 / 100) {
        return (Trend::Flat, rise);
    }
    (Trend::Fluctuating, rise)
}

/// Verification only: a made-up day of points ending at `end` KB. The
/// pattern goes by `rank` (largest tag first), so every trend shows up
/// among the largest tags; `smNp` follows the real series of 2026-12-14/15
/// scaled to `end`.
pub fn verify_series(tag: Tag, rank: usize, end: u32) -> Vec<u32> {
    let end = f64::from(end);
    let n = HISTORY_POINTS;
    // Deterministic noise in [-1, 1].
    let noise = |i: usize| {
        let x = (i as u64 ^ u64::from(u32::from_le_bytes(tag.0))).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        ((x >> 40) as f64 / (1u64 << 24) as f64) * 2.0 - 1.0
    };
    let to_kb = |v: f64| v.max(0.0).round() as u32;
    if tag.0 == *b"smNp" {
        let series = smnp_series();
        let last = f64::from(*series.last().expect("points"));
        return series.into_iter().map(|v| to_kb(f64::from(v) * end / last)).collect();
    }
    let at = |i: usize| i as f64 / (n - 1) as f64; // 0..=1
    let points: Vec<f64> = match rank % 6 {
        // Rising: +25% over the day, small noise.
        0 => (0..n).map(|i| end * (0.8 + 0.2 * at(i)) + end * 0.004 * noise(i)).collect(),
        // Fluctuating: two daily swings of ±15%.
        1 => (0..n).map(|i| end * (1.0 + 0.15 * (at(i) * 4.0 * std::f64::consts::PI).sin())).collect(),
        // Flat.
        2 => (0..n).map(|i| end * (1.0 + 0.002 * noise(i))).collect(),
        // Falling: from +30%.
        3 => (0..n).map(|i| end * (1.3 - 0.3 * at(i)) + end * 0.004 * noise(i)).collect(),
        // Steps up every 4 hours, never back.
        4 => (0..n).map(|i| end * (0.82 + 0.03 * (i / 48) as f64 + 0.03 * f64::from(u8::from(i == n - 1)))).collect(),
        // Seen for only 90 minutes.
        _ => (n - 18..n).map(|i| end * (1.0 + 0.01 * noise(i))).collect(),
    };
    let mut kb: Vec<u32> = points.into_iter().map(to_kb).collect();
    if let Some(last) = kb.last_mut() {
        *last = to_kb(end);
    }
    kb
}

/// `smNp` as the journal recorded it on 2026-12-14/15 (MB at hours after
/// 21:13), interpolated to one point every 5 minutes, in KB.
pub fn smnp_series() -> Vec<u32> {
    const KNOTS: [(f64, f64); 11] = [
        (0.0, 33.8),
        (0.9, 43.1),
        (1.9, 39.1),
        (2.7, 44.1),
        (9.9, 38.3),
        (10.1, 35.5),
        (10.4, 36.0),
        (10.6, 50.7),
        (10.9, 53.8),
        (11.1, 48.7),
        (11.4, 46.4),
    ];
    let end = KNOTS[KNOTS.len() - 1].0;
    let steps = (end * 12.0).round() as usize;
    (0..=steps)
        .map(|i| {
            let h = i as f64 / 12.0;
            let k = KNOTS.windows(2).find(|w| h <= w[1].0).unwrap_or(&KNOTS[KNOTS.len() - 2..]);
            let (a, b) = (k[0], k[1]);
            let mb = a.1 + (b.1 - a.1) * ((h - a.0) / (b.0 - a.0)).clamp(0.0, 1.0);
            (mb * 1024.0).round() as u32
        })
        .collect()
}

/// `change` per hour, once watched for `RATE_AFTER`.
pub fn per_hour(change: i64, watched: Duration) -> Option<i64> {
    (watched >= RATE_AFTER).then(|| (change as f64 * 3600.0 / watched.as_secs_f64()).round() as i64)
}

/// The `top` largest rows plus the `growth` rows that grew most (only
/// those that grew) and the `rising` ones that rose most (trend `Rising`),
/// largest first. Ties go by tag, so the order is stable.
pub fn select(mut rows: Vec<TagRow>, top: usize, growth: usize, rising: usize) -> Vec<TagRow> {
    rows.sort_by(|a, b| b.total().cmp(&a.total()).then(a.tag.cmp(&b.tag)));
    let mut keep: Vec<bool> = (0..rows.len()).map(|i| i < top).collect();
    let mut growing: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].change > 0).collect();
    growing.sort_by(|&a, &b| rows[b].change.cmp(&rows[a].change).then(rows[a].tag.cmp(&rows[b].tag)));
    for i in growing.into_iter().take(growth) {
        keep[i] = true;
    }
    let rise = |r: &TagRow| r.trend.filter(|t| t.trend == Trend::Rising).map(|t| t.rise);
    let mut risers: Vec<usize> = (0..rows.len()).filter(|&i| rise(&rows[i]).is_some()).collect();
    risers.sort_by(|&a, &b| rise(&rows[b]).cmp(&rise(&rows[a])).then(rows[a].tag.cmp(&rows[b].tag)));
    for i in risers.into_iter().take(rising) {
        keep[i] = true;
    }
    rows.into_iter().zip(keep).filter_map(|(r, k)| k.then_some(r)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1024 * 1024;

    fn tag(s: &str) -> Tag {
        Tag(s.as_bytes().try_into().unwrap())
    }

    /// Builds a buffer in the x64 layout, with junk in the fields not read.
    fn buffer(entries: &[(&str, u64, u64)]) -> Vec<u8> {
        let mut b = vec![0u8; HEADER + entries.len() * ENTRY];
        b[..4].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        b[4..8].copy_from_slice(&[0xEE; 4]);
        for (i, (t, paged, nonpaged)) in entries.iter().enumerate() {
            let e = &mut b[HEADER + i * ENTRY..HEADER + (i + 1) * ENTRY];
            e[..4].copy_from_slice(t.as_bytes());
            e[4..8].copy_from_slice(&7u32.to_le_bytes()); // PagedAllocs
            e[8..12].copy_from_slice(&5u32.to_le_bytes()); // PagedFrees
            e[12..16].copy_from_slice(&[0xEE; 4]);
            e[16..24].copy_from_slice(&paged.to_le_bytes());
            e[24..28].copy_from_slice(&9u32.to_le_bytes()); // NonPagedAllocs
            e[28..32].copy_from_slice(&3u32.to_le_bytes()); // NonPagedFrees
            e[32..40].copy_from_slice(&nonpaged.to_le_bytes());
        }
        b
    }

    fn row(t: &str, total: u64, change: i64) -> TagRow {
        TagRow { tag: tag(t), paged: total, nonpaged: 0, change, watched_secs: 0, per_hour: None, trend: None, history: None }
    }

    #[test]
    fn parses_several_entries() {
        let b = buffer(&[("GWGD", 0, 144 * MB), ("Ntf ", 3 * MB, 1024), ("\u{1}ab\\", 5, 6)]);
        let usage = parse(&b).unwrap();
        assert_eq!(usage.len(), 3);
        assert_eq!(usage[0], TagUsage { tag: tag("GWGD"), paged: 0, nonpaged: 144 * MB });
        assert_eq!(usage[1], TagUsage { tag: tag("Ntf "), paged: 3 * MB, nonpaged: 1024 });
        assert_eq!(usage[2].tag.0, [1, b'a', b'b', b'\\']);
        assert_eq!(usage[2].total(), 11);
        // Trailing bytes after the last entry (the buffer is larger than needed) are ignored.
        let mut longer = b.clone();
        longer.extend_from_slice(&[0xAB; 100]);
        assert_eq!(parse(&longer).unwrap(), usage);
    }

    #[test]
    fn parses_an_empty_list() {
        assert_eq!(parse(&buffer(&[])).unwrap(), Vec::new());
        assert_eq!(parse(&[0, 0, 0, 0]).unwrap(), Vec::new());
    }

    #[test]
    fn rejects_short_buffers() {
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&[1, 0]), None);
        let b = buffer(&[("AAAA", 1, 2), ("BBBB", 3, 4)]);
        assert_eq!(parse(&b[..b.len() - 1]), None);
        // A count far beyond the buffer, including one that would overflow.
        let mut huge = b.clone();
        huge[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse(&huge), None);
    }

    #[test]
    fn tag_text_round_trips() {
        assert_eq!(tag("Ntf ").to_string(), "Ntf ");
        let odd = Tag([0, b'\\', b'z', 0xFF]);
        assert_eq!(odd.to_string(), "\\x00\\x5Cz\\xFF");
        assert_eq!(Tag::try_from(odd.to_string()), Ok(odd));
        assert_eq!(Tag::try_from("GWGD".to_string()), Ok(tag("GWGD")));
        assert!(Tag::try_from("TooLong".to_string()).is_err());
        assert!(Tag::try_from("ab\\x".to_string()).is_err());
        assert!(Tag::try_from("ab\\xZZ".to_string()).is_err());
    }

    #[test]
    fn rows_serialize_with_text_tags() {
        let pool = PoolTags {
            paged: 10,
            nonpaged: 20,
            tags: 2,
            watched_secs: 60,
            rows: vec![TagRow {
                tag: tag("GVM_"),
                paged: 1,
                nonpaged: 2,
                change: -3,
                watched_secs: 60,
                per_hour: Some(-180),
                trend: None,
                history: None,
            }],
            ..PoolTags::default()
        };
        let json = serde_json::to_string(&pool).unwrap();
        assert!(json.contains("\"tag\":\"GVM_\""), "{json}");
        assert_eq!(serde_json::from_str::<PoolTags>(&json).unwrap(), pool);
    }

    #[test]
    fn tracks_change_and_rate_from_first_sight() {
        let t0 = Instant::now();
        let mut tracker = Tracker::default();
        let first = tracker.update(&[TagUsage { tag: tag("AAAA"), paged: 100 * MB, nonpaged: 0 }], t0);
        assert_eq!(first.rows[0].change, 0);
        assert_eq!(first.rows[0].per_hour, None);
        assert_eq!(first.watched_secs, 0);

        // 20 minutes later: change shown, rate not yet; a new tag starts at zero change.
        let t1 = t0 + Duration::from_secs(20 * 60);
        let now = [
            TagUsage { tag: tag("AAAA"), paged: 110 * MB, nonpaged: 0 },
            TagUsage { tag: tag("BBBB"), paged: 0, nonpaged: 50 * MB },
        ];
        let second = tracker.update(&now, t1);
        assert_eq!(second.paged, 110 * MB);
        assert_eq!(second.nonpaged, 50 * MB);
        assert_eq!(second.tags, 2);
        let a = second.rows.iter().find(|r| r.tag == tag("AAAA")).unwrap();
        assert_eq!(a.change, (10 * MB) as i64);
        assert_eq!(a.per_hour, None);
        let b = second.rows.iter().find(|r| r.tag == tag("BBBB")).unwrap();
        assert_eq!(b.change, 0);

        // 2 hours after start: AAAA released 20 MB, -10 MB per hour; BBBB
        // grew 25 MB in 100 minutes, 15 MB per hour.
        let t2 = t0 + Duration::from_secs(2 * 3600);
        let now = [
            TagUsage { tag: tag("AAAA"), paged: 80 * MB, nonpaged: 0 },
            TagUsage { tag: tag("BBBB"), paged: 0, nonpaged: 75 * MB },
        ];
        let third = tracker.update(&now, t2);
        assert_eq!(third.watched_secs, 7200);
        let a = third.rows.iter().find(|r| r.tag == tag("AAAA")).unwrap();
        assert_eq!(a.change, -((20 * MB) as i64));
        assert_eq!(a.per_hour, Some(-((10 * MB) as i64)));
        let b = third.rows.iter().find(|r| r.tag == tag("BBBB")).unwrap();
        assert_eq!(b.watched_secs, 100 * 60);
        assert_eq!(b.per_hour, Some((15 * MB) as i64));
    }

    #[test]
    fn rate_waits_for_half_an_hour() {
        assert_eq!(per_hour(1000, Duration::from_secs(29 * 60 + 59)), None);
        assert_eq!(per_hour(1000, RATE_AFTER), Some(2000));
        assert_eq!(per_hour(-1000, Duration::from_secs(4 * 3600)), Some(-250));
    }

    #[test]
    fn selects_top_by_total_and_by_growth() {
        // Totals 100..=1 for tags T000..T099; small ones grew.
        let mut rows: Vec<TagRow> = (0..100).map(|i| row(&format!("T{i:03}"), 100 - i, 0)).collect();
        rows[95].change = 50; // total 5
        rows[90].change = 70; // total 10
        rows[2].change = 999; // already in the top
        rows[50].change = -500; // shrinking never counts as growth
        let picked = select(rows, 3, 2, 0);
        let tags: Vec<String> = picked.iter().map(|r| r.tag.to_string()).collect();
        // Top 3 by total, then the two growers outside it, still largest first.
        assert_eq!(tags, ["T000", "T001", "T002", "T090"]);

        // The union, not a sum: nothing repeated when growth and size overlap.
        let rows = vec![row("AAAA", 10, 5), row("BBBB", 20, 0), row("CCCC", 1, 1)];
        let tags: Vec<String> = select(rows, 2, 2, 0).iter().map(|r| r.tag.to_string()).collect();
        assert_eq!(tags, ["BBBB", "AAAA", "CCCC"]);

        assert!(select(Vec::new(), 30, 10, 10).is_empty());

        // A small tag that keeps rising is carried even though it did not
        // grow most since start; the one that rose most comes first.
        let rising = |r: TagRow, rise: i64| TagRow {
            trend: Some(TrendInfo { trend: Trend::Rising, rise, span_secs: 0 }),
            ..r
        };
        let rows = vec![row("BIG1", 100, 50), row("BIG2", 90, 0), rising(row("SLOW", 2, 0), 3), rising(row("FAST", 1, 0), 9)];
        let tags: Vec<String> = select(rows.clone(), 2, 1, 1).iter().map(|r| r.tag.to_string()).collect();
        assert_eq!(tags, ["BIG1", "BIG2", "FAST"]);
        assert_eq!(select(rows, 2, 1, 5).len(), 4);
    }

    const KB: u32 = 1;
    const MB_KB: u32 = 1024;

    /// Deterministic noise in [-1, 1].
    fn wobble(i: usize) -> f64 {
        ((i as f64) * 12.9898).sin() * 0.999
    }

    #[test]
    fn smnp_fluctuates() {
        let s = smnp_series();
        // 0 h to 11.4 h, one point every 5 minutes.
        assert_eq!(s.len(), 138);
        assert_eq!(s[0], (33.8f64 * 1024.0).round() as u32);
        assert_eq!(*s.last().unwrap(), (46.4f64 * 1024.0).round() as u32);
        // 0.9 h is point 10.8: between 43.1 at 0.9 h on both sides.
        assert!(s[11] < 43 * MB_KB + 200 && s[11] > 42 * MB_KB, "{}", s[11]);
        assert_eq!(classify(&s).0, Trend::Fluctuating);
        // The verification series is the same shape, scaled.
        let v = verify_series(Tag(*b"smNp"), 0, 50 * MB_KB);
        assert_eq!(v.len(), 138);
        assert_eq!(*v.last().unwrap(), 50 * MB_KB);
        assert_eq!(classify(&v).0, Trend::Fluctuating);
    }

    #[test]
    fn linear_rise_with_noise_is_rising() {
        // 100 MB, +0.5 MB an hour for a day, ±0.4 MB of noise.
        let s: Vec<u32> = (0..288)
            .map(|i| (100.0 * 1024.0 + i as f64 * 512.0 / 12.0 + 400.0 * wobble(i)).round() as u32)
            .collect();
        let (trend, rise) = classify(&s);
        assert_eq!(trend, Trend::Rising);
        assert!(rise > 8 * 1024 && rise < 10 * 1024, "{rise}");
    }

    #[test]
    fn steps_that_never_come_back_are_rising() {
        // +3 MB every 3 hours, from 40 MB, flat in between.
        let s: Vec<u32> = (0..288).map(|i| 40 * MB_KB + 3 * MB_KB * (i as u32 / 36)).collect();
        assert_eq!(classify(&s).0, Trend::Rising);
        // Two steps up within a few hours (only 2.5 hours of history) also count.
        let s: Vec<u32> = (0..30).map(|i| 40 * MB_KB + 2 * MB_KB * u32::from(i >= 10) + 2 * MB_KB * u32::from(i >= 20)).collect();
        assert_eq!(classify(&s).0, Trend::Rising);
    }

    #[test]
    fn constant_is_flat_and_decline_is_falling() {
        assert_eq!(classify(&[50 * MB_KB; 288]).0, Trend::Flat);
        // ±0.3 MB around 50 MB: under 2% of the mean.
        let s: Vec<u32> = (0..100).map(|i| (50.0 * 1024.0 + 300.0 * wobble(i)) as u32).collect();
        assert_eq!(classify(&s).0, Trend::Flat);
        // A small tag: 300 KB going up and down by 200 KB is still flat (under 1 MB).
        let s: Vec<u32> = (0..100).map(|i| 300 * KB + if i % 7 == 0 { 200 } else { 0 }).collect();
        assert_eq!(classify(&s).0, Trend::Flat);
        let s: Vec<u32> = (0..200).map(|i| (80.0 * 1024.0 - i as f64 * 100.0 + 200.0 * wobble(i)) as u32).collect();
        assert_eq!(classify(&s).0, Trend::Falling);
        // A tag that disappears (0 from then on) is falling too.
        let s: Vec<u32> = (0..48).map(|i| if i < 30 { 5 * MB_KB } else { 0 }).collect();
        assert_eq!(classify(&s).0, Trend::Falling);
    }

    #[test]
    fn short_history_is_insufficient() {
        assert_eq!(classify(&[]).0, Trend::Insufficient);
        let s: Vec<u32> = (0..23).map(|i| 10 * MB_KB + i * MB_KB).collect();
        assert_eq!(classify(&s).0, Trend::Insufficient);
        let s: Vec<u32> = (0..24).map(|i| 10 * MB_KB + i * MB_KB).collect();
        assert_eq!(classify(&s).0, Trend::Rising);
    }

    #[test]
    fn swings_that_return_are_fluctuating() {
        // Up 20 MB and back, twice; ends higher than it started.
        let s: Vec<u32> =
            (0..288).map(|i| (60.0 * 1024.0 + 20.0 * 1024.0 * (i as f64 / 287.0 * 4.0 * std::f64::consts::PI).sin().abs()) as u32).collect();
        assert_eq!(classify(&s).0, Trend::Fluctuating);
        // A single bump in the middle.
        let s: Vec<u32> = (0..100).map(|i| if (40..60).contains(&i) { 30 * MB_KB } else { 20 * MB_KB }).collect();
        assert_eq!(classify(&s).0, Trend::Fluctuating);
    }

    fn usage(t: &str, bytes: u64) -> TagUsage {
        TagUsage { tag: tag(t), paged: bytes, nonpaged: 0 }
    }

    #[test]
    fn history_keeps_a_point_every_fifth_read() {
        let t0 = Instant::now();
        let mut tracker = Tracker::default();
        let minute = |i: u64| t0 + Duration::from_secs(60 * i);
        // BIG has 2 MB; SMAL 512 KB until read 10, then 1 MB; TINY never reaches 1 MB.
        let mut last = PoolTags::default();
        for i in 0..12u64 {
            let small = if i >= 10 { MB } else { 512 * 1024 };
            last = tracker.update(&[usage("BIG ", 2 * MB + i * 1024), usage("SMAL", small), usage("TINY", 4096)], minute(i));
        }
        // Points at reads 0, 5 and 10.
        assert_eq!(last.history_points, 3);
        assert_eq!(last.history_tags, 2);
        let row = |p: &PoolTags, t: &str| p.rows.iter().find(|r| r.tag == tag(t)).cloned().unwrap();
        assert_eq!(&*row(&last, "BIG ").history.unwrap(), &[2048, 2053, 2058]);
        // SMAL starts at the point where it reached 1 MB.
        assert_eq!(&*row(&last, "SMAL").history.unwrap(), &[1024]);
        assert_eq!(row(&last, "TINY").history, None);
        assert_eq!(row(&last, "TINY").trend, None);
        let big = row(&last, "BIG ").trend.unwrap();
        assert_eq!(big.trend, Trend::Insufficient);
        assert_eq!(big.span_secs, 600);

        // Rows between points share the same points, not copies.
        let next = tracker.update(&[usage("BIG ", 3 * MB), usage("SMAL", 100)], minute(12));
        assert!(Arc::ptr_eq(&row(&last, "BIG ").history.unwrap(), &row(&next, "BIG ").history.unwrap()));

        // SMAL shrinks below 1 MB and BIG disappears: both keep being recorded.
        for i in 13..16 {
            last = tracker.update(&[usage("SMAL", 100 * 1024)], minute(i));
        }
        assert_eq!(last.history_points, 4);
        assert_eq!(&*row(&last, "SMAL").history.unwrap(), &[1024, 100]);
        // BIG is not in the rows any more (gone), but its history got a 0.
        assert!(last.rows.iter().all(|r| r.tag != tag("BIG ")));
        assert_eq!(tracker.history[&tag("BIG ")].kb, [2048, 2053, 2058, 0]);
    }

    #[test]
    fn history_is_capped_at_a_day() {
        let t0 = Instant::now();
        let mut tracker = Tracker::default();
        let reads = (HISTORY_POINTS as u64 + 10) * HISTORY_EVERY;
        let mut last = PoolTags::default();
        for i in 0..reads {
            let total = 10 * MB + i / HISTORY_EVERY * 20 * 1024;
            last = tracker.update(&[usage("GROW", total)], t0 + Duration::from_secs(60 * i));
        }
        let r = &last.rows[0];
        let h = r.history.clone().unwrap();
        assert_eq!(h.len(), HISTORY_POINTS);
        assert_eq!(last.history_points, HISTORY_POINTS);
        // The 10 oldest points were dropped.
        assert_eq!(h[0], 10 * MB_KB + 200);
        let trend = r.trend.unwrap();
        assert_eq!(trend.trend, Trend::Rising);
        assert_eq!(trend.span_secs, (HISTORY_POINTS as u64 - 1) * HISTORY_STEP.as_secs());
        assert_eq!(last.rising, 1);
    }

    #[test]
    fn verification_seeds_every_trend() {
        let usage: Vec<TagUsage> = (0..12).map(|i| usage(&format!("T{i:03}"), (100 - i) * MB)).chain([usage("smNp", 40 * MB)]).collect();
        let mut tracker = Tracker { seed: true, ..Tracker::default() };
        let pool = tracker.update(&usage, Instant::now());
        assert_eq!(pool.history_points, HISTORY_POINTS);
        let trend = |t: &str| pool.rows.iter().find(|r| r.tag == tag(t)).unwrap().trend.unwrap().trend;
        let seen: Vec<Trend> = (0..6).map(|i| trend(&format!("T{i:03}"))).collect();
        assert_eq!(seen, [Trend::Rising, Trend::Fluctuating, Trend::Flat, Trend::Falling, Trend::Rising, Trend::Insufficient]);
        assert_eq!(trend("smNp"), Trend::Fluctuating);
        // Every history ends at the tag's total now.
        for r in &pool.rows {
            assert_eq!(*r.history.as_ref().unwrap().last().unwrap(), kb(r.total()), "{}", r.tag);
        }
        // The next real point continues after the seeded ones.
        let mut tracker2 = tracker;
        for i in 1..=HISTORY_EVERY {
            tracker2.update(&usage, Instant::now() + Duration::from_secs(60 * i));
        }
        assert_eq!(tracker2.times.len(), HISTORY_POINTS);
    }

    /// Reads the real list and prints the top 10, the sums next to the PDH
    /// pool counters, and the read time.
    /// `cargo test pooltag_on -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn pooltag_on_this_machine() {
        use crate::process::Collector;
        use crate::system;

        let own_private = |c: &mut Collector| {
            let me = std::process::id();
            c.list().unwrap().into_iter().find(|p| p.pid == me).and_then(|p| p.stats).map_or(0, |s| s.private)
        };
        let mut collector = Collector::default();
        let before = own_private(&mut collector);
        let mut reader = Reader::default();
        let mut tracker = Tracker::default();
        let mut times = Vec::new();
        let mut pool = PoolTags::default();
        for _ in 0..10 {
            let t = Instant::now();
            let usage = reader.read().expect("pool tags");
            pool = tracker.update(&usage, Instant::now());
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let after = own_private(&mut collector);
        let mb = |b: u64| b as f64 / MB as f64;
        println!("{} tags, {} rows kept", pool.tags, pool.rows.len());
        println!("read + track: {:.2?} ms (first {:.2} ms)", times, times[0]);
        println!("private bytes of this process: {:.1} MB before, {:.1} MB after", mb(before), mb(after));
        let sys = system::query().unwrap();
        println!(
            "tag sums: paged {:.0} MB, nonpaged {:.0} MB; GetPerformanceInfo: paged {:.0} MB, nonpaged {:.0} MB",
            mb(pool.paged),
            mb(pool.nonpaged),
            mb(sys.kernel_paged),
            mb(sys.kernel_nonpaged)
        );
        for r in pool.rows.iter().take(10) {
            println!("{:>6}  paged {:>7.1} MB  nonpaged {:>7.1} MB", r.tag.to_string(), mb(r.paged), mb(r.nonpaged));
        }
        // A full day of history for every tag of 1 MB or more (the most it can hold).
        let usage = reader.read().expect("pool tags");
        // Baselines first, so the difference is the history alone.
        let mut full = Tracker::default();
        full.update(&usage, Instant::now());
        full.reads = 1;
        let before = own_private(&mut collector);
        full.seed = true;
        let t = Instant::now();
        let seeded = full.update(&usage, Instant::now());
        let seed_ms = t.elapsed().as_secs_f64() * 1000.0;
        // A point read: every history gets a point and a new trend.
        full.reads = HISTORY_EVERY;
        let t = Instant::now();
        let pointed = full.update(&usage, Instant::now());
        let point_ms = t.elapsed().as_secs_f64() * 1000.0;
        let after = own_private(&mut collector);
        println!(
            "history: {} tags of 1 MB or more, {} points each; seed {seed_ms:.2} ms, point read {point_ms:.2} ms; private {:+.2} MB",
            seeded.history_tags,
            pointed.history_points,
            mb(after) - mb(before)
        );
        println!("live tags at 1 MB or more now: {}", usage.iter().filter(|u| u.total() >= HISTORY_FROM).count());
        let near = |a: u64, b: u64| a > b / 4 && a < b * 4;
        assert!(near(pool.nonpaged, sys.kernel_nonpaged), "nonpaged sums differ too much");
        assert!(near(pool.paged, sys.kernel_paged), "paged sums differ too much");
    }
}
