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

use std::collections::HashMap;
use std::fmt;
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
    /// The largest `TOP_TOTAL` tags and the `TOP_GROWTH` that grew most,
    /// largest first.
    pub rows: Vec<TagRow>,
}

struct Baseline {
    seen: Instant,
    total: u64,
}

/// Remembers each tag's first reading. Tags that disappear keep theirs, so
/// one that comes back is still measured from the first time.
#[derive(Default)]
pub struct Tracker {
    started: Option<Instant>,
    first: HashMap<Tag, Baseline>,
}

impl Tracker {
    pub fn update(&mut self, usage: &[TagUsage], now: Instant) -> PoolTags {
        let started = *self.started.get_or_insert(now);
        let rows = usage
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
                }
            })
            .collect();
        PoolTags {
            paged: usage.iter().map(|u| u.paged).sum(),
            nonpaged: usage.iter().map(|u| u.nonpaged).sum(),
            tags: usage.len(),
            watched_secs: now.saturating_duration_since(started).as_secs(),
            rows: select(rows, TOP_TOTAL, TOP_GROWTH),
        }
    }
}

/// `change` per hour, once watched for `RATE_AFTER`.
pub fn per_hour(change: i64, watched: Duration) -> Option<i64> {
    (watched >= RATE_AFTER).then(|| (change as f64 * 3600.0 / watched.as_secs_f64()).round() as i64)
}

/// The `top` largest rows plus the `growth` rows that grew most (only
/// those that grew), largest first. Ties go by tag, so the order is stable.
pub fn select(mut rows: Vec<TagRow>, top: usize, growth: usize) -> Vec<TagRow> {
    rows.sort_by(|a, b| b.total().cmp(&a.total()).then(a.tag.cmp(&b.tag)));
    let mut keep: Vec<bool> = (0..rows.len()).map(|i| i < top).collect();
    let mut growing: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].change > 0).collect();
    growing.sort_by(|&a, &b| rows[b].change.cmp(&rows[a].change).then(rows[a].tag.cmp(&rows[b].tag)));
    for i in growing.into_iter().take(growth) {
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
        TagRow { tag: tag(t), paged: total, nonpaged: 0, change, watched_secs: 0, per_hour: None }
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
            rows: vec![TagRow { tag: tag("GVM_"), paged: 1, nonpaged: 2, change: -3, watched_secs: 60, per_hour: Some(-180) }],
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
        let picked = select(rows, 3, 2);
        let tags: Vec<String> = picked.iter().map(|r| r.tag.to_string()).collect();
        // Top 3 by total, then the two growers outside it, still largest first.
        assert_eq!(tags, ["T000", "T001", "T002", "T090"]);

        // The union, not a sum: nothing repeated when growth and size overlap.
        let rows = vec![row("AAAA", 10, 5), row("BBBB", 20, 0), row("CCCC", 1, 1)];
        let tags: Vec<String> = select(rows, 2, 2).iter().map(|r| r.tag.to_string()).collect();
        assert_eq!(tags, ["BBBB", "AAAA", "CCCC"]);

        assert!(select(Vec::new(), 30, 10).is_empty());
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
        let near = |a: u64, b: u64| a > b / 4 && a < b * 4;
        assert!(near(pool.nonpaged, sys.kernel_nonpaged), "nonpaged sums differ too much");
        assert!(near(pool.paged, sys.kernel_paged), "paged sums differ too much");
    }
}
