//! Memory journal (milestone M11): compact snapshots kept on disk, so the
//! memory of today can be compared with that of an earlier boot.
//!
//! Off by default. Only while the user has "Keep a journal" on, one record is
//! appended at once, then every `INTERVAL`, and one more when memwarden exits
//! normally, to `%LOCALAPPDATA%\memwarden\journal\YYYY-MM-DD.jsonl` (local
//! date, one JSON object per line). After a crash or a forced restart there is
//! no exit record; the last periodic one is the baseline. Files older than
//! `KEEP_DAYS` are deleted when a record is written; "Delete all records"
//! deletes every `.jsonl` file in the folder.
//!
//! This is the only module that writes these files. A record holds numbers,
//! program names (executable file names) with their category, and pool tags.
//! Never command lines, PIDs, window titles, tab URLs or titles, user names
//! or paths.
//!
//! The sampler thread builds a `Record` with every sample (the dashboard
//! compares against the latest one) and hands it to the writer thread when
//! one is due, so writing never waits for the UI, nor the UI for the disk.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui;
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};

use crate::classify::{AppUsage, Category, Resident};
use crate::pooltag::{PoolTags, Tag};
use crate::system::{PageLists, SystemMemory};

/// Format version of a record.
pub const VERSION: u32 = 1;
/// Time between periodic records.
pub const INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Files of this many days are kept (today included); older ones are deleted.
pub const KEEP_DAYS: i64 = 30;
/// Programs and pool tags a record keeps, largest first.
pub const TOP_PROGRAMS: usize = 15;
pub const TOP_TAGS: usize = 20;
/// Records whose boot times differ by less than this belong to the same
/// boot (the boot time is computed from the clock and the uptime, so it
/// moves a little when the clock is adjusted).
pub const SAME_BOOT: i64 = 120;
/// Verification only: keep the journal in this folder instead of
/// `%LOCALAPPDATA%\memwarden\journal`. Unset, nothing changes.
const DIR_ENV: &str = "MEMWARDEN_JOURNAL_DIR";
const EXTENSION: &str = "jsonl";

/// Why a record was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The journal was turned on, or memwarden started with it on.
    Start,
    /// Every `INTERVAL`.
    Interval,
    /// memwarden exited normally.
    Exit,
}

/// One program in a record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Program {
    /// Executable file name, as the applications table shows it.
    pub name: String,
    /// `Category` code, such as `application` or `vm`.
    pub category: String,
    /// Private bytes (commit).
    pub private: u64,
    /// Private working set (in RAM); `None` when it could not be read.
    #[serde(default)]
    pub private_ws: Option<u64>,
}

/// One pool tag in a record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PoolTag {
    pub tag: Tag,
    pub paged: u64,
    pub nonpaged: u64,
}

impl PoolTag {
    pub fn total(&self) -> u64 {
        self.paged + self.nonpaged
    }
}

/// One journal record (format version 1). Byte counts unless named
/// otherwise; the `Option`s are `None` when the counter could not be read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub v: u32,
    pub kind: Kind,
    /// Seconds since 1970 (UTC).
    pub time: i64,
    /// Local time, `YYYY-MM-DD HH:MM:SS`.
    pub local: String,
    /// When Windows started (seconds since 1970, UTC), and in local time.
    pub boot: i64,
    pub boot_local: String,
    /// Seconds since Windows started.
    pub uptime: u64,
    pub phys_total: u64,
    pub phys_avail: u64,
    pub commit: u64,
    pub commit_limit: u64,
    /// Paged pool, all of it and the part in RAM; nonpaged pool.
    pub paged_pool: u64,
    #[serde(default)]
    pub paged_resident: Option<u64>,
    pub nonpaged_pool: u64,
    #[serde(default)]
    pub standby: Option<u64>,
    #[serde(default)]
    pub modified: Option<u64>,
    #[serde(default)]
    pub free: Option<u64>,
    /// Private working set of "Memory Compression" (the compression store).
    #[serde(default)]
    pub compression: Option<u64>,
    /// Private working set of every program together, not only `programs`.
    pub programs_ws: u64,
    /// The `TOP_PROGRAMS` programs with the most private bytes.
    pub programs: Vec<Program>,
    /// The `TOP_TAGS` largest pool tags; empty when they could not be read.
    pub tags: Vec<PoolTag>,
}

impl Record {
    /// A record of one sample. `apps` and `residents` come sorted largest
    /// first (as `classify` returns them); only names and sizes are kept.
    pub fn build(
        stamp: Stamp,
        sys: &SystemMemory,
        lists: Option<PageLists>,
        apps: &[AppUsage],
        residents: &[Resident],
        pool: Option<&PoolTags>,
        uptime: Duration,
    ) -> Record {
        let ws: HashMap<String, u64> = residents.iter().map(|r| (r.name.to_lowercase(), r.private_ws)).collect();
        let mut programs: Vec<Program> = apps
            .iter()
            .map(|a| Program {
                name: file_name(&a.name).to_owned(),
                category: category_code(a.category).to_owned(),
                private: a.private,
                private_ws: ws.get(&a.name.to_lowercase()).copied(),
            })
            .collect();
        programs.sort_by(|a, b| b.private.cmp(&a.private).then_with(|| a.name.cmp(&b.name)));
        programs.truncate(TOP_PROGRAMS);
        let mut tags: Vec<PoolTag> = pool
            .map(|p| p.rows.iter().map(|r| PoolTag { tag: r.tag, paged: r.paged, nonpaged: r.nonpaged }).collect())
            .unwrap_or_default();
        tags.sort_by(|a, b| b.total().cmp(&a.total()).then(a.tag.cmp(&b.tag)));
        tags.truncate(TOP_TAGS);
        let uptime = uptime.as_secs();
        let boot = stamp.unix - uptime as i64;
        Record {
            v: VERSION,
            kind: Kind::Interval,
            time: stamp.unix,
            local: local_text(stamp.unix, stamp.offset),
            boot,
            boot_local: local_text(boot, stamp.offset),
            uptime,
            phys_total: sys.phys_total,
            phys_avail: sys.phys_avail,
            commit: sys.commit_total,
            commit_limit: sys.commit_limit,
            paged_pool: sys.kernel_paged,
            paged_resident: lists.map(|l| l.paged_resident),
            nonpaged_pool: sys.kernel_nonpaged,
            standby: lists.map(|l| l.standby),
            modified: lists.map(|l| l.modified),
            free: lists.map(|l| l.free),
            compression: residents.iter().find(|r| r.name.eq_ignore_ascii_case("Memory Compression")).map(|r| r.private_ws),
            programs_ws: residents.iter().map(|r| r.private_ws).sum(),
            programs,
            tags,
        }
    }

