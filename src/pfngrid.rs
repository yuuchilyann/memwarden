//! Pure logic of the physical page map: what each page is counted as, the
//! streaming aggregation of PFN batches into a 64 x 64 grid (nothing per page
//! is kept), matching the owner keys of private pages to processes, grouping
//! them into programs, and the fixed color scale of the program view.

use std::collections::HashMap;

use crate::pfnlayout::{
    FrameInfo, LIST_5, LIST_FREE, LIST_STANDBY, LIST_ZERO, PRIVSOURCE_TYPE_PROCESS, PfnRange, PrivSource,
    USE_FILE, USE_METAFILE, USE_PAGEFILE_MAPPED, USE_PROCESS_PRIVATE, decode_frame, holes, key_forms,
};

pub const SIDE: usize = 64;
pub const CELLS: usize = SIDE * SIDE;
/// Below this share of private pages matched to a process, owners are not
/// shown at all rather than drawn partly wrong.
pub const MIN_COVERAGE: f64 = 0.9;
/// Lower bounds of program-view color steps 2..=5, as a share of a cell's
/// RAM. Fixed, so the same color means the same share for every program.
pub const SHARE_STEPS: [f64; 4] = [0.01, 0.03, 0.10, 0.30];

/// What a page is counted as on the map, in drawing order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Usage {
    /// Process-private page (active, modified or in transition).
    Private,
    /// Mapped files and shareable memory in use.
    FileShared,
    /// Page tables, pools, driver-locked pages, kernel stacks and other system uses.
    Kernel,
    /// Standby list (cache), whatever its use.
    Standby,
    /// Zero and free lists.
    Free,
    /// Page list 5. Not bad memory (see `pfnlayout::LIST_5`).
    List5,
    /// RAM whose page information was not read: before a scan, or a failed batch.
    NotRead,
    /// No RAM at this physical address.
    Hole,
}

impl Usage {
    pub const COUNT: usize = 8;
    pub const ALL: [Usage; Usage::COUNT] = [
        Usage::Private,
        Usage::FileShared,
        Usage::Kernel,
        Usage::Standby,
        Usage::Free,
        Usage::List5,
        Usage::NotRead,
        Usage::Hole,
    ];

    pub fn index(self) -> usize {
        self as usize
    }
}

pub fn classify(f: FrameInfo) -> Usage {
    match f.list {
        LIST_ZERO | LIST_FREE => Usage::Free,
        LIST_5 => Usage::List5,
        LIST_STANDBY => Usage::Standby,
        _ => match f.use_desc {
            USE_PROCESS_PRIVATE => Usage::Private,
            USE_FILE | USE_METAFILE | USE_PAGEFILE_MAPPED => Usage::FileShared,
            _ => Usage::Kernel,
        },
    }
}

/// Private pages of one owner key and how many runs of physically
/// consecutive pages they form.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyStat {
    pub pages: u64,
    pub runs: u64,
    last: u64,
}

impl KeyStat {
    fn add(&mut self, pfn: u64) {
        if self.pages == 0 || pfn != self.last + 1 {
            self.runs += 1;
        }
        self.last = pfn;
        self.pages += 1;
    }
}

/// Folds PFN batches into the grid as they arrive.
pub struct Accumulator {
    span: u64,
    end_pfn: u64,
    usage: Vec<[u32; Usage::COUNT]>,
    /// Per cell: (key index, private pages).
    owners: Vec<Vec<(u32, u32)>>,
    key_index: HashMap<u64, u32>,
    keys: Vec<(u64, KeyStat)>,
    /// Owner counts of the cell being filled, flushed when pages move on.
    cur_cell: usize,
    cur: HashMap<u32, u32>,
    pub pages_read: u64,
    /// Entries whose returned frame number differed from the one asked for;
    /// counted as not read.
    pub mismatched: u64,
    /// Pages counted as kernel, by `MMPFNUSE_*` value.
    kernel_uses: [u64; 16],
}

