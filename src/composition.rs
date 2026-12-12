//! What physical memory is made of, for the stacked composition bar (pure logic).
//!
//! The segments add up to `phys_total`, the RAM Windows can use. Programs are
//! measured by their private working set (pages only they use that are in RAM
//! now), so pages shared between programs are not counted twice; those end up
//! in "shared and other" with drivers and other system pages. The order of the
//! segments is by size, not by address: Windows hands out 4 KB pages, so a
//! program's pages are scattered all over RAM.

use crate::classify::{Category, Resident};
use crate::system::PageLists;

/// Programs that get a segment of their own; the rest share one.
pub const TOP_PROGRAMS: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Program { name: String, category: Category, count: usize },
    /// Every program after the top ones.
    OtherPrograms { programs: usize },
    /// Non-paged pool plus the resident part of the paged pool.
    Kernel,
    /// In use but neither a program's private working set nor kernel pool:
    /// shared DLLs and mapped files, drivers, the system working set, page tables.
    Shared,
    Modified,
    Standby,
    /// Free and zeroed pages.
    Free,
    /// Standby and free together, when the page list counters cannot be read.
    Available,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub part: Part,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Composition {
    /// Largest programs first, then the other programs, kernel, shared, and
    /// the page lists. Empty segments are left out. The bytes add up to `total`.
    pub segments: Vec<Segment>,
    /// RAM Windows can use (`phys_total`).
    pub total: u64,
    /// Total minus available minus modified, as Task Manager's "In use".
    pub in_use: u64,
    /// Installed RAM minus `total`, when the firmware reports the installed amount.
    pub reserved: Option<u64>,
    /// Programs and kernel measured more than "in use", so they were scaled
    /// down to fit. The figures are not read at the same instant, so this can
    /// happen when memory changes quickly.
    pub scaled: bool,
}

/// System figures the composition is built from, all in bytes.
pub struct Inputs {
    pub phys_total: u64,
    pub phys_avail: u64,
    pub kernel_nonpaged: u64,
    /// `None` when the memory performance counters cannot be read.
    pub lists: Option<PageLists>,
    pub installed: Option<u64>,
}

