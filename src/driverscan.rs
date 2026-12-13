//! Finds the drivers that probably own pool tags (read-only).
//!
//! Runs only when the user asks, on its own thread, one scan at a time. It
//! reads every `.sys` file directly in `%SystemRoot%\System32\drivers` (not
//! subfolders) and looks for the four tag bytes in the file, the way
//! `findstr /m /l` is used for this in Microsoft's documentation. A driver
//! that allocates with a tag usually carries it as an immediate value in its
//! code, but the same bytes can also turn up by chance, and drivers can share
//! tags, so the interface calls these "possible sources".
//!
//! For files that contain a tag, the version resource's company name and
//! description are read with `GetFileVersionInfoW`, which maps the file as
//! data. Nothing is loaded, unloaded, started or changed; the result stays in
//! memory and is dropped with the window.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::core::{HSTRING, PCWSTR};

use crate::pooltag::Tag;

/// Files listed per tag; more are only counted.
pub const MAX_SOURCES: usize = 3;
const CHUNK: usize = 1024 * 1024;

static SCANNING: AtomicBool = AtomicBool::new(false);

/// A driver file that contains a tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub file: String,
    /// From the version resource; `None` when the file has none.
    pub company: Option<String>,
    pub description: Option<String>,
}

impl Source {
    fn microsoft(&self) -> bool {
        self.company.as_deref().is_some_and(|c| c.to_ascii_lowercase().contains("microsoft"))
    }
}

/// The files one tag was found in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// Up to `MAX_SOURCES`, other companies before Microsoft, then by name.
    pub sources: Vec<Source>,
    /// All files that contain the tag.
    pub count: usize,
    /// Every file that contains it is Microsoft's: a part of Windows.
    pub windows: bool,
}

/// What one scan found. Tags in no file have an empty `Found`.
#[derive(Debug, Default)]
pub struct DriverScan {
    pub found: HashMap<Tag, Found>,
    /// `.sys` files read, and those that could not be read.
    pub files: usize,
    pub unreadable: usize,
    pub elapsed: Duration,
}

impl DriverScan {
    pub fn get(&self, tag: &Tag) -> Option<&Found> {
        self.found.get(tag)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanError {
    /// Another scan is running.
    Busy,
    /// The drivers folder could not be listed.
    Folder(String),
    /// The scan thread ended without a result.
    Failed,
}

/// Files done and to do, updated by the scan thread.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicUsize,
    pub total: AtomicUsize,
}

impl Progress {
    pub fn counts(&self) -> (usize, usize) {
        (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }
}

/// A scan in progress.
pub struct Running {
    pub progress: Arc<Progress>,
    rx: Receiver<Result<DriverScan, ScanError>>,
}

impl Running {
    /// The result once the scan thread is done.
    pub fn poll(&self) -> Option<Result<DriverScan, ScanError>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(ScanError::Failed)),
        }
    }
}

/// `%SystemRoot%\System32\drivers`.
pub fn drivers_dir() -> Option<PathBuf> {
    let mut buf = [0u16; 512];
    let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    (len > 0 && len < buf.len()).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])).join("drivers"))
}

/// Starts a scan for `tags` on its own thread. Call only when the user asks.
pub fn start(ctx: egui::Context, tags: Vec<Tag>) -> Result<Running, ScanError> {
    let dir = drivers_dir().ok_or_else(|| ScanError::Folder(String::new()))?;
    if SCANNING.swap(true, Ordering::AcqRel) {
        return Err(ScanError::Busy);
    }
    let progress = Arc::new(Progress::default());
    let (tx, rx) = mpsc::channel();
    let p = progress.clone();
    let spawned = std::thread::Builder::new().name("driverscan".into()).spawn(move || {
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                SCANNING.store(false, Ordering::Release);
            }
        }
        let _done = Done;
        let result = scan_dir(&dir, &tags, &p).map_err(|e| ScanError::Folder(e.to_string()));
        // The window may have been closed meanwhile; the result is then dropped.
        let _ = tx.send(result);
        ctx.request_repaint();
    });
    if spawned.is_err() {
        SCANNING.store(false, Ordering::Release);
        return Err(ScanError::Failed);
    }
    Ok(Running { progress, rx })
}

/// Reads every `.sys` file directly in `dir` and finds which of `tags` each
/// contains. Files that cannot be read are counted and skipped.
pub fn scan_dir(dir: &Path, tags: &[Tag], progress: &Progress) -> io::Result<DriverScan> {
    let started = Instant::now();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("sys")))
        .collect();
    files.sort();
    progress.total.store(files.len(), Ordering::Relaxed);
    let matcher = Matcher::new(tags);
    let mut hits: Vec<Vec<Source>> = vec![Vec::new(); tags.len()];
    let mut unreadable = 0;
    for path in &files {
        match File::open(path).and_then(|f| matcher.find(f)) {
            Ok(found) if found.iter().any(|&h| h) => {
                let (company, description) = version_strings(path);
                let source = Source {
                    file: path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                    company,
                    description,
                };
                for (i, _) in found.iter().enumerate().filter(|(_, h)| **h) {
                    hits[i].push(source.clone());
                }
            }
            Ok(_) => {}
            Err(_) => unreadable += 1,
        }
        progress.done.fetch_add(1, Ordering::Relaxed);
    }
    let found = tags.iter().zip(hits).map(|(&tag, sources)| (tag, summarize(sources))).collect();
    Ok(DriverScan { found, files: files.len(), unreadable, elapsed: started.elapsed() })
}