    /// Physical memory in use, as the physical memory card shows it.
    pub fn in_use(&self) -> u64 {
        self.phys_total.saturating_sub(self.phys_avail)
    }

    /// Kernel pool in RAM: nonpaged plus the resident paged pool (all of the
    /// paged pool when the counter was not read).
    pub fn kernel_in_ram(&self) -> u64 {
        self.nonpaged_pool + self.paged_resident.unwrap_or(self.paged_pool)
    }

    /// The local date, which names the file the record goes to.
    pub fn date(&self) -> &str {
        self.local.get(..10).unwrap_or(&self.local)
    }
}

/// Only the file name, in case a name ever carries a path.
fn file_name(name: &str) -> &str {
    name.rsplit(['\\', '/']).next().unwrap_or(name)
}

/// Stable code of a category in the file (`category.vm` → `vm`).
pub fn category_code(c: Category) -> &'static str {
    c.label_key().trim_start_matches("category.")
}

pub fn category_from_code(code: &str) -> Option<Category> {
    Category::ALL.into_iter().find(|c| category_code(*c) == code)
}

// ---------- time ----------

/// A moment: seconds since 1970 (UTC) and the local UTC offset in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub unix: i64,
    pub offset: i64,
}

impl Stamp {
    pub fn now() -> Stamp {
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let (local, utc) = unsafe { (GetLocalTime(), GetSystemTime()) };
        // The two calls can fall on either side of a second; offsets are
        // whole quarter hours.
        let diff = system_seconds(&local) - system_seconds(&utc);
        Stamp { unix, offset: (diff as f64 / 900.0).round() as i64 * 900 }
    }
}

fn system_seconds(t: &SYSTEMTIME) -> i64 {
    let days = days_from_civil(i64::from(t.wYear), i64::from(t.wMonth), i64::from(t.wDay));
    days * 86_400 + i64::from(t.wHour) * 3600 + i64::from(t.wMinute) * 60 + i64::from(t.wSecond)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of a day number from `days_from_civil`.
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { yoe + era * 400 + 1 } else { yoe + era * 400 }, m, d)
}

/// `YYYY-MM-DD HH:MM:SS` of `unix` at the UTC offset.
pub fn local_text(unix: i64, offset: i64) -> String {
    let t = unix + offset;
    let (y, m, d) = civil_from_days(t.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// The day number of a journal file name (`YYYY-MM-DD.jsonl`); `None` for
/// any other name, so no other file is ever touched.
pub fn file_day(name: &str) -> Option<i64> {
    let date = name.strip_suffix(".jsonl")?;
    let b = date.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let s = &date[r];
        s.bytes().all(|c| c.is_ascii_digit()).then(|| s.parse().ok())?
    };
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then(|| days_from_civil(y, m, d))
}

// ---------- files ----------

/// Where the journal is kept; `None` without `%LOCALAPPDATA%`.
pub fn default_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(DIR_ENV).filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("memwarden").join("journal"))
}

/// Appends `record` to its day's file and deletes files older than
/// `KEEP_DAYS`. Returns how many old files were deleted.
pub fn append(dir: &Path, record: &Record) -> io::Result<usize> {
    fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}.{EXTENSION}", record.date()));
    let mut line = serde_json::to_string(record).map_err(io::Error::other)?;
    line.push('\n');
    let mut file = OpenOptions::new().read(true).append(true).create(true).open(&path)?;
    // A line cut short (power loss while writing) must not swallow this one.
    if file.metadata()?.len() > 0 {
        let mut last = [0u8];
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            line.insert(0, '\n');
        }
    }
    file.write_all(line.as_bytes())?;
    let today = file_day(&format!("{}.{EXTENSION}", record.date())).unwrap_or(i64::MAX);
    clean(dir, today)
}

/// Deletes journal files dated `KEEP_DAYS` or more days before `today`
/// (a `days_from_civil` day number). Only `YYYY-MM-DD.jsonl` files.
pub fn clean(dir: &Path, today: i64) -> io::Result<usize> {
    let mut deleted = 0;
    for (path, day) in journal_files(dir)? {
        if today - day >= KEEP_DAYS {
            fs::remove_file(path)?;
            deleted += 1;
        }
    }
    Ok(deleted)
}

/// Deletes every `.jsonl` file in the folder, then the folder if it is
/// empty. Returns how many files were deleted.
pub fn delete_all(dir: &Path) -> io::Result<usize> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut deleted = 0;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION)) {
            fs::remove_file(&path)?;
            deleted += 1;
        }
    }
    // Fails when anything else is left in the folder; that is fine.
    let _ = fs::remove_dir(dir);
    Ok(deleted)
}

/// `YYYY-MM-DD.jsonl` files in the folder (not its subfolders), oldest first.
fn journal_files(dir: &Path) -> io::Result<Vec<(PathBuf, i64)>> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        if let Some(day) = entry.file_name().to_str().and_then(file_day) {
            files.push((entry.path(), day));
        }
    }
    files.sort_by_key(|f| f.1);
    Ok(files)
}

// ---------- reading ----------

/// What the record list needs of a record; the record itself is read again
/// when it is selected, so a month of records is not kept in memory.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub file: PathBuf,
    /// Line number in the file, from 0.
    pub line: usize,
    pub kind: Kind,
    pub time: i64,
    pub local: String,
    pub boot: i64,
    pub boot_local: String,
    pub uptime: u64,
}

#[derive(Deserialize)]
struct Head {
    v: u32,
    kind: Kind,
    time: i64,
    local: String,
    boot: i64,
    boot_local: String,
    uptime: u64,
}

/// The records found in the journal folder, oldest first.
#[derive(Debug, Default)]
pub struct Index {
    pub entries: Vec<Entry>,
    /// Lines that were not a record this version can read.
    pub skipped: usize,
}