impl Accumulator {
    /// A grid over physical pages `[0, end_pfn)`, at most `CELLS` cells.
    pub fn new(end_pfn: u64) -> Self {
        let span = end_pfn.div_ceil(CELLS as u64).max(1);
        let n = end_pfn.div_ceil(span) as usize;
        Accumulator {
            span,
            end_pfn,
            usage: vec![[0; Usage::COUNT]; n],
            owners: vec![Vec::new(); n],
            key_index: HashMap::new(),
            keys: Vec::new(),
            cur_cell: 0,
            cur: HashMap::new(),
            pages_read: 0,
            mismatched: 0,
            kernel_uses: [0; 16],
        }
    }

    /// Grid for `ranges`, with the address holes between them already filled in.
    pub fn for_ranges(ranges: &[PfnRange]) -> Self {
        let end = ranges.iter().map(|r| r.base + r.count).max().unwrap_or(0);
        let mut acc = Accumulator::new(end);
        for h in holes(ranges) {
            acc.add_span(h.base, h.count, Usage::Hole);
        }
        acc
    }

    /// The outline shown before a scan: RAM not read yet, and the holes.
    pub fn outline(ranges: &[PfnRange]) -> PfnMap {
        let mut acc = Accumulator::for_ranges(ranges);
        for r in ranges {
            acc.add_span(r.base, r.count, Usage::NotRead);
        }
        acc.finish(&Resolution::default(), &HashMap::new())
    }

    /// Counts `count` pages from `base` as `usage` (holes, unread RAM).
    pub fn add_span(&mut self, base: u64, count: u64, usage: Usage) {
        let end = base.saturating_add(count).min(self.end_pfn);
        let mut p = base;
        while p < end {
            let cell = (p / self.span) as usize;
            let cell_end = ((cell as u64 + 1) * self.span).min(end);
            self.usage[cell][usage.index()] += (cell_end - p) as u32;
            p = cell_end;
        }
    }

    /// One entry of a PFN reply: the page asked for, the frame number the
    /// kernel returned with it, and its `u1` bitfield.
    pub fn add_page(&mut self, asked: u64, returned: u64, u1: u64) {
        if asked >= self.end_pfn {
            return;
        }
        let cell = (asked / self.span) as usize;
        if returned != asked {
            self.mismatched += 1;
            self.usage[cell][Usage::NotRead.index()] += 1;
            return;
        }
        self.pages_read += 1;
        let frame = decode_frame(u1);
        let usage = classify(frame);
        self.usage[cell][usage.index()] += 1;
        if usage == Usage::Kernel {
            self.kernel_uses[usize::from(frame.use_desc)] += 1;
        }
        if usage == Usage::Private {
            let next = self.keys.len() as u32;
            let idx = *self.key_index.entry(frame.key).or_insert(next);
            if idx == next {
                self.keys.push((frame.key, KeyStat::default()));
            }
            self.keys[idx as usize].1.add(asked);
            if cell != self.cur_cell {
                self.flush();
                self.cur_cell = cell;
            }
            *self.cur.entry(idx).or_insert(0) += 1;
        }
    }

    fn flush(&mut self) {
        let list = &mut self.owners[self.cur_cell];
        for (idx, n) in self.cur.drain() {
            match list.iter_mut().find(|(i, _)| *i == idx) {
                Some((_, k)) => *k += n,
                None => list.push((idx, n)),
            }
        }
    }

    /// Owner keys and their private pages, for `resolve`.
    pub fn key_pages(&self) -> Vec<(u64, u64)> {
        self.keys.iter().map(|(k, s)| (*k, s.pages)).collect()
    }