/// Keeps the first `MAX_SOURCES` of the files a tag was found in, other
/// companies first (more likely to be the one worth acting on), then by name.
fn summarize(mut sources: Vec<Source>) -> Found {
    let count = sources.len();
    let windows = count > 0 && sources.iter().all(Source::microsoft);
    sources.sort_by(|a, b| a.microsoft().cmp(&b.microsoft()).then_with(|| a.file.to_lowercase().cmp(&b.file.to_lowercase())));
    sources.truncate(MAX_SOURCES);
    Found { sources, count, windows }
}

/// Looks for several four-byte tags in one pass.
struct Matcher {
    words: Vec<[u8; 4]>,
    /// Whether any tag starts with these two bytes; most positions stop here.
    starts: Vec<bool>,
}

impl Matcher {
    fn new(tags: &[Tag]) -> Matcher {
        let mut starts = vec![false; 1 << 16];
        for t in tags {
            starts[usize::from(u16::from_le_bytes([t.0[0], t.0[1]]))] = true;
        }
        Matcher { words: tags.iter().map(|t| t.0).collect(), starts }
    }

    /// Which tags occur in `reader`, by index.
    fn find(&self, mut reader: impl Read) -> io::Result<Vec<bool>> {
        let mut hit = vec![false; self.words.len()];
        // The last three bytes of a chunk are kept, so a tag that spans two
        // chunks is still found.
        let mut buf = vec![0u8; CHUNK + 3];
        let mut kept = 0;
        loop {
            let n = reader.read(&mut buf[kept..])?;
            if n == 0 {
                return Ok(hit);
            }
            let len = kept + n;
            for w in buf[..len].windows(4) {
                if self.starts[usize::from(u16::from_le_bytes([w[0], w[1]]))] {
                    for (i, word) in self.words.iter().enumerate() {
                        if w == word {
                            hit[i] = true;
                        }
                    }
                }
            }
            kept = len.min(3);
            buf.copy_within(len - kept..len, 0);
        }
    }
}

/// Company name and file description from the version resource.
fn version_strings(path: &Path) -> (Option<String>, Option<String>) {
    let name = HSTRING::from(path.as_os_str());
    let size = unsafe { GetFileVersionInfoSizeW(&name, None) };
    if size == 0 {
        return (None, None);
    }
    let mut data = vec![0u8; size as usize];
    if unsafe { GetFileVersionInfoW(&name, None, size, data.as_mut_ptr().cast()) }.is_err() {
        return (None, None);
    }
    // The resource's own language and code pages first, then the usual ones.
    let mut pages: Vec<(u16, u16)> = translations(&data);
    pages.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)]);
    let read = |field: &str| {
        pages.iter().find_map(|&(lang, cp)| query_string(&data, &format!("\\StringFileInfo\\{lang:04X}{cp:04X}\\{field}")))
    };
    (read("CompanyName"), read("FileDescription"))
}

fn query(data: &[u8], sub: &str) -> Option<(*const u8, usize)> {
    let sub = HSTRING::from(sub);
    let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut len = 0u32;
    let ok = unsafe { VerQueryValueW(data.as_ptr().cast(), PCWSTR(sub.as_ptr()), &mut ptr, &mut len) }.as_bool();
    (ok && !ptr.is_null() && len > 0).then_some((ptr.cast_const().cast(), len as usize))
}

fn translations(data: &[u8]) -> Vec<(u16, u16)> {
    let Some((ptr, len)) = query(data, "\\VarFileInfo\\Translation") else { return Vec::new() };
    // `len` is in bytes here: pairs of u16 (language, code page).
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| (u16::from_le_bytes([c[0], c[1]]), u16::from_le_bytes([c[2], c[3]])))
        .collect()
}