/// Reads the list of records in `dir`. Lines that are not valid records are
/// skipped and counted; a missing folder is an empty journal.
pub fn load_index(dir: &Path) -> io::Result<Index> {
    let mut index = Index::default();
    for (path, _) in journal_files(dir)? {
        let reader = BufReader::new(fs::File::open(&path)?);
        for (line, text) in reader.split(b'\n').enumerate() {
            let text = text?;
            if text.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match serde_json::from_slice::<Head>(&text) {
                Ok(h) if h.v == VERSION => index.entries.push(Entry {
                    file: path.clone(),
                    line,
                    kind: h.kind,
                    time: h.time,
                    local: h.local,
                    boot: h.boot,
                    boot_local: h.boot_local,
                    uptime: h.uptime,
                }),
                _ => index.skipped += 1,
            }
        }
    }
    index.entries.sort_by_key(|e| e.time);
    Ok(index)
}

/// Reads the whole record an entry points at.
pub fn read_record(entry: &Entry) -> io::Result<Record> {
    let reader = BufReader::new(fs::File::open(&entry.file)?);
    let text = reader.split(b'\n').nth(entry.line).ok_or(io::ErrorKind::UnexpectedEof)??;
    let record: Record = serde_json::from_slice(&text).map_err(io::Error::other)?;
    if record.v != VERSION || record.time != entry.time {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(record)
}

/// The records of one boot: `entries[range]` of the sorted index.
#[derive(Clone, Debug, PartialEq)]
pub struct Boot {
    pub boot: i64,
    pub boot_local: String,
    pub range: std::ops::Range<usize>,
}

/// Groups entries (oldest first) by boot. A new boot starts where the boot
/// time moves by more than `SAME_BOOT` or the uptime goes back.
pub fn group_boots(entries: &[Entry]) -> Vec<Boot> {
    let mut boots: Vec<Boot> = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let same = i > 0 && {
            let prev = &entries[i - 1];
            same_boot((prev.boot, prev.uptime), (e.boot, e.uptime))
        };
        match boots.last_mut() {
            Some(b) if same => b.range.end = i + 1,
            _ => boots.push(Boot { boot: e.boot, boot_local: e.boot_local.clone(), range: i..i + 1 }),
        }
    }
    boots
}

/// Whether a record (boot time, uptime) follows the one before on the same
/// boot: boot times within `SAME_BOOT` and the uptime not going back.
fn same_boot(prev: (i64, u64), next: (i64, u64)) -> bool {
    (next.0 - prev.0).abs() <= SAME_BOOT && next.1 >= prev.1
}

/// Whether a boot is the one that is running now (boot time `now_boot`).
pub fn is_current(boot: &Boot, now_boot: i64) -> bool {
    (boot.boot - now_boot).abs() <= SAME_BOOT
}

/// The entry to compare with by default: the last record of the latest
/// boot before the current one; failing that, the first record of the
/// current boot. `None` for an empty journal.
pub fn default_selection(boots: &[Boot], now_boot: i64) -> Option<usize> {
    let earlier = boots.iter().rfind(|b| !is_current(b, now_boot) && b.boot < now_boot);
    match earlier {
        Some(b) => Some(b.range.end - 1),
        None => boots.iter().find(|b| is_current(b, now_boot)).or(boots.last()).map(|b| b.range.start),
    }
}

// ---------- one tag across records ----------

/// One record's figures for the curve of a single tag.
#[derive(Clone, Debug, PartialEq)]
pub struct SeriesPoint {
    /// Seconds since 1970 (UTC).
    pub time: i64,
    /// Index into `TagSeries::boots`.
    pub boot: usize,
    /// Paged plus nonpaged pool of the tag; `None` when the tag was not
    /// among the record's `TOP_TAGS`.
    pub value: Option<u64>,
    /// For reference: Memory Compression, nonpaged and paged pool.
    pub compression: Option<u64>,
    pub nonpaged_pool: u64,
    pub paged_pool: u64,
}

/// A boot in a `TagSeries`: where its points start.
#[derive(Clone, Debug, PartialEq)]
pub struct SeriesBoot {
    pub boot_local: String,
    pub first: usize,
}

/// One tag through every record of the journal, oldest first. Only these
/// figures are taken from the records; the window drops it when closed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TagSeries {
    pub tag: Option<Tag>,
    pub points: Vec<SeriesPoint>,
    pub boots: Vec<SeriesBoot>,
    /// Lines that were not a record this version can read.
    pub skipped: usize,
    /// The UTC offset of the newest record, in seconds, for time labels.
    pub offset: i64,
}

impl TagSeries {
    /// Records that held the tag.
    pub fn present(&self) -> usize {
        self.points.iter().filter(|p| p.value.is_some()).count()
    }
}

#[derive(Deserialize)]
struct SeriesLine {
    v: u32,
    time: i64,
    local: String,
    boot: i64,
    boot_local: String,
    uptime: u64,
    paged_pool: u64,
    nonpaged_pool: u64,
    #[serde(default)]
    compression: Option<u64>,
    tags: Vec<PoolTag>,
}

/// Seconds since 1970 of a stored local time (`YYYY-MM-DD HH:MM:SS`), as if
/// it were UTC; minus the record's `time`, that is the UTC offset.
fn local_seconds(local: &str) -> Option<i64> {
    let num = |r: std::ops::Range<usize>| local.get(r)?.parse::<i64>().ok();
    let days = days_from_civil(num(0..4)?, num(5..7)?, num(8..10)?);
    Some(days * 86_400 + num(11..13)? * 3600 + num(14..16)? * 60 + num(17..19)?)
}

/// Reads every record in `dir` and keeps, for `tag`, only the time, the
/// boot and the tag's size (plus the reference figures). Never writes.
pub fn tag_series(dir: &Path, tag: Tag) -> io::Result<TagSeries> {
    let mut lines: Vec<SeriesLine> = Vec::new();
    let mut series = TagSeries { tag: Some(tag), ..TagSeries::default() };
    for (path, _) in journal_files(dir)? {
        let reader = BufReader::new(fs::File::open(&path)?);
        for text in reader.split(b'\n') {
            let text = text?;
            if text.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match serde_json::from_slice::<SeriesLine>(&text) {
                Ok(l) if l.v == VERSION => lines.push(SeriesLine { tags: l.tags.into_iter().filter(|t| t.tag == tag).collect(), ..l }),
                _ => series.skipped += 1,
            }
        }
    }
    lines.sort_by_key(|l| l.time);
    if let Some(last) = lines.last() {
        series.offset = local_seconds(&last.local).map_or(0, |l| l - last.time);
    }
    let mut prev: Option<(i64, u64)> = None;
    for l in lines {
        if !prev.is_some_and(|p| same_boot(p, (l.boot, l.uptime))) {
            series.boots.push(SeriesBoot { boot_local: l.boot_local, first: series.points.len() });
        }
        prev = Some((l.boot, l.uptime));
        series.points.push(SeriesPoint {
            time: l.time,
            boot: series.boots.len() - 1,
            value: l.tags.first().map(PoolTag::total),
            compression: l.compression,
            nonpaged_pool: l.nonpaged_pool,
            paged_pool: l.paged_pool,
        });
    }
    Ok(series)
}

