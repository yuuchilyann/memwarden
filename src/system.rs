//! System-wide memory counters.

use windows::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY,
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue, PdhOpenQueryW,
};
use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows::Win32::System::SystemInformation::{
    GetPhysicallyInstalledSystemMemory, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::core::PCWSTR;

/// All values in bytes.
pub struct SystemMemory {
    pub phys_total: u64,
    pub phys_avail: u64,
    pub commit_total: u64,
    pub commit_limit: u64,
    pub system_cache: u64,
    pub kernel_paged: u64,
    pub kernel_nonpaged: u64,
}

impl SystemMemory {
    pub fn phys_used(&self) -> u64 {
        self.phys_total - self.phys_avail
    }

    pub fn phys_pct(&self) -> f64 {
        self.phys_used() as f64 * 100.0 / self.phys_total as f64
    }

    pub fn commit_pct(&self) -> f64 {
        self.commit_total as f64 * 100.0 / self.commit_limit as f64
    }
}

pub fn query() -> windows::core::Result<SystemMemory> {
    let mut ms = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let mut pi = PERFORMANCE_INFORMATION::default();
    unsafe {
        GlobalMemoryStatusEx(&mut ms)?;
        GetPerformanceInfo(&mut pi, size_of::<PERFORMANCE_INFORMATION>() as u32)?;
    }
    // PERFORMANCE_INFORMATION reports page counts.
    let page = pi.PageSize as u64;
    Ok(SystemMemory {
        phys_total: ms.ullTotalPhys,
        phys_avail: ms.ullAvailPhys,
        commit_total: pi.CommitTotal as u64 * page,
        commit_limit: pi.CommitLimit as u64 * page,
        system_cache: pi.SystemCache as u64 * page,
        kernel_paged: pi.KernelPaged as u64 * page,
        kernel_nonpaged: pi.KernelNonpaged as u64 * page,
    })
}

/// RAM installed in the machine, as the firmware reports it, in bytes. The
/// part Windows cannot use (hardware reserved) is this minus `phys_total`.
pub fn installed_memory() -> Option<u64> {
    let mut kb = 0u64;
    unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) }.ok()?;
    (kb > 0).then_some(kb * 1024)
}

/// Time since Windows started (sleep and hibernation included).
pub fn uptime() -> std::time::Duration {
    std::time::Duration::from_millis(unsafe { GetTickCount64() })
}

/// Sizes of the page lists and the resident paged pool, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PageLists {
    pub modified: u64,
    /// All three standby priorities (core, normal, reserve).
    pub standby: u64,
    /// Free and zeroed pages.
    pub free: u64,
    /// Part of the paged pool that is in RAM now.
    pub paged_resident: u64,
}

/// Memory performance counters, which any user can read. The query stays
/// open between samples; it only reads.
pub struct PageCounters {
    query: PDH_HQUERY,
    counters: [PDH_HCOUNTER; PATHS.len()],
}

// English names, so the paths work in every display language.
const PATHS: [&str; 6] = [
    r"\Memory\Modified Page List Bytes",
    r"\Memory\Standby Cache Core Bytes",
    r"\Memory\Standby Cache Normal Priority Bytes",
    r"\Memory\Standby Cache Reserve Bytes",
    r"\Memory\Free & Zero Page List Bytes",
    r"\Memory\Pool Paged Resident Bytes",
];

impl PageCounters {
    /// `None` when the counters are unavailable (for example disabled by policy).
    pub fn open() -> Option<Self> {
        let mut query = PDH_HQUERY::default();
        if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
            return None;
        }
        let mut this = Self { query, counters: [PDH_HCOUNTER::default(); PATHS.len()] };
        for (path, counter) in PATHS.iter().zip(this.counters.iter_mut()) {
            let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
            if unsafe { PdhAddEnglishCounterW(this.query, PCWSTR(wide.as_ptr()), 0, counter) } != 0 {
                return None; // dropping `this` closes the query
            }
        }
        Some(this)
    }

    /// Current values. These are raw counts, so one collection is enough.
    pub fn read(&mut self) -> Option<PageLists> {
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return None;
        }
        let mut v = [0u64; PATHS.len()];
        for (counter, out) in self.counters.iter().zip(v.iter_mut()) {
            let mut value = PDH_FMT_COUNTERVALUE::default();
            if unsafe { PdhGetFormattedCounterValue(*counter, PDH_FMT_LARGE, None, &mut value) } != 0
                || !matches!(value.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA)
            {
                return None;
            }
            *out = u64::try_from(unsafe { value.Anonymous.largeValue }).unwrap_or(0);
        }
        Some(PageLists { modified: v[0], standby: v[1] + v[2] + v[3], free: v[4], paged_resident: v[5] })
    }
}

impl Drop for PageCounters {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_lists_fit_in_physical_memory() {
        let sys = query().unwrap();
        let lists = PageCounters::open().expect("memory counters").read().expect("counter values");
        assert!(lists.free + lists.standby + lists.modified <= sys.phys_total);
        assert!(lists.paged_resident > 0 && lists.paged_resident <= sys.kernel_paged + (64 << 20));
        let installed = installed_memory().expect("installed memory");
        assert!(installed >= sys.phys_total, "{installed} < {}", sys.phys_total);
    }
}