    /// Builds the map. `key_pid` comes from `resolve`; `names` gives each
    /// PID's program name, as `classify::app_names` groups them.
    pub fn finish(mut self, res: &Resolution, names: &HashMap<u32, String>) -> PfnMap {
        self.flush();
        // Programs by lower-case name; the first spelling seen is shown.
        let mut by_name: HashMap<String, usize> = HashMap::new();
        let mut programs: Vec<Program> = Vec::new();
        let mut pids: Vec<Vec<u32>> = Vec::new();
        let mut key_program: Vec<Option<usize>> = Vec::with_capacity(self.keys.len());
        let (mut private_pages, mut resolved_pages) = (0u64, 0u64);
        for (key, stat) in &self.keys {
            private_pages += stat.pages;
            let Some(&pid) = res.key_pid.get(key) else {
                key_program.push(None);
                continue;
            };
            resolved_pages += stat.pages;
            let name = names.get(&pid).cloned().unwrap_or_else(|| format!("PID {pid}"));
            let idx = *by_name.entry(name.to_lowercase()).or_insert_with(|| {
                programs.push(Program { name, pages: 0, runs: 0, processes: 0 });
                pids.push(Vec::new());
                programs.len() - 1
            });
            let p = &mut programs[idx];
            p.pages += stat.pages;
            p.runs += stat.runs;
            if !pids[idx].contains(&pid) {
                pids[idx].push(pid);
                p.processes += 1;
            }
            key_program.push(Some(idx));
        }
        // Largest first; name breaks ties so the order is stable.
        let mut order: Vec<usize> = (0..programs.len()).collect();
        order.sort_by(|&a, &b| programs[b].pages.cmp(&programs[a].pages).then_with(|| programs[a].name.cmp(&programs[b].name)));
        let mut rank = vec![0u32; programs.len()];
        for (new, &old) in order.iter().enumerate() {
            rank[old] = new as u32;
        }
        let key_rank: Vec<Option<u32>> = key_program.iter().map(|p| p.map(|i| rank[i])).collect();
        let programs: Vec<Program> = order.iter().map(|&i| programs[i].clone()).collect();

        let mut totals = [0u64; Usage::COUNT];
        let cells = self
            .usage
            .iter()
            .zip(self.owners.iter())
            .map(|(usage, owners)| {
                for (t, &n) in totals.iter_mut().zip(usage) {
                    *t += u64::from(n);
                }
                let mut list: Vec<(u32, u32)> = Vec::new();
                let mut unknown = 0u32;
                for &(idx, n) in owners {
                    match key_rank[idx as usize] {
                        Some(p) => match list.iter_mut().find(|(q, _)| *q == p) {
                            Some((_, k)) => *k += n,
                            None => list.push((p, n)),
                        },
                        None => unknown += n,
                    }
                }
                list.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                list.shrink_to_fit();
                Cell { usage: *usage, programs: list, unknown }
            })
            .collect();
        PfnMap {
            span: self.span,
            end_pfn: self.end_pfn,
            cells,
            programs,
            totals,
            kernel_uses: self.kernel_uses,
            private_pages,
            resolved_pages,
            method: res.method,
        }
    }
}

/// One program's private pages over the whole map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub name: String,
    pub pages: u64,
    /// Runs of physically consecutive pages, summed over its processes.
    pub runs: u64,
    pub processes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub usage: [u32; Usage::COUNT],
    /// (program index, private pages), largest first.
    pub programs: Vec<(u32, u32)>,
    /// Private pages whose owner was not matched to a process.
    pub unknown: u32,
}

impl Cell {
    /// Pages of RAM in the cell (everything but the address hole).
    pub fn ram(&self) -> u32 {
        self.usage.iter().sum::<u32>() - self.usage[Usage::Hole.index()]
    }

    pub fn pages(&self) -> u32 {
        self.usage.iter().sum()
    }

    /// Share of the cell's RAM held by `program`.
    pub fn share(&self, program: u32) -> f64 {
        let ram = self.ram();
        if ram == 0 {
            return 0.0;
        }
        let n = self.programs.iter().find(|(p, _)| *p == program).map_or(0, |(_, n)| *n);
        f64::from(n) / f64::from(ram)
    }
}

/// The result of a scan (or the registry outline before one). Kept only in
/// memory, by the UI, until its window is closed.
#[derive(Clone, Debug)]
pub struct PfnMap {
    /// Pages per cell.
    pub span: u64,
    /// One past the highest page covered.
    pub end_pfn: u64,
    pub cells: Vec<Cell>,
    /// Largest first.
    pub programs: Vec<Program>,
    /// Pages per usage over the whole map.
    pub totals: [u64; Usage::COUNT],
    /// What the kernel pages are, by `MMPFNUSE_*` value (see `kernel_parts`).
    pub kernel_uses: [u64; 16],
    pub private_pages: u64,
    /// Private pages whose owner key was matched to a process.
    pub resolved_pages: u64,
    /// The matching method that explained the most pages.
    pub method: Option<&'static str>,
}