// ---------- comparison ----------

/// One line of a comparison; `None` where the figure is missing on that side
/// (not read, or not among the top ones then).
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub key: String,
    pub then: Option<u64>,
    pub now: Option<u64>,
}

impl Line {
    /// Now minus then, a missing side counting as 0.
    pub fn change(&self) -> i64 {
        self.now.unwrap_or(0) as i64 - self.then.unwrap_or(0) as i64
    }
}

/// Lines with the largest change (either way) first; ties by key.
pub fn sort_by_change(lines: &mut [Line]) {
    lines.sort_by(|a, b| b.change().unsigned_abs().cmp(&a.change().unsigned_abs()).then_with(|| a.key.cmp(&b.key)));
}

/// Which system figure a line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Figure {
    InUse,
    Available,
    Standby,
    Modified,
    Free,
    Compression,
    Commit,
    CommitLimit,
    Total,
    PagedPool,
    PagedResident,
    NonpagedPool,
    KernelInRam,
}

impl Figure {
    pub const SYSTEM: [Figure; 9] = [
        Figure::InUse,
        Figure::Available,
        Figure::Standby,
        Figure::Modified,
        Figure::Free,
        Figure::Compression,
        Figure::Commit,
        Figure::CommitLimit,
        Figure::Total,
    ];
    pub const KERNEL: [Figure; 4] = [Figure::KernelInRam, Figure::NonpagedPool, Figure::PagedResident, Figure::PagedPool];

    pub fn of(self, r: &Record) -> Option<u64> {
        match self {
            Figure::InUse => Some(r.in_use()),
            Figure::Available => Some(r.phys_avail),
            Figure::Standby => r.standby,
            Figure::Modified => r.modified,
            Figure::Free => r.free,
            Figure::Compression => r.compression,
            Figure::Commit => Some(r.commit),
            Figure::CommitLimit => Some(r.commit_limit),
            Figure::Total => Some(r.phys_total),
            Figure::PagedPool => Some(r.paged_pool),
            Figure::PagedResident => r.paged_resident,
            Figure::NonpagedPool => Some(r.nonpaged_pool),
            Figure::KernelInRam => Some(r.kernel_in_ram()),
        }
    }
}

/// System or kernel figures, in the given order.
pub fn figures(then: &Record, now: &Record, which: &[Figure]) -> Vec<(Figure, Option<u64>, Option<u64>)> {
    which.iter().map(|&f| (f, f.of(then), f.of(now))).collect()
}

/// A program in both records' top lists, for private bytes and private
/// working set; largest change of either first.
#[derive(Clone, Debug, PartialEq)]
pub struct ProgramLine {
    pub name: String,
    pub category: Option<Category>,
    pub private: Line,
    pub private_ws: Line,
}

impl ProgramLine {
    fn weight(&self) -> u64 {
        self.private.change().unsigned_abs().max(self.private_ws.change().unsigned_abs())
    }
}

/// The union of both records' programs (by name, ignoring case).
pub fn program_lines(then: &Record, now: &Record) -> Vec<ProgramLine> {
    let mut by_name: HashMap<String, ProgramLine> = HashMap::new();
    for (side, record) in [(0, then), (1, now)] {
        for p in &record.programs {
            let line = by_name.entry(p.name.to_lowercase()).or_insert_with(|| ProgramLine {
                name: p.name.clone(),
                category: category_from_code(&p.category),
                private: Line { key: p.name.clone(), then: None, now: None },
                private_ws: Line { key: p.name.clone(), then: None, now: None },
            });
            let (private, ws) = if side == 0 {
                (&mut line.private.then, &mut line.private_ws.then)
            } else {
                (&mut line.private.now, &mut line.private_ws.now)
            };
            *private = Some(p.private);
            *ws = p.private_ws;
        }
    }
    let mut lines: Vec<ProgramLine> = by_name.into_values().collect();
    lines.sort_by(|a, b| b.weight().cmp(&a.weight()).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    lines
}

/// The union of both records' pool tags (total of paged and nonpaged),
/// largest change first.
pub fn tag_lines(then: &Record, now: &Record) -> Vec<Line> {
    let mut by_tag: HashMap<Tag, Line> = HashMap::new();
    for (side, record) in [(0, then), (1, now)] {
        for t in &record.tags {
            let line = by_tag.entry(t.tag).or_insert_with(|| Line { key: t.tag.to_string(), then: None, now: None });
            *(if side == 0 { &mut line.then } else { &mut line.now }) = Some(t.total());
        }
    }
    let mut lines: Vec<Line> = by_tag.into_values().collect();
    sort_by_change(&mut lines);
    lines
}

/// Where a change in memory in use mainly comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Programs,
    Kernel,
    Other,
}

/// The change in memory in use (now minus then) split into programs'
/// private working sets, kernel pool in RAM, and the rest (file cache,
/// shared and other), with the largest part first.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub in_use: i64,
    pub programs: i64,
    pub kernel: i64,
    pub other: i64,
    pub mainly: Source,
}

pub fn summarize(then: &Record, now: &Record) -> Summary {
    let diff = |a: u64, b: u64| b as i64 - a as i64;
    let in_use = diff(then.in_use(), now.in_use());
    let programs = diff(then.programs_ws, now.programs_ws);
    let kernel = diff(then.kernel_in_ram(), now.kernel_in_ram());
    let other = in_use - programs - kernel;
    let parts = [(Source::Kernel, kernel), (Source::Programs, programs), (Source::Other, other)];
    // The largest part that goes the same way as the total.
    let mainly = parts
        .iter()
        .max_by_key(|(_, v)| (in_use == 0 || v.signum() == in_use.signum(), v.unsigned_abs()))
        .map_or(Source::Other, |p| p.0);
    Summary { in_use, programs, kernel, other, mainly }
}