fn query_string(data: &[u8], sub: &str) -> Option<String> {
    let (ptr, len) = query(data, sub)?;
    // `len` is in characters for strings; the pointer is inside `data`.
    let chars = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), len) };
    let text = String::from_utf16_lossy(chars);
    let text = text.trim_end_matches('\0').trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(s: &str) -> Tag {
        Tag(s.as_bytes().try_into().unwrap())
    }

    /// A fresh folder under the system temp folder, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let dir = std::env::temp_dir().join(format!("memwarden-test-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn file(&self, name: &str, contents: &[u8]) {
            std::fs::write(self.0.join(name), contents).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn finds_tags_across_chunk_boundaries() {
        let m = Matcher::new(&[tag("GWGD"), tag("Ntf "), tag("ZZZZ")]);
        let mut data = vec![0u8; CHUNK * 2 + 10];
        data[CHUNK - 2..CHUNK + 2].copy_from_slice(b"GWGD"); // spans the first boundary
        data[CHUNK * 2 + 6..CHUNK * 2 + 10].copy_from_slice(b"Ntf "); // at the very end
        assert_eq!(m.find(&data[..]).unwrap(), [true, true, false]);
        // A reader that returns a few bytes at a time finds the same.
        struct Trickle<'a>(&'a [u8]);
        impl Read for Trickle<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = self.0.len().min(buf.len()).min(3);
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        assert_eq!(m.find(Trickle(b"xxGWxGDNtf ZZZ")).unwrap(), [false, true, false]);
        assert_eq!(m.find(&b""[..]).unwrap(), [false, false, false]);
    }

    #[test]
    fn scans_fake_drivers() {
        let dir = TempDir::new("driverscan");
        // TAG1 is in five files, TAG2 in one, TAG3 in none.
        for name in ["a.sys", "B.SYS", "c.sys", "d.sys", "e.sys"] {
            dir.file(name, b"MZ....TAG1....");
        }
        dir.file("only.sys", b"MZ..TAG2..TAG1");
        // Not .sys, and a subfolder: neither is read.
        dir.file("notes.txt", b"TAG3");
        std::fs::create_dir(dir.0.join("sub.sys")).unwrap();
        dir.file("sub.sys/inner.sys", b"TAG3");

        let progress = Progress::default();
        let tags = [tag("TAG1"), tag("TAG2"), tag("TAG3")];
        let scan = scan_dir(&dir.0, &tags, &progress).unwrap();
        assert_eq!(scan.files, 6);
        assert_eq!(scan.unreadable, 0);
        assert_eq!(progress.counts(), (6, 6));

        let one = scan.get(&tag("TAG1")).unwrap();
        assert_eq!(one.count, 6);
        assert_eq!(one.sources.len(), MAX_SOURCES);
        let names: Vec<&str> = one.sources.iter().map(|s| s.file.as_str()).collect();
        assert_eq!(names, ["a.sys", "B.SYS", "c.sys"]);
        // No version resource: no company or description, and not called Windows.
        assert_eq!(one.sources[0].company, None);
        assert_eq!(one.sources[0].description, None);
        assert!(!one.windows);

        let two = scan.get(&tag("TAG2")).unwrap();
        assert_eq!(two.count, 1);
        assert_eq!(two.sources[0].file, "only.sys");

        assert_eq!(scan.get(&tag("TAG3")), Some(&Found::default()));
    }

    #[test]
    fn missing_folder_is_an_error() {
        let progress = Progress::default();
        assert!(scan_dir(Path::new("Z:\\memwarden-no-such-folder"), &[tag("TAG1")], &progress).is_err());
    }

    #[test]
    fn windows_only_when_every_file_is_microsoft() {
        let s = |file: &str, company: Option<&str>| Source {
            file: file.into(),
            company: company.map(Into::into),
            description: None,
        };
        let found = summarize(vec![s("ntfs.sys", Some("Microsoft Corporation")), s("x.sys", Some("Microsoft"))]);
        assert!(found.windows);
        let found = summarize(vec![
            s("a.sys", Some("Microsoft Corporation")),
            s("b.sys", Some("Microsoft Corporation")),
            s("z.sys", Some("GlassWire")),
            s("y.sys", None),
        ]);
        assert!(!found.windows);
        assert_eq!(found.count, 4);
        // Other companies (and unknown ones) before Microsoft's.
        let names: Vec<&str> = found.sources.iter().map(|s| s.file.as_str()).collect();
        assert_eq!(names, ["y.sys", "z.sys", "a.sys"]);
        assert!(!summarize(Vec::new()).windows);
    }

    #[test]
    fn reads_version_strings_of_a_windows_driver() {
        let ntfs = drivers_dir().unwrap().join("ntfs.sys");
        let (company, description) = version_strings(&ntfs);
        assert!(company.unwrap().contains("Microsoft"));
        assert!(description.is_some());
    }

    /// Scans the real drivers folder for two tags and prints the result and time.
    /// `cargo test driverscan_on -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn driverscan_on_this_machine() {
        let tags = [tag("GWGD"), tag("GVM_"), tag("Ntf "), tag("MmSt")];
        let progress = Progress::default();
        let scan = scan_dir(&drivers_dir().unwrap(), &tags, &progress).unwrap();
        println!("{} files ({} unreadable) in {:.2?}", scan.files, scan.unreadable, scan.elapsed);
        for t in &tags {
            println!("{t}: {:?}", scan.get(t));
        }
    }
}