/// How widely one program is spread over the map.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Presence {
    /// Cells that hold RAM.
    pub ram_cells: usize,
    /// Of those, cells with at least one of the program's pages.
    pub cells: usize,
    /// Highest share of a cell's RAM the program holds.
    pub max_share: f64,
}

impl PfnMap {
    /// Physical pages `[first, end)` of cell `i`.
    pub fn cell_pages(&self, i: usize) -> (u64, u64) {
        let first = i as u64 * self.span;
        (first, (first + self.span).min(self.end_pfn))
    }

    /// Share of private pages matched to a process (1 when there are none).
    pub fn coverage(&self) -> f64 {
        if self.private_pages == 0 { 1.0 } else { self.resolved_pages as f64 / self.private_pages as f64 }
    }

    /// Whether owners are matched well enough to be shown.
    pub fn owners_known(&self) -> bool {
        self.coverage() >= MIN_COVERAGE
    }

    pub fn presence(&self, program: u32) -> Presence {
        let mut p = Presence { ram_cells: 0, cells: 0, max_share: 0.0 };
        for c in &self.cells {
            if c.ram() == 0 {
                continue;
            }
            p.ram_cells += 1;
            let share = c.share(program);
            if share > 0.0 {
                p.cells += 1;
                p.max_share = p.max_share.max(share);
            }
        }
        p
    }
}

/// Parts of the kernel class, as shown under it in the legend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KernelPart {
    PageTable,
    PagedPool,
    NonPagedPool,
    SystemPte,
    SessionPrivate,
    Awe,
    DriverLocked,
    KernelStack,
    /// Uses without a public name (12 and up).
    Other,
}

/// Kernel pages by part, largest first, empty parts left out.
pub fn kernel_parts(uses: &[u64; 16]) -> Vec<(KernelPart, u64)> {
    let part = |u: usize| match u {
        3 => KernelPart::PageTable,
        4 => KernelPart::PagedPool,
        5 => KernelPart::NonPagedPool,
        6 => KernelPart::SystemPte,
        7 => KernelPart::SessionPrivate,
        9 => KernelPart::Awe,
        10 => KernelPart::DriverLocked,
        11 => KernelPart::KernelStack,
        _ => KernelPart::Other,
    };
    let mut out: Vec<(KernelPart, u64)> = Vec::new();
    for (u, &n) in uses.iter().enumerate().filter(|(_, n)| **n > 0) {
        let p = part(u);
        match out.iter_mut().find(|(q, _)| *q == p) {
            Some((_, k)) => *k += n,
            None => out.push((p, n)),
        }
    }
    out.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    out
}

/// Color step of a program's share of a cell: 0 when absent, then 1..=5 by
/// the fixed bounds in `SHARE_STEPS`.
pub fn share_level(share: f64) -> usize {
    if share <= 0.0 { 0 } else { 1 + SHARE_STEPS.iter().filter(|&&s| share >= s).count() }
}

/// Left and right edges, as fractions of the cell width, of each non-empty
/// usage stripe, in `Usage::ALL` order. Edges come from running totals so the
/// stripes always meet and end exactly at 1.
pub fn stripes(usage: &[u32; Usage::COUNT]) -> Vec<(Usage, f32, f32)> {
    let total: u32 = usage.iter().sum();
    if total == 0 {
        return Vec::new();
    }
    let mut before = 0u32;
    let mut out = Vec::new();
    for u in Usage::ALL {
        let n = usage[u.index()];
        if n == 0 {
            continue;
        }
        let x0 = before as f32 / total as f32;
        before += n;
        out.push((u, x0, before as f32 / total as f32));
    }
    out
}

// ---------------------------------------------------------------- owners

/// Which process each owner key belongs to.
#[derive(Debug, Default)]
pub struct Resolution {
    pub key_pid: HashMap<u64, u32>,
    /// The method that explained the most private pages.
    pub method: Option<&'static str>,
}

/// One process from the system process list: its PID and `UniqueProcessKey`.
#[derive(Clone, Copy, Debug)]
pub struct ProcKey {
    pub pid: u32,
    pub unique_key: u64,
}