// ---------- writer ----------

enum Job {
    Write(Box<Record>, Option<Sender<()>>),
    DeleteAll,
}

/// What the writer last did, for the header and the window.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// Records written since memwarden started.
    pub written: usize,
    /// Local time of the last record written.
    pub last: Option<String>,
    /// The last write failed: why.
    pub error: Option<String>,
    /// Result of the last "delete all".
    pub deleted: Option<Result<usize, String>>,
}

struct Shared {
    enabled: AtomicBool,
    /// Write at the next sample (the journal was just turned on).
    start: AtomicBool,
    /// Bumped after every "delete all", so an open window reloads.
    generation: AtomicU64,
    status: Mutex<Status>,
}

/// The journal switch and its writer thread.
pub struct Journal {
    dir: Option<PathBuf>,
    shared: Arc<Shared>,
    tx: Option<Sender<Job>>,
}

impl Journal {
    pub fn start(ctx: egui::Context, enabled: bool) -> Journal {
        Journal::start_in(ctx, enabled, default_dir())
    }

    /// `dir` `None`: the journal cannot be kept.
    pub fn start_in(ctx: egui::Context, enabled: bool, dir: Option<PathBuf>) -> Journal {
        let shared = Arc::new(Shared {
            enabled: AtomicBool::new(enabled && dir.is_some()),
            start: AtomicBool::new(enabled),
            generation: AtomicU64::new(0),
            status: Mutex::new(Status::default()),
        });
        let tx = dir.clone().and_then(|dir| {
            let (tx, rx) = mpsc::channel();
            let shared = shared.clone();
            thread::Builder::new().name("journal".into()).spawn(move || writer(dir, rx, shared, ctx)).ok().map(|_| tx)
        });
        Journal { dir, shared, tx }
    }

    /// Whether the journal can be kept at all (`%LOCALAPPDATA%` exists).
    pub fn available(&self) -> bool {
        self.tx.is_some()
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    pub fn enabled(&self) -> bool {
        self.shared.enabled.load(Ordering::Relaxed)
    }

    /// Turning it on writes a record at the next sample.
    pub fn set_enabled(&self, on: bool) {
        let on = on && self.available();
        if on && !self.enabled() {
            self.shared.start.store(true, Ordering::Relaxed);
        }
        self.shared.enabled.store(on, Ordering::Relaxed);
    }

    pub fn status(&self) -> Status {
        lock(&self.shared.status).clone()
    }

    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Relaxed)
    }

    /// For the sampler thread.
    pub fn feed(&self) -> Feed {
        Feed { shared: self.shared.clone(), tx: self.tx.clone(), last: None }
    }

    /// Deletes every record (asked from the window, after confirmation).
    pub fn delete_all(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Job::DeleteAll);
        }
    }

    /// Writes the exit record when the journal is on, waiting at most
    /// `wait` for it to reach the disk.
    pub fn finish(&mut self, record: Option<&Record>, wait: Duration) {
        let (Some(tx), Some(record)) = (self.tx.take(), record) else { return };
        if !self.enabled() {
            return;
        }
        let (ack, done) = mpsc::channel();
        let record = Box::new(Record { kind: Kind::Exit, ..record.clone() });
        if tx.send(Job::Write(record, Some(ack))).is_ok() {
            let _ = done.recv_timeout(wait);
        }
    }
}

fn lock(status: &Mutex<Status>) -> MutexGuard<'_, Status> {
    status.lock().unwrap_or_else(|e| e.into_inner())
}

fn writer(dir: PathBuf, rx: Receiver<Job>, shared: Arc<Shared>, ctx: egui::Context) {
    for job in rx {
        match job {
            Job::Write(record, ack) => {
                let result = append(&dir, &record);
                let mut s = lock(&shared.status);
                match result {
                    Ok(_) => {
                        s.written += 1;
                        s.last = Some(record.local.clone());
                        s.error = None;
                    }
                    Err(e) => s.error = Some(e.to_string()),
                }
                drop(s);
                if let Some(ack) = ack {
                    let _ = ack.send(());
                }
            }
            Job::DeleteAll => {
                let result = delete_all(&dir).map_err(|e| e.to_string());
                lock(&shared.status).deleted = Some(result);
                shared.generation.fetch_add(1, Ordering::Relaxed);
            }
        }
        ctx.request_repaint();
    }
}

/// The sampler's side: hands a record to the writer when one is due.
pub struct Feed {
    shared: Arc<Shared>,
    tx: Option<Sender<Job>>,
    last: Option<Instant>,
}