/// Splits `phys_total` into segments. `residents` must be sorted largest first
/// (as `classify::residents` returns them).
pub fn compose(residents: &[Resident], inputs: &Inputs, top_n: usize) -> Composition {
    let total = inputs.phys_total;
    let avail = inputs.phys_avail.min(total);
    // Available memory is standby plus free. It is taken from the same call as
    // the physical memory card, and only split by the counters, so the two agree.
    let (tail, modified, paged_resident) = match inputs.lists {
        Some(l) => {
            let free = l.free.min(avail);
            let modified = l.modified.min(total - avail);
            (vec![(Part::Standby, avail - free), (Part::Free, free)], modified, l.paged_resident)
        }
        None => (vec![(Part::Available, avail)], 0, 0),
    };
    let in_use = total - avail - modified;

    let mut measured: Vec<(Part, u64)> = residents
        .iter()
        .take(top_n)
        .map(|r| (Part::Program { name: r.name.clone(), category: r.category, count: r.count }, r.private_ws))
        .collect();
    if residents.len() > top_n {
        let rest = &residents[top_n..];
        measured.push((Part::OtherPrograms { programs: rest.len() }, rest.iter().map(|r| r.private_ws).sum()));
    }
    measured.push((Part::Kernel, inputs.kernel_nonpaged.saturating_add(paged_resident)));

    // The remainder is what is in use but measured by neither. It cannot be
    // negative in theory; when the figures, read a moment apart, say otherwise,
    // the measured parts are scaled down to fit and the remainder is zero.
    let sum: u64 = measured.iter().map(|m| m.1).sum();
    let scaled = sum > in_use;
    if scaled {
        for m in &mut measured {
            m.1 = (u128::from(m.1) * u128::from(in_use) / u128::from(sum)) as u64;
        }
    }
    let shared = in_use - measured.iter().map(|m| m.1).sum::<u64>();

    let segments = measured
        .into_iter()
        .chain([(Part::Shared, shared), (Part::Modified, modified)])
        .chain(tail)
        .filter(|(_, bytes)| *bytes > 0)
        .map(|(part, bytes)| Segment { part, bytes })
        .collect();
    let reserved = inputs.installed.and_then(|i| i.checked_sub(total));
    Composition { segments, total, in_use, reserved, scaled }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;
    const MB: u64 = 1 << 20;

    fn resident(name: &str, mb: u64) -> Resident {
        Resident { name: name.into(), category: Category::Application, count: 1, private_ws: mb * MB }
    }

    fn inputs() -> Inputs {
        Inputs {
            phys_total: 32 * GB,
            phys_avail: 12 * GB,
            kernel_nonpaged: 600 * MB,
            lists: Some(PageLists { modified: GB, standby: 11 * GB, free: 2 * GB, paged_resident: 400 * MB }),
            installed: Some(32 * GB + 158 * MB),
        }
    }

    fn bytes(c: &Composition, part: &Part) -> Option<u64> {
        c.segments.iter().find(|s| &s.part == part).map(|s| s.bytes)
    }

    fn total_of(c: &Composition) -> u64 {
        c.segments.iter().map(|s| s.bytes).sum()
    }

    #[test]
    fn top_programs_then_the_rest_then_system_parts() {
        let residents: Vec<Resident> = (0..11).map(|i| resident(&format!("p{i}.exe"), 1000 - i * 50)).collect();
        let c = compose(&residents, &inputs(), TOP_PROGRAMS);
        let parts: Vec<&Part> = c.segments.iter().map(|s| &s.part).collect();
        assert!(matches!(parts[0], Part::Program { name, .. } if name == "p0.exe"));
        assert!(matches!(parts[7], Part::Program { name, .. } if name == "p7.exe"));
        assert_eq!(parts[8], &Part::OtherPrograms { programs: 3 });
        assert_eq!(bytes(&c, &Part::OtherPrograms { programs: 3 }), Some((600 + 550 + 500) * MB));
        assert_eq!(&parts[9..], [&Part::Kernel, &Part::Shared, &Part::Modified, &Part::Standby, &Part::Free]);
        assert_eq!(bytes(&c, &Part::Kernel), Some(1000 * MB), "non-paged plus resident paged pool");
        assert_eq!(c.in_use, 19 * GB, "total − available − modified");
        let programs: u64 = residents.iter().map(|r| r.private_ws).sum();
        assert_eq!(bytes(&c, &Part::Shared), Some(19 * GB - 1000 * MB - programs));
        assert_eq!(bytes(&c, &Part::Standby), Some(10 * GB), "available − free, so it matches the card");
        assert_eq!(bytes(&c, &Part::Free), Some(2 * GB));
        assert_eq!(total_of(&c), c.total);
        assert_eq!(c.reserved, Some(158 * MB));
        assert!(!c.scaled);
    }

    #[test]
    fn no_other_segment_when_few_programs() {
        let c = compose(&[resident("a.exe", 10), resident("b.exe", 5)], &inputs(), TOP_PROGRAMS);
        assert!(!c.segments.iter().any(|s| matches!(s.part, Part::OtherPrograms { .. })));
        assert_eq!(total_of(&c), c.total);
    }

    #[test]
    fn negative_remainder_is_clamped_and_the_total_still_matches() {
        // 24 GB of programs against 19 GB in use: figures read a moment apart.
        let residents = [resident("big.exe", 16 * 1024), resident("other.exe", 8 * 1024)];
        let c = compose(&residents, &inputs(), TOP_PROGRAMS);
        assert!(c.scaled);
        assert!(bytes(&c, &Part::Shared).is_none_or(|b| b < MB), "no negative or large remainder");
        let in_use: u64 = c
            .segments
            .iter()
            .filter(|s| matches!(s.part, Part::Program { .. } | Part::Kernel | Part::Shared))
            .map(|s| s.bytes)
            .sum();
        assert_eq!(in_use, c.in_use);
        assert!(bytes(&c, &Part::Kernel).unwrap() < GB, "scaled down along with the programs");
        assert_eq!(total_of(&c), c.total);
    }

    #[test]
    fn inconsistent_counters_are_clamped() {
        let mut inputs = inputs();
        inputs.phys_avail = 40 * GB; // more than total
        inputs.lists = Some(PageLists { modified: 50 * GB, standby: 0, free: 50 * GB, paged_resident: 0 });
        inputs.installed = Some(16 * GB); // less than total: no reserved figure
        let c = compose(&[resident("a.exe", 100)], &inputs, TOP_PROGRAMS);
        assert_eq!(total_of(&c), c.total);
        assert_eq!(c.in_use, 0);
        assert_eq!(bytes(&c, &Part::Free), Some(32 * GB));
        assert_eq!(c.reserved, None);
        assert!(c.segments.iter().all(|s| s.bytes > 0), "empty segments are left out");
    }

    #[test]
    fn without_counters_available_is_one_segment() {
        let mut inputs = inputs();
        inputs.lists = None;
        let c = compose(&[resident("a.exe", 100)], &inputs, TOP_PROGRAMS);
        assert_eq!(bytes(&c, &Part::Available), Some(12 * GB));
        assert!(bytes(&c, &Part::Modified).is_none() && bytes(&c, &Part::Standby).is_none());
        assert_eq!(c.in_use, 20 * GB);
        assert_eq!(bytes(&c, &Part::Kernel), Some(600 * MB), "non-paged pool only");
        assert_eq!(total_of(&c), c.total);
    }

    /// Diagnostic against this machine: prints the composition and how long
    /// each step takes. `cargo test composition_on -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn composition_on_this_machine() {
        use std::time::Instant;

        use crate::process::Collector;
        use crate::system::{self, PageCounters};

        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        let mut collector = Collector::default();
        let own_private = |c: &mut Collector| {
            let me = std::process::id();
            c.list().unwrap().into_iter().find(|p| p.pid == me).and_then(|p| p.stats).map_or(0, |s| s.private)
        };
        let before = own_private(&mut collector);
        let mut counters = PageCounters::open().expect("memory counters");
        counters.read();
        let after = own_private(&mut collector);
        println!("private bytes of this process: {:.1} MB before the counters, {:.1} MB after", before as f64 / MB as f64, after as f64 / MB as f64);
        let installed = system::installed_memory();
        for round in 0..5 {
            let t = Instant::now();
            let procs = collector.list().unwrap();
            let list_ms = ms(t);
            let t = Instant::now();
            let listed = collector.system_list().unwrap();
            let system_list_ms = ms(t);
            let t = Instant::now();
            let lists = counters.read();
            let counters_ms = ms(t);
            let t = Instant::now();
            let sys = system::query().unwrap();
            let inputs = Inputs {
                phys_total: sys.phys_total,
                phys_avail: sys.phys_avail,
                kernel_nonpaged: sys.kernel_nonpaged,
                lists,
                installed,
            };
            let c = compose(&crate::classify::residents(&procs), &inputs, TOP_PROGRAMS);
            let compose_ms = ms(t);
            println!(
                "round {round}: list {list_ms:.1} ms (system list alone {system_list_ms:.1} ms, {} entries), \
                 counters {counters_ms:.2} ms, group + compose {compose_ms:.2} ms",
                listed.len()
            );
            if round == 4 {
                let gb = |b: u64| b as f64 / GB as f64;
                for s in &c.segments {
                    println!("  {:<40} {:>6.2} GB", format!("{:?}", s.part), gb(s.bytes));
                }
                println!("in use {:.2} GB, total {:.2} GB, reserved {:?} MB, scaled {}", gb(c.in_use), gb(c.total), c.reserved.map(|r| r / MB), c.scaled);
                println!("{lists:?}");
            }
        }
    }
}