/// Matches the 48-bit `UniqueProcessKey` of private pages to processes.
///
/// What the key holds is undocumented and has changed between builds (an
/// EPROCESS address in older research, the PID on current builds), so every
/// candidate source is tried, scored by how many private pages it explains,
/// and keys are taken from the best-scoring method first, then the others.
pub fn resolve(owners: &[(u64, u64)], procs: &[ProcKey], srcs: &[PrivSource]) -> Resolution {
    let srcs: Vec<&PrivSource> = srcs.iter().filter(|s| s.kind == PRIVSOURCE_TYPE_PROCESS).collect();
    let mut cands: Vec<(&'static str, Vec<(u64, u32)>)> = Vec::new();
    for (form, names) in [
        (0usize, ["SystemExtendedProcessInformation.UniqueProcessKey", "PrivSource.UniqueProcessKey", "PrivSource.EProcess"]),
        (1, [
            "SystemExtendedProcessInformation.UniqueProcessKey >> 9",
            "PrivSource.UniqueProcessKey >> 9",
            "PrivSource.EProcess >> 9",
        ]),
    ] {
        cands.push((names[0], procs.iter().filter(|p| p.unique_key != 0).map(|p| (key_forms(p.unique_key)[form], p.pid)).collect()));
        cands.push((
            names[1],
            srcs.iter().filter(|s| s.unique_process_key != 0).map(|s| (key_forms(s.unique_process_key)[form], s.pid)).collect(),
        ));
        cands.push((names[2], srcs.iter().filter(|s| s.eprocess != 0).map(|s| (key_forms(s.eprocess)[form], s.pid)).collect()));
    }
    cands.push((
        "ProcessId",
        procs.iter().map(|p| (u64::from(p.pid), p.pid)).chain(srcs.iter().map(|s| (u64::from(s.pid), s.pid))).collect(),
    ));

    let mut scored: Vec<(&'static str, u64, HashMap<u64, u32>)> = cands
        .into_iter()
        .map(|(name, pairs)| {
            // A value claimed by two different PIDs is ambiguous: dropped.
            let mut map: HashMap<u64, Option<u32>> = HashMap::new();
            for (k, pid) in pairs {
                if k == 0 || pid == 0 {
                    continue;
                }
                map.entry(k).and_modify(|e| if *e != Some(pid) { *e = None }).or_insert(Some(pid));
            }
            let map: HashMap<u64, u32> = map.into_iter().filter_map(|(k, v)| v.map(|p| (k, p))).collect();
            let pages = owners.iter().filter(|(k, _)| map.contains_key(k)).map(|(_, n)| n).sum();
            (name, pages, map)
        })
        .collect();
    // Stable sort: on a tie the earlier (more specific) method wins.
    scored.sort_by_key(|s| std::cmp::Reverse(s.1));

    let mut res = Resolution::default();
    for (name, pages, map) in scored {
        if pages == 0 {
            continue;
        }
        res.method.get_or_insert(name);
        for (k, _) in owners {
            if let Some(pid) = map.get(k) {
                res.key_pid.entry(*k).or_insert(*pid);
            }
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pfnlayout::{
        LIST_ACTIVE, LIST_MODIFIED, USE_DRIVER_LOCKED, USE_NONPAGED_POOL, USE_PAGE_TABLE, encode_frame,
    };

    fn private(key: u64) -> u64 {
        encode_frame(USE_PROCESS_PRIVATE, LIST_ACTIVE, key)
    }

    #[test]
    fn classifies_lists_then_uses() {
        let c = |u, l| classify(decode_frame(encode_frame(u, l, 7)));
        assert_eq!(c(USE_PROCESS_PRIVATE, LIST_ACTIVE), Usage::Private);
        assert_eq!(c(USE_PROCESS_PRIVATE, LIST_MODIFIED), Usage::Private, "modified private pages still belong to it");
        assert_eq!(c(USE_PROCESS_PRIVATE, LIST_STANDBY), Usage::Standby);
        assert_eq!(c(USE_FILE, LIST_ACTIVE), Usage::FileShared);
        assert_eq!(c(USE_METAFILE, LIST_ACTIVE), Usage::FileShared);
        assert_eq!(c(USE_PAGEFILE_MAPPED, LIST_MODIFIED), Usage::FileShared);
        assert_eq!(c(USE_NONPAGED_POOL, LIST_ACTIVE), Usage::Kernel);
        assert_eq!(c(USE_PAGE_TABLE, LIST_ACTIVE), Usage::Kernel);
        assert_eq!(c(USE_DRIVER_LOCKED, LIST_ACTIVE), Usage::Kernel);
        assert_eq!(c(12, LIST_ACTIVE), Usage::Kernel, "uses without a public name are system uses");
        assert_eq!(c(USE_FILE, LIST_ZERO), Usage::Free);
        assert_eq!(c(USE_FILE, LIST_FREE), Usage::Free);
        assert_eq!(c(0, LIST_5), Usage::List5);
    }

    #[test]
    fn grid_size_and_spans() {
        // 10 pages over at most 4096 cells: one page per cell.
        let a = Accumulator::new(10);
        assert_eq!((a.span, a.usage.len()), (1, 10));
        // 32 GB worth of pages: 2048 pages (8 MB) per cell, 4096 cells.
        let a = Accumulator::new(8 << 20);
        assert_eq!((a.span, a.usage.len()), (2048, CELLS));
        // Not a multiple: the last cell is partial and the count stays within 4096.
        let a = Accumulator::new(8_348_127 + 3_000_000);
        assert!(a.usage.len() <= CELLS);
        assert_eq!(a.span, (8_348_127u64 + 3_000_000).div_ceil(CELLS as u64));
    }

    #[test]
    fn holes_and_pages_fold_into_cells() {
        let ranges = [PfnRange { base: 2, count: 6 }, PfnRange { base: 10, count: 10 }];
        let mut a = Accumulator::for_ranges(&ranges);
        assert_eq!(a.span, 1);
        for p in 2..8 {
            a.add_page(p, p, if p < 5 { private(1) } else { encode_frame(USE_FILE, LIST_STANDBY, 0) });
        }
        a.add_span(10, 10, Usage::NotRead);
        a.add_page(25, 25, private(1)); // past the end: ignored
        let map = a.finish(&Resolution::default(), &HashMap::new());
        assert_eq!(map.cells.len(), 20);
        assert_eq!(map.totals[Usage::Hole.index()], 4, "pages 0, 1, 8, 9");
        assert_eq!(map.totals[Usage::Private.index()], 3);
        assert_eq!(map.totals[Usage::Standby.index()], 3);
        assert_eq!(map.totals[Usage::NotRead.index()], 10);
        assert_eq!(map.cells[0].ram(), 0);
        assert_eq!(map.cells[2].unknown, 1, "unmatched owner");
        assert_eq!(map.private_pages, 3);
        assert_eq!(map.coverage(), 0.0);
        assert!(!map.owners_known());
    }

    #[test]
    fn outline_has_ram_and_holes_only() {
        let ranges = [PfnRange { base: 1, count: 0x9E }, PfnRange { base: 0x100, count: 0x700 }];
        let map = Accumulator::outline(&ranges);
        assert_eq!(map.totals[Usage::NotRead.index()], 0x9E + 0x700);
        assert_eq!(map.totals[Usage::Hole.index()], 1 + (0x100 - 0x9F));
        assert_eq!(map.cells.iter().map(|c| u64::from(c.pages())).sum::<u64>(), map.end_pfn);
        assert!(map.programs.is_empty() && map.private_pages == 0);
    }

    #[test]
    fn kernel_pages_are_broken_down_by_use() {
        let mut a = Accumulator::new(100);
        for (p, use_desc) in [(0, USE_NONPAGED_POOL), (1, USE_DRIVER_LOCKED), (2, USE_DRIVER_LOCKED), (3, 12), (4, 13)] {
            a.add_page(p, p, encode_frame(use_desc, LIST_ACTIVE, 0));
        }
        a.add_page(5, 5, encode_frame(USE_DRIVER_LOCKED, LIST_STANDBY, 0)); // standby, not kernel
        let map = a.finish(&Resolution::default(), &HashMap::new());
        assert_eq!(map.totals[Usage::Kernel.index()], 5);
        let parts = kernel_parts(&map.kernel_uses);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].1, 2, "driver-locked and other tie at 2");
        assert!(parts.contains(&(KernelPart::DriverLocked, 2)) && parts.contains(&(KernelPart::Other, 2)));
        assert_eq!(parts[2], (KernelPart::NonPagedPool, 1));
        assert_eq!(parts.iter().map(|p| p.1).sum::<u64>(), map.totals[Usage::Kernel.index()]);
    }

    #[test]
    fn mismatched_frames_are_not_read() {
        let mut a = Accumulator::new(10);
        a.add_page(3, 4, private(1));
        assert_eq!((a.pages_read, a.mismatched), (0, 1));
        assert_eq!(a.usage[3][Usage::NotRead.index()], 1);
        assert!(a.key_pages().is_empty());
    }

    #[test]
    fn programs_group_by_name_and_cells_rank_them() {
        // 8192 pages -> 2 pages per cell.
        let mut a = Accumulator::new(8192);
        assert_eq!(a.span, 2);
        // Keys 11 and 12 are two chrome processes, 22 is big.exe, 99 is unknown.
        let pages = [(0, 11), (1, 22), (2, 12), (3, 12), (4, 22), (5, 22), (6, 99), (7, 11)];
        for (p, key) in pages {
            a.add_page(p, p, private(key));
        }
        let mut stats = a.key_pages();
        stats.sort();
        assert_eq!(stats, vec![(11, 2), (12, 2), (22, 3), (99, 1)]);
        let res = Resolution { key_pid: [(11, 1100), (12, 1200), (22, 2200)].into(), method: Some("ProcessId") };
        let names: HashMap<u32, String> =
            [(1100, "Chrome.exe".to_string()), (1200, "chrome.exe".to_string()), (2200, "big.exe".to_string())].into();
        let map = a.finish(&res, &names);
        assert_eq!(map.programs.len(), 2);
        // Tied at 4 and 3: chrome (4 pages) first.
        assert_eq!(map.programs[0], Program { name: "Chrome.exe".into(), pages: 4, runs: 3, processes: 2 });
        assert_eq!(map.programs[1], Program { name: "big.exe".into(), pages: 3, runs: 2, processes: 1 });
        assert_eq!(map.cells[0].programs, vec![(0, 1), (1, 1)]);
        assert_eq!(map.cells[1].programs, vec![(0, 2)]);
        assert_eq!(map.cells[2].programs, vec![(1, 2)]);
        assert_eq!((map.cells[3].programs.clone(), map.cells[3].unknown), (vec![(0, 1)], 1));
        assert_eq!((map.private_pages, map.resolved_pages), (8, 7));
        assert!(!map.owners_known(), "7 of 8 is below the 90% needed");
        assert_eq!(map.method, Some("ProcessId"));
        assert_eq!(map.cell_pages(3), (6, 8));
    }

    #[test]
    fn owner_counts_survive_out_of_order_pages() {
        let mut a = Accumulator::new(8192);
        for (p, key) in [(0, 1), (6, 1), (1, 1), (7, 2)] {
            a.add_page(p, p, private(key));
        }
        let res = Resolution { key_pid: [(1, 10), (2, 20)].into(), method: None };
        let names: HashMap<u32, String> = [(10, "a.exe".to_string()), (20, "b.exe".to_string())].into();
        let map = a.finish(&res, &names);
        assert_eq!(map.cells[0].programs, vec![(0, 2)], "cell 0 was flushed twice and merged");
        assert_eq!(map.cells[3].programs, vec![(0, 1), (1, 1)]);
        assert_eq!(map.programs[0].runs, 3, "out-of-order pages start new runs");
    }

    #[test]
    fn presence_and_share_levels() {
        let cell = |hole: u32, ram: u32, mine: u32| {
            let mut usage = [0; Usage::COUNT];
            usage[Usage::Hole.index()] = hole;
            usage[Usage::Private.index()] = ram;
            Cell { usage, programs: if mine > 0 { vec![(0, mine)] } else { vec![] }, unknown: 0 }
        };
        let map = PfnMap {
            span: 100,
            end_pfn: 400,
            cells: vec![cell(100, 0, 0), cell(50, 50, 10), cell(0, 100, 0), cell(0, 100, 5)],
            programs: vec![],
            totals: [0; Usage::COUNT],
            kernel_uses: [0; 16],
            private_pages: 0,
            resolved_pages: 0,
            method: None,
        };
        let p = map.presence(0);
        assert_eq!((p.ram_cells, p.cells), (3, 2));
        assert!((p.max_share - 0.2).abs() < 1e-9, "share of RAM, not of the whole cell");
        assert_eq!(map.cells[3].share(0), 0.05);
        assert_eq!(map.cells[0].share(0), 0.0);
        assert!(map.owners_known(), "no private pages: nothing to match");

        let levels: Vec<usize> = [0.0, 0.001, 0.0099, 0.01, 0.029, 0.03, 0.09, 0.1, 0.29, 0.3, 1.0].map(share_level).to_vec();
        assert_eq!(levels, vec![0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5]);
    }

    #[test]
    fn stripes_cover_the_cell() {
        let mut usage = [0u32; Usage::COUNT];
        usage[Usage::Private.index()] = 1;
        usage[Usage::Standby.index()] = 2;
        usage[Usage::Hole.index()] = 1;
        let s = stripes(&usage);
        assert_eq!(s, vec![(Usage::Private, 0.0, 0.25), (Usage::Standby, 0.25, 0.75), (Usage::Hole, 0.75, 1.0)]);
        assert!(stripes(&[0; Usage::COUNT]).is_empty());
    }

    #[test]
    fn resolve_picks_the_matching_source() {
        let eproc_a = 0xFFFF_C001_0000_1080u64;
        let eproc_b = 0xFFFF_C001_0000_2080u64;
        let owners = [(key_forms(eproc_a)[0], 100), (key_forms(eproc_b)[0], 50), (0x1234, 7)];
        let src = |kind, pid, eprocess| PrivSource { kind, pid, unique_process_key: 1, eprocess, name: String::new() };
        let srcs = [src(2, 10, eproc_a), src(2, 20, eproc_b), src(0, 99, 0x1234)]; // kind 0: not a process
        let r = resolve(&owners, &[], &srcs);
        assert_eq!(r.key_pid.len(), 2);
        assert_eq!(r.key_pid[&key_forms(eproc_a)[0]], 10);
        assert_eq!(r.key_pid[&key_forms(eproc_b)[0]], 20);
        assert_eq!(r.method, Some("PrivSource.EProcess"));
    }

    #[test]
    fn resolve_pid_keys_and_ambiguity() {
        let owners = [(4, 10), (1000, 30)];
        let procs = [ProcKey { pid: 4, unique_key: 4 }, ProcKey { pid: 1000, unique_key: 1000 }];
        let r = resolve(&owners, &procs, &[]);
        assert_eq!(r.key_pid[&1000], 1000);
        assert_eq!(r.key_pid[&4], 4);
        assert_eq!(r.method, Some("SystemExtendedProcessInformation.UniqueProcessKey"), "ties go to the first method");

        // The same key value claimed by two PIDs is not resolved.
        let procs = [ProcKey { pid: 1, unique_key: 1000 }, ProcKey { pid: 2, unique_key: 1000 }];
        let r = resolve(&[(1000, 5)], &procs, &[]);
        assert!(r.key_pid.is_empty());
        assert_eq!(r.method, None);
    }

    #[test]
    fn resolve_fills_gaps_from_weaker_methods() {
        // Key 7 is only explained by PIDs, key 0xABC only by the process list key.
        let owners = [(0xABC, 100), (7, 5)];
        let procs = [ProcKey { pid: 50, unique_key: 0xABC }, ProcKey { pid: 7, unique_key: 0 }];
        let r = resolve(&owners, &procs, &[]);
        assert_eq!(r.key_pid[&0xABC], 50);
        assert_eq!(r.key_pid[&7], 7);
        assert_eq!(r.method, Some("SystemExtendedProcessInformation.UniqueProcessKey"));
    }
}