impl Feed {
    /// Called with every sample's record.
    pub fn offer(&mut self, record: &Record, now: Instant) {
        let Some(tx) = &self.tx else { return };
        if !self.shared.enabled.load(Ordering::Relaxed) {
            self.last = None;
            return;
        }
        let kind = if self.shared.start.swap(false, Ordering::Relaxed) || self.last.is_none() {
            Kind::Start
        } else if self.last.is_some_and(|last| now.duration_since(last) >= INTERVAL) {
            Kind::Interval
        } else {
            return;
        };
        self.last = Some(now);
        let _ = tx.send(Job::Write(Box::new(Record { kind, ..record.clone() }), None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::Status as Activity;
    use crate::pooltag::TagRow;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("memwarden-journal-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// A record at `local` (UTC offset +8 h) on a boot `uptime` seconds earlier.
    fn record(local: (i64, i64, i64, i64), uptime: u64) -> Record {
        let (y, m, d, h) = local;
        let offset = 8 * 3600;
        let unix = days_from_civil(y, m, d) * 86_400 + h * 3600 - offset;
        let sys = SystemMemory {
            phys_total: 32 << 30,
            phys_avail: 10 << 30,
            commit_total: 30 << 30,
            commit_limit: 40 << 30,
            system_cache: 5 << 30,
            kernel_paged: 2 << 30,
            kernel_nonpaged: 1 << 30,
        };
        Record::build(Stamp { unix, offset }, &sys, None, &[], &[], None, Duration::from_secs(uptime))
    }

    fn app(name: &str, private: u64) -> AppUsage {
        AppUsage {
            name: name.into(),
            category: Category::Application,
            count: 2,
            private,
            working_set: private,
            instances: vec![(4242, 133_000_000_000_000_000)],
            procs: Vec::new(),
            cpu_pct: 0.0,
            status: Activity::Active,
            lowered: false,
            audio: false,
            growth: None,
        }
    }

    #[test]
    fn converts_dates_and_times() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 12, 13), 20_800);
        assert_eq!(civil_from_days(20_800), (2026, 12, 13));
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
        // 2026-12-13 01:30 UTC is 09:30 at +8 h; at −5 h it is still the 12th.
        let unix = days_from_civil(2026, 12, 13) * 86_400 + 5400;
        assert_eq!(local_text(unix, 8 * 3600), "2026-12-13 09:30:00");
        assert_eq!(local_text(unix, -5 * 3600), "2026-12-12 20:30:00");
        assert_eq!(file_day("2026-12-13.jsonl"), Some(20_800));
        for other in ["2026-12-13.json", "2026-13-01.jsonl", "notes.jsonl", "2026-12-1x.jsonl", "x2026-12-13.jsonl"] {
            assert_eq!(file_day(other), None, "{other}");
        }
        let now = Stamp::now();
        assert_eq!(now.offset % 900, 0);
        assert!(now.offset.abs() <= 14 * 3600);
    }

    #[test]
    fn builds_records_without_identifying_details() {
        let sys = SystemMemory {
            phys_total: 32 << 30,
            phys_avail: 12 << 30,
            commit_total: 28 << 30,
            commit_limit: 40 << 30,
            system_cache: 4 << 30,
            kernel_paged: 3 << 30,
            kernel_nonpaged: 2 << 30,
        };
        let lists = PageLists { modified: 300 << 20, standby: 9 << 30, free: 3 << 30, paged_resident: 1 << 30 };
        let mut apps: Vec<AppUsage> = (0..20).map(|i| app(&format!("app{i:02}.exe"), (20 - i) << 20)).collect();
        apps[0].name = r"C:\Users\someone\tool.exe".into();
        let residents = vec![
            Resident { name: "app01.exe".into(), category: Category::Application, count: 1, private_ws: 7 << 20 },
            Resident { name: "Memory Compression".into(), category: Category::System, count: 1, private_ws: 500 << 20 },
        ];
        let rows = (0..25u8)
            .map(|i| TagRow {
                tag: Tag([b'T', b'a', b'g', b'A' + i]),
                paged: u64::from(i) << 20,
                nonpaged: 1 << 20,
                change: 5,
                watched_secs: 60,
                per_hour: Some(7),
                trend: None,
                history: None,
            })
            .collect();
        let pool = PoolTags { paged: 1, nonpaged: 2, tags: 25, watched_secs: 60, rows, ..PoolTags::default() };
        let stamp = Stamp { unix: 1_800_000_000, offset: 8 * 3600 };
        let r = Record::build(stamp, &sys, Some(lists), &apps, &residents, Some(&pool), Duration::from_secs(3600));
        assert_eq!(r.programs.len(), TOP_PROGRAMS);
        assert_eq!(r.programs[0].name, "tool.exe");
        assert_eq!(r.programs[1].private_ws, Some(7 << 20));
        assert_eq!(r.programs[2].private_ws, None);
        assert_eq!(r.tags.len(), TOP_TAGS);
        assert_eq!(r.tags[0].tag, Tag(*b"TagY"));
        assert_eq!(r.compression, Some(500 << 20));
        assert_eq!(r.programs_ws, 507 << 20);
        assert_eq!(r.boot, 1_800_000_000 - 3600);
        assert_eq!(r.kernel_in_ram(), 3 << 30);
        assert_eq!(r.in_use(), 20 << 30);

        let json = serde_json::to_string(&r).unwrap();
        // Only these keys, and nothing that identifies a process or a user.
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let keys: Vec<&str> = value.as_object().unwrap().keys().map(String::as_str).collect();
        let allowed = [
            "v", "kind", "time", "local", "boot", "boot_local", "uptime", "phys_total", "phys_avail", "commit",
            "commit_limit", "paged_pool", "paged_resident", "nonpaged_pool", "standby", "modified", "free",
            "compression", "programs_ws", "programs", "tags",
        ];
        assert!(keys.iter().all(|k| allowed.contains(k)), "{keys:?}");
        let program_keys: Vec<&str> = value["programs"][0].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(program_keys.len(), 4, "{program_keys:?}");
        let tag_keys: Vec<&str> = value["tags"][0].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(tag_keys.len(), 3, "{tag_keys:?}");
        for banned in ["4242", "pid", "someone", "Users", "per_hour", "change"] {
            assert!(!json.contains(banned), "{banned} in {json}");
        }
        assert!(json.len() < 3000, "{} bytes", json.len());

        let back: Record = serde_json::from_str(&json).unwrap();
        assert_eq!(back, r);
    }

    /// A record line as M11 wrote it (format version 1, before M13). The
    /// pool rows now carry a trend and a history in memory; neither may
    /// reach the file.
    const M11_LINE: &str = concat!(
        r#"{"v":1,"kind":"interval","time":1800000000,"local":"2027-01-15 16:00:00","boot":1799996400,"#,
        r#""boot_local":"2027-01-15 15:00:00","uptime":3600,"phys_total":34359738368,"phys_avail":12884901888,"#,
        r#""commit":30064771072,"commit_limit":42949672960,"paged_pool":3221225472,"paged_resident":1073741824,"#,
        r#""nonpaged_pool":2147483648,"standby":9663676416,"modified":314572800,"free":3221225472,"#,
        r#""compression":524288000,"programs_ws":531628032,"#,
        r#""programs":[{"name":"app.exe","category":"application","private":9437184,"private_ws":7340032}],"#,
        r#""tags":[{"tag":"GWGD","paged":0,"nonpaged":150994944},{"tag":"smNp","paged":41943040,"nonpaged":0}]}"#
    );

    fn golden_record(pool: &PoolTags) -> Record {
        let sys = SystemMemory {
            phys_total: 32 << 30,
            phys_avail: 12 << 30,
            commit_total: 28 << 30,
            commit_limit: 40 << 30,
            system_cache: 4 << 30,
            kernel_paged: 3 << 30,
            kernel_nonpaged: 2 << 30,
        };
        let lists = PageLists { modified: 300 << 20, standby: 9 << 30, free: 3 << 30, paged_resident: 1 << 30 };
        let residents = vec![
            Resident { name: "app.exe".into(), category: Category::Application, count: 1, private_ws: 7 << 20 },
            Resident { name: "Memory Compression".into(), category: Category::System, count: 1, private_ws: 500 << 20 },
        ];
        let stamp = Stamp { unix: 1_800_000_000, offset: 8 * 3600 };
        Record::build(stamp, &sys, Some(lists), &[app("app.exe", 9 << 20)], &residents, Some(pool), Duration::from_secs(3600))
    }

    #[test]
    fn record_line_is_unchanged() {
        use crate::pooltag::{Trend, TrendInfo};
        let row = |t: &[u8; 4], paged: u64, nonpaged: u64| TagRow {
            tag: Tag(*t),
            paged,
            nonpaged,
            change: 5,
            watched_secs: 60,
            per_hour: Some(7),
            trend: Some(TrendInfo { trend: Trend::Rising, rise: 3 << 20, span_secs: 86_000 }),
            history: Some(vec![1024u32; 288].into()),
        };
        let pool = PoolTags {
            paged: 1,
            nonpaged: 2,
            tags: 2,
            watched_secs: 60,
            rows: vec![row(b"smNp", 40 << 20, 0), row(b"GWGD", 0, 144 << 20)],
            history_points: 288,
            history_tags: 2,
            rising: 2,
        };
        let line = serde_json::to_string(&golden_record(&pool)).unwrap();
        assert_eq!(line, M11_LINE);
    }

    #[test]
    fn reads_one_tag_across_days_and_boots() {
        let dir = temp_dir("series");
        let t = |tag: &[u8; 4], paged: u64, nonpaged: u64| PoolTag { tag: Tag(*tag), paged, nonpaged };
        let mut records = [
            // Boot A: 12-13 08:00, two records.
            record((2026, 12, 13, 21), 13 * 3600),
            record((2026, 12, 13, 22), 14 * 3600),
            // Same boot, next day (file 12-14): smNp not among the top tags.
            record((2026, 12, 14, 1), 17 * 3600),
            // Boot B: 12-14 07:00.
            record((2026, 12, 14, 8), 3600),
        ];
        records[0].tags = vec![t(b"GWGD", 0, 900 << 20), t(b"smNp", 30 << 20, 4 << 20)];
        records[1].tags = vec![t(b"smNp", 40 << 20, 4 << 20)];
        records[2].tags = vec![t(b"GWGD", 0, 950 << 20)];
        records[3].tags = vec![t(b"smNp", 20 << 20, 1 << 20)];
        records[3].compression = Some(3 << 30);
        // Written out of order; the reader sorts by time.
        for r in [&records[1], &records[0], &records[2], &records[3]] {
            append(&dir, r).unwrap();
        }
        // A bad line and one of another version are counted, not read.
        let mut f = OpenOptions::new().append(true).open(dir.join("2026-12-14.jsonl")).unwrap();
        writeln!(f, "garbage").unwrap();
        let newer = serde_json::to_string(&records[3]).unwrap().replacen("\"v\":1", "\"v\":9", 1);
        writeln!(f, "{newer}").unwrap();
        drop(f);
        let before: Vec<(PathBuf, Vec<u8>)> =
            journal_files(&dir).unwrap().into_iter().map(|(p, _)| (p.clone(), fs::read(p).unwrap())).collect();

        let s = tag_series(&dir, Tag(*b"smNp")).unwrap();
        assert_eq!(s.skipped, 2);
        assert_eq!(s.offset, 8 * 3600);
        let values: Vec<Option<u64>> = s.points.iter().map(|p| p.value).collect();
        assert_eq!(values, [Some(34 << 20), Some(44 << 20), None, Some(21 << 20)]);
        assert_eq!(s.points.iter().map(|p| p.boot).collect::<Vec<_>>(), [0, 0, 0, 1]);
        assert_eq!(s.boots.len(), 2);
        assert_eq!(s.boots[1], SeriesBoot { boot_local: "2026-12-14 07:00:00".into(), first: 3 });
        assert_eq!(s.points[3].compression, Some(3 << 30));
        assert_eq!(s.points[0].nonpaged_pool, 1 << 30);
        assert_eq!(s.present(), 3);
        // Nothing was written.
        for (path, bytes) in before {
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
        // A tag that never appears: points, all gaps.
        assert_eq!(tag_series(&dir, Tag(*b"None")).unwrap().present(), 0);
        fs::remove_dir_all(&dir).unwrap();
        // A missing folder is an empty series.
        assert!(tag_series(&dir, Tag(*b"smNp")).unwrap().points.is_empty());
    }

    #[test]
    fn appends_lines_and_deletes_old_files() {
        let dir = temp_dir("append");
        fs::create_dir_all(&dir).unwrap();
        // Files of 30 or more days ago go; the 29th day back stays, other names are never touched.
        for name in ["2026-11-13.jsonl", "2026-11-14.jsonl", "2026-10-01.jsonl", "notes.txt", "2020-01-01.jsonl.bak"] {
            fs::write(dir.join(name), "{}\n").unwrap();
        }
        // A line cut short by a crash.
        fs::write(dir.join("2026-12-13.jsonl"), "{\"v\":1,\"kin").unwrap();
        let r = record((2026, 12, 13, 10), 600);
        assert_eq!(append(&dir, &r).unwrap(), 2);
        assert_eq!(append(&dir, &Record { time: r.time + 300, ..r.clone() }).unwrap(), 0);
        let mut left: Vec<String> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["2020-01-01.jsonl.bak", "2026-11-14.jsonl", "2026-12-13.jsonl", "notes.txt"]);

        let index = load_index(&dir).unwrap();
        // The cut line and "{}" (no fields) are skipped and counted.
        assert_eq!(index.skipped, 2);
        assert_eq!(index.entries.len(), 2);
        assert_eq!(index.entries[0].line, 1);
        assert_eq!(read_record(&index.entries[0]).unwrap(), r);
        assert_eq!(read_record(&index.entries[1]).unwrap().time, r.time + 300);

        assert_eq!(delete_all(&dir).unwrap(), 2);
        assert!(dir.join("notes.txt").exists(), "only .jsonl files are deleted");
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(delete_all(&dir).unwrap(), 0);
        assert!(load_index(&dir).unwrap().entries.is_empty());
    }

    #[test]
    fn skips_bad_lines_and_other_versions() {
        let dir = temp_dir("bad");
        fs::create_dir_all(&dir).unwrap();
        let good = serde_json::to_string(&record((2026, 12, 12, 9), 100)).unwrap();
        let newer = good.replacen("\"v\":1", "\"v\":2", 1);
        let text = format!("{good}\nnot json\n\n{newer}\n{{\"v\":1}}\n{good}\n");
        fs::write(dir.join("2026-12-12.jsonl"), text).unwrap();
        let index = load_index(&dir).unwrap();
        assert_eq!(index.entries.len(), 2);
        assert_eq!(index.skipped, 3);
        assert_eq!(index.entries[1].line, 5);
        fs::remove_dir_all(&dir).unwrap();
    }

    fn entries(records: &[Record]) -> Vec<Entry> {
        records
            .iter()
            .enumerate()
            .map(|(i, r)| Entry {
                file: PathBuf::new(),
                line: i,
                kind: r.kind,
                time: r.time,
                local: r.local.clone(),
                boot: r.boot,
                boot_local: r.boot_local.clone(),
                uptime: r.uptime,
            })
            .collect()
    }

    #[test]
    fn groups_by_boot_and_picks_the_last_record_of_the_previous_boot() {
        let mut records = vec![
            // Boot A: 12-11 08:00.
            record((2026, 12, 11, 9), 3600),
            record((2026, 12, 11, 10), 7200),
            // Boot B: 12-12 08:00; the clock moved by 30 s in between.
            record((2026, 12, 12, 9), 3600),
            record((2026, 12, 12, 23), 54_000 - 30),
            // Boot C (now): 12-13 08:00, after a forced restart.
            record((2026, 12, 13, 9), 3600),
        ];
        records[3].boot += 30;
        // A boot only 60 s after the last one, still found by the uptime going back.
        let mut quick = record((2026, 12, 13, 10), 30);
        quick.boot = records[4].boot + 60;
        let e = entries(&records);
        let boots = group_boots(&e);
        assert_eq!(boots.iter().map(|b| b.range.clone()).collect::<Vec<_>>(), [0..2, 2..4, 4..5]);
        assert_eq!(boots[1].boot_local, "2026-12-12 08:00:00");
        let now_boot = records[4].boot + 20;
        assert!(is_current(&boots[2], now_boot));
        assert_eq!(default_selection(&boots, now_boot), Some(3));
        // Without an earlier boot: the first record of this one.
        assert_eq!(default_selection(&boots[2..], now_boot), Some(4));
        assert_eq!(default_selection(&[], now_boot), None);

        let mut with_quick = records.clone();
        with_quick.push(quick);
        assert_eq!(group_boots(&entries(&with_quick)).len(), 4);
    }

    #[test]
    fn compares_and_sorts_by_change() {
        let mut then = record((2026, 12, 12, 23), 50_000);
        let mut now = record((2026, 12, 13, 12), 14_000);
        then.paged_pool = 3200 << 20;
        then.nonpaged_pool = 2600 << 20;
        now.paged_pool = 1300 << 20;
        now.nonpaged_pool = 1300 << 20;
        then.phys_avail = now.phys_avail - (3600 << 20);
        then.programs_ws = 9000 << 20;
        now.programs_ws = 8800 << 20;
        let p = |name: &str, private: u64| Program { name: name.into(), category: "browser".into(), private, private_ws: Some(private / 2) };
        then.programs = vec![p("chrome.exe", 3000 << 20), p("Teams.exe", 900 << 20), p("old.exe", 100 << 20)];
        now.programs = vec![p("chrome.exe", 2000 << 20), p("teams.exe", 950 << 20), p("new.exe", 400 << 20)];
        let t = |tag: &[u8; 4], mb: u64| PoolTag { tag: Tag(*tag), paged: 0, nonpaged: mb << 20 };
        then.tags = vec![t(b"GWGD", 900), t(b"MmSt", 300)];
        now.tags = vec![t(b"GWGD", 144), t(b"MmSt", 310), t(b"Vi54", 50)];

        let lines = program_lines(&then, &now);
        let names: Vec<&str> = lines.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["chrome.exe", "new.exe", "old.exe", "Teams.exe"]);
        assert_eq!(lines[0].private.change(), -(1000 << 20));
        assert_eq!(lines[1].private.then, None);
        assert_eq!(lines[3].private.change(), 50 << 20);
        assert_eq!(lines[3].category, Some(Category::Browser));

        let tags = tag_lines(&then, &now);
        assert_eq!(tags.iter().map(|l| l.key.as_str()).collect::<Vec<_>>(), ["GWGD", "Vi54", "MmSt"]);

        let s = summarize(&then, &now);
        assert_eq!(s.in_use, -(3600 << 20));
        assert_eq!(s.kernel, -(3200 << 20));
        assert_eq!(s.programs, -(200 << 20));
        assert_eq!(s.other, -(200 << 20));
        assert_eq!(s.mainly, Source::Kernel);

        let sys = figures(&then, &now, &Figure::KERNEL);
        assert_eq!(sys[0], (Figure::KernelInRam, Some(5800 << 20), Some(2600 << 20)));
        assert_eq!(sys[2].1, None, "resident paged pool not read");
    }

    #[test]
    fn feed_writes_at_start_then_every_interval() {
        let ctx = egui::Context::default();
        let dir = temp_dir("feed");
        let mut journal = Journal::start_in(ctx, false, Some(dir.clone()));
        assert_eq!(journal.dir(), Some(dir.as_path()));
        let mut feed = journal.feed();
        let r = record((2026, 12, 13, 10), 600);
        let t0 = Instant::now();
        feed.offer(&r, t0); // off: nothing
        journal.set_enabled(true);
        feed.offer(&r, t0); // start
        feed.offer(&r, t0 + Duration::from_secs(60)); // too soon
        feed.offer(&r, t0 + INTERVAL); // interval
        journal.finish(Some(&r), Duration::from_secs(5)); // exit
        let index = load_index(&dir).unwrap();
        let kinds: Vec<Kind> = index.entries.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [Kind::Start, Kind::Interval, Kind::Exit]);
        assert_eq!(journal.status().written, 3);
        fs::remove_dir_all(&dir).unwrap();
    }
}
