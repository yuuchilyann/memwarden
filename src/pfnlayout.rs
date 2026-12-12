//! Byte layouts of the undocumented Superfetch structures used by the
//! physical page map (`pfnmap.rs`), read and written as plain little-endian
//! bytes so they can be unit-tested with fake data. Pure logic, x64 only
//! (pointer-sized fields are 8 bytes). Ported from the feasibility spike.
//!
//! Sources:
//! - System Informer, phnt `ntexapi.h` (https://github.com/winsiderss/phnt):
//!   `SUPERFETCH_INFORMATION`, `SUPERFETCH_INFORMATION_CLASS`,
//!   `PF_PHYSICAL_MEMORY_RANGE_INFO_V1/_V2`, `PF_PFN_PRIO_REQUEST`,
//!   `MMPFN_IDENTITY`, `MEMORY_FRAME_INFORMATION`, `MMPFNLIST_*`, `MMPFNUSE_*`,
//!   `PF_PRIVSOURCE_QUERY_REQUEST`, `PF_PRIVSOURCE_INFO`, `PFS_PRIVATE_PAGE_SOURCE`.
//! - Alex Ionescu, MemInfo `meminfo.c` (https://github.com/ionescu007/meminfo):
//!   how the queries are issued: version/magic header, range query with
//!   STATUS_BUFFER_TOO_SMALL retry, PFN request version 1, process-private
//!   owner via `UniqueProcessKey`.
//! - Microsoft WDK `wdm.h`: `CM_RESOURCE_LIST`, `CM_FULL_RESOURCE_DESCRIPTOR`,
//!   `CM_PARTIAL_RESOURCE_DESCRIPTOR` (declared under `#pragma pack(4)`; on x64
//!   its union is 16 bytes because of the KAFFINITY in u.Interrupt, so each
//!   descriptor is 20 bytes, confirmed against a real registry value),
//!   `CmResourceTypeMemory` / `CmResourceTypeMemoryLarge` and the
//!   `CM_RESOURCE_MEMORY_LARGE_40/48/64` length shifts.

pub const PAGE_SIZE: u64 = 4096;

/// `SystemSuperfetchInformation` (query only; the set side is never used).
pub const SYSTEM_SUPERFETCH_INFORMATION: i32 = 79;
/// `SystemExtendedProcessInformation`: the process list with `UniqueProcessKey`.
pub const SYSTEM_EXTENDED_PROCESS_INFORMATION: i32 = 57;

// SUPERFETCH_INFORMATION header.
pub const SUPERFETCH_VERSION: u32 = 45;
/// 'kuhC' as a C multi-character constant.
pub const SUPERFETCH_MAGIC: u32 = 0x6B75_6843;

// SUPERFETCH_INFORMATION_CLASS: only these query classes are ever used.
pub const SUPERFETCH_PFN_QUERY: u32 = 6;
pub const SUPERFETCH_PRIVSOURCE_QUERY: u32 = 8;
pub const SUPERFETCH_MEMORY_RANGES_QUERY: u32 = 17;

/// `SUPERFETCH_INFORMATION` (x64: 32 bytes).
#[repr(C)]
pub struct SuperfetchInformation {
    pub version: u32,
    pub magic: u32,
    pub class: u32,
    pub data: *mut core::ffi::c_void,
    pub length: u32,
}

const MASK48: u64 = (1 << 48) - 1;

pub fn rd_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}
pub fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().expect("4 bytes"))
}
pub fn rd_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().expect("8 bytes"))
}
pub fn wr_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
pub fn wr_u64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

// ---------------------------------------------------------------- ranges

/// A run of physical pages: `[base, base + count)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PfnRange {
    pub base: u64,
    pub count: u64,
}

/// `PF_PHYSICAL_MEMORY_RANGE_INFO_V2`: Version(2), Flags, RangeCount, then
/// 8-aligned `PF_PHYSICAL_MEMORY_RANGE { BasePfn, PageCount }` at offset 16.
pub const RANGES_V2_HEADER: usize = 16;
/// `PF_PHYSICAL_MEMORY_RANGE_INFO_V1`: Version(1), RangeCount, ranges at 8.
pub const RANGES_V1_HEADER: usize = 8;

/// Parses a range reply of `version` 1 or 2; sorted by base, empty ranges dropped.
pub fn parse_ranges(buf: &[u8], version: u32) -> Option<Vec<PfnRange>> {
    let (count_off, header) = match version {
        1 => (4, RANGES_V1_HEADER),
        2 => (8, RANGES_V2_HEADER),
        _ => return None,
    };
    if buf.len() < header || rd_u32(buf, 0) != version {
        return None;
    }
    let n = rd_u32(buf, count_off) as usize;
    if buf.len() < header + n.checked_mul(16)? {
        return None;
    }
    let mut out: Vec<PfnRange> = (0..n)
        .map(|i| PfnRange { base: rd_u64(buf, header + i * 16), count: rd_u64(buf, header + i * 16 + 8) })
        .filter(|r| r.count > 0)
        .collect();
    out.sort_by_key(|r| r.base);
    Some(out)
}

/// `sizeof(CM_PARTIAL_RESOURCE_DESCRIPTOR)` on x64.
pub const CM_PARTIAL_DESCRIPTOR: usize = 20;

/// `CM_RESOURCE_LIST` from `HKLM\HARDWARE\RESOURCEMAP\System Resources\Physical Memory`
/// (value `.Translated`, REG_RESOURCE_LIST), as page ranges sorted by base.
pub fn parse_cm_resource_list(buf: &[u8]) -> Option<Vec<PfnRange>> {
    const CM_RESOURCE_TYPE_MEMORY: u8 = 3;
    const CM_RESOURCE_TYPE_MEMORY_LARGE: u8 = 7;
    const LARGE_40: u16 = 0x200;
    const LARGE_48: u16 = 0x400;
    const LARGE_64: u16 = 0x800;
    if buf.len() < 4 {
        return None;
    }
    let full_count = rd_u32(buf, 0);
    let mut off = 4;
    let mut out = Vec::new();
    for _ in 0..full_count {
        // InterfaceType, BusNumber, then CM_PARTIAL_RESOURCE_LIST { Version u16, Revision u16, Count u32 }.
        if buf.len() < off + 16 {
            return None;
        }
        let count = rd_u32(buf, off + 12) as usize;
        off += 16;
        for _ in 0..count {
            // CM_PARTIAL_RESOURCE_DESCRIPTOR: Type u8, ShareDisposition u8, Flags u16,
            // u.Memory { Start i64 @4, Length u32 @12 }, rest of the 16-byte union.
            if buf.len() < off + CM_PARTIAL_DESCRIPTOR {
                return None;
            }
            let ty = buf[off];
            let flags = rd_u16(buf, off + 2);
            let start = rd_u64(buf, off + 4);
            let len32 = rd_u32(buf, off + 12) as u64;
            let len = match ty {
                CM_RESOURCE_TYPE_MEMORY => Some(len32),
                CM_RESOURCE_TYPE_MEMORY_LARGE if flags & LARGE_40 != 0 => Some(len32 << 8),
                CM_RESOURCE_TYPE_MEMORY_LARGE if flags & LARGE_48 != 0 => Some(len32 << 16),
                CM_RESOURCE_TYPE_MEMORY_LARGE if flags & LARGE_64 != 0 => Some(len32 << 32),
                _ => None,
            };
            if let Some(len) = len
                && len >= PAGE_SIZE
            {
                out.push(PfnRange { base: start / PAGE_SIZE, count: len / PAGE_SIZE });
            }
            off += CM_PARTIAL_DESCRIPTOR;
        }
    }
    out.sort_by_key(|r| r.base);
    Some(out)
}

/// Gaps between sorted ranges, from page 0 up to the end of the last range.
pub fn holes(ranges: &[PfnRange]) -> Vec<PfnRange> {
    let mut out = Vec::new();
    let mut next = 0u64;
    for r in ranges {
        if r.base > next {
            out.push(PfnRange { base: next, count: r.base - next });
        }
        next = next.max(r.base + r.count);
    }
    out
}

// ---------------------------------------------------------------- PFN query

/// `PF_PFN_PRIO_REQUEST`: Version u32, RequestFlags u32, PfnCount u64,
/// `SYSTEM_MEMORY_LIST_INFORMATION` (22 x u64 = 176 bytes), then
/// `MMPFN_IDENTITY PageData[]` at offset 192.
pub const PFN_REQUEST_VERSION: u32 = 1;
/// "Query memory list": the kernel also fills the list counts (ignored here).
pub const PFN_REQUEST_QUERY_MEMORY_LIST: u32 = 1;
pub const PFN_REQUEST_HEADER: usize = 192;
/// `MMPFN_IDENTITY`: u1 (u64 bitfield), PageFrameIndex (u64), u2 (u64).
pub const PFN_ENTRY: usize = 24;

pub fn pfn_request_len(count: usize) -> usize {
    PFN_REQUEST_HEADER + count * PFN_ENTRY
}

/// Fills a request for `count` consecutive pages starting at `base`.
pub fn fill_pfn_request(buf: &mut [u8], base: u64, count: usize) {
    buf[..pfn_request_len(count)].fill(0);
    wr_u32(buf, 0, PFN_REQUEST_VERSION);
    wr_u32(buf, 4, PFN_REQUEST_QUERY_MEMORY_LIST);
    wr_u64(buf, 8, count as u64);
    for i in 0..count {
        wr_u64(buf, PFN_REQUEST_HEADER + i * PFN_ENTRY + 8, base + i as u64);
    }
}

/// `u1` and `PageFrameIndex` of entry `i` of a filled request.
pub fn read_pfn_entry(buf: &[u8], i: usize) -> (u64, u64) {
    let o = PFN_REQUEST_HEADER + i * PFN_ENTRY;
    (rd_u64(buf, o), rd_u64(buf, o + 8))
}

// MMPFNLIST_*
pub const LIST_ZERO: u8 = 0;
pub const LIST_FREE: u8 = 1;
pub const LIST_STANDBY: u8 = 2;
#[cfg(test)]
pub const LIST_MODIFIED: u8 = 3;
/// Named "bad" in public headers, but on current builds it holds pages that
/// move and change in number between scans while the kernel reports no bad
/// pages; shown as "unclassified (list 5)", never as bad memory.
pub const LIST_5: u8 = 5;
#[cfg(test)]
pub const LIST_ACTIVE: u8 = 6;

// MMPFNUSE_*
pub const USE_PROCESS_PRIVATE: u8 = 0;
pub const USE_FILE: u8 = 1;
pub const USE_PAGEFILE_MAPPED: u8 = 2;
#[cfg(test)]
pub const USE_PAGE_TABLE: u8 = 3;
#[cfg(test)]
pub const USE_NONPAGED_POOL: u8 = 5;
pub const USE_METAFILE: u8 = 8;
#[cfg(test)]
pub const USE_DRIVER_LOCKED: u8 = 10;

/// The fields of `MEMORY_FRAME_INFORMATION` that share the `u1` bitfield of
/// `MMPFN_IDENTITY`: UseDescription:4, ListDescription:3, Cold:1, Pinned:1,
/// then a 48-bit overlay (UniqueProcessKey for process-private pages),
/// Priority:3, NonTradeable:1, Reserved:3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    pub use_desc: u8,
    pub list: u8,
    /// `UniqueProcessKey`, meaningful only for process-private pages.
    pub key: u64,
}

pub fn decode_frame(u1: u64) -> FrameInfo {
    FrameInfo { use_desc: (u1 & 0xF) as u8, list: ((u1 >> 4) & 0x7) as u8, key: (u1 >> 9) & MASK48 }
}

/// Builds `u1` from fields (tests and documentation of the bit layout).
#[cfg(test)]
pub fn encode_frame(use_desc: u8, list: u8, key: u64) -> u64 {
    (use_desc as u64 & 0xF) | ((list as u64 & 7) << 4) | ((key & MASK48) << 9)
}

/// The two ways a 64-bit value from another query may be stored in the
/// 48-bit key field: truncated, or shifted right by the 9 overlay bits.
pub fn key_forms(v: u64) -> [u64; 2] {
    [v & MASK48, (v >> 9) & MASK48]
}

// ---------------------------------------------------------------- private sources

/// `PF_PRIVSOURCE_QUERY_REQUEST` version 8 (Windows 10+):
/// Version u32, Flags u32, InfoCount u32, then 8-aligned `PF_PRIVSOURCE_INFO[]` at 16.
pub const PRIVSOURCE_VERSION: u32 = 8;
pub const PRIVSOURCE_HEADER: usize = 16;
/// `sizeof(PF_PRIVSOURCE_INFO)` for version 8 per phnt; the real stride is
/// inferred from the returned length when possible.
pub const PRIVSOURCE_ENTRY: usize = 96;
pub const PRIVSOURCE_TYPE_PROCESS: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivSource {
    pub kind: u32,
    pub pid: u32,
    pub unique_process_key: u64,
    pub eprocess: u64,
    /// Image name, at most 16 characters.
    pub name: String,
}

/// Parses the private-source list. `returned` is the byte count the kernel
/// reported, used to infer the entry stride.
pub fn parse_privsources(buf: &[u8], returned: usize) -> Option<Vec<PrivSource>> {
    if buf.len() < PRIVSOURCE_HEADER {
        return None;
    }
    let n = rd_u32(buf, 8) as usize;
    if n == 0 {
        return Some(Vec::new());
    }
    let mut stride = PRIVSOURCE_ENTRY;
    let body = returned.min(buf.len()).saturating_sub(PRIVSOURCE_HEADER);
    if body >= n * 72 && body.is_multiple_of(n) && body / n >= 72 && (body / n).is_multiple_of(8) {
        stride = body / n;
    }
    if buf.len() < PRIVSOURCE_HEADER + n.checked_mul(stride)? {
        return None;
    }
    Some(
        (0..n)
            .map(|i| {
                // PFS_PRIVATE_PAGE_SOURCE { Type u32, ProcessId u32, ImagePathHash u32, UniqueProcessKey @16 },
                // EProcess @24, WorkingSetPrivateSize @32, NumberOfPrivatePages @40, SessionID @48, ImageName[16] @52.
                let o = PRIVSOURCE_HEADER + i * stride;
                let raw = &buf[o + 52..o + 68];
                let end = raw.iter().position(|&c| c == 0).unwrap_or(16);
                PrivSource {
                    kind: rd_u32(buf, o),
                    pid: rd_u32(buf, o + 4),
                    unique_process_key: rd_u64(buf, o + 16),
                    eprocess: rd_u64(buf, o + 24),
                    name: String::from_utf8_lossy(&raw[..end]).into_owned(),
                }
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn superfetch_header_is_32_bytes() {
        assert_eq!(std::mem::size_of::<SuperfetchInformation>(), 32);
        assert_eq!(std::mem::offset_of!(SuperfetchInformation, data), 16);
        assert_eq!(std::mem::offset_of!(SuperfetchInformation, length), 24);
        assert_eq!(&SUPERFETCH_MAGIC.to_be_bytes(), b"kuhC");
    }

    #[test]
    fn frame_bits_round_trip() {
        let u1 = encode_frame(USE_PROCESS_PRIVATE, LIST_ACTIVE, 0xFFFF_8A01_2345_6780 & MASK48) | (5 << 57);
        let f = decode_frame(u1);
        assert_eq!(f.use_desc, USE_PROCESS_PRIVATE);
        assert_eq!(f.list, LIST_ACTIVE);
        assert_eq!(f.key, 0x8A01_2345_6780, "priority bits do not leak into the key");
        // Cold (bit 7) and Pinned (bit 8) do not leak into the fields.
        assert_eq!(decode_frame(u1 | 0x180), f);
        let g = decode_frame(encode_frame(USE_DRIVER_LOCKED, LIST_STANDBY, 0));
        assert_eq!((g.use_desc, g.list, g.key), (USE_DRIVER_LOCKED, LIST_STANDBY, 0));
    }

    #[test]
    fn key_forms_match_truncated_and_shifted() {
        let eprocess = 0xFFFF_C88F_1234_5080u64;
        assert_eq!(key_forms(eprocess)[0], decode_frame(encode_frame(0, LIST_ACTIVE, eprocess)).key);
        let k2 = decode_frame(eprocess & !0x1FF).key;
        assert_eq!(key_forms(eprocess)[1], k2);
        assert_eq!(k2, (eprocess >> 9) & MASK48);
    }

    #[test]
    fn pfn_request_layout() {
        let mut buf = vec![0xAAu8; pfn_request_len(3)];
        fill_pfn_request(&mut buf, 0x1000, 3);
        assert_eq!(buf.len(), 192 + 72);
        assert_eq!(rd_u32(&buf, 0), 1);
        assert_eq!(rd_u32(&buf, 4), 1);
        assert_eq!(rd_u64(&buf, 8), 3);
        assert_eq!(read_pfn_entry(&buf, 0), (0, 0x1000));
        assert_eq!(read_pfn_entry(&buf, 2).1, 0x1002);
        // The kernel fills u1 of each entry.
        wr_u64(&mut buf, 192 + 24, encode_frame(USE_FILE, LIST_STANDBY, 0));
        let f = decode_frame(read_pfn_entry(&buf, 1).0);
        assert_eq!((f.use_desc, f.list), (USE_FILE, LIST_STANDBY));
    }

    fn ranges_buf(version: u32, ranges: &[(u64, u64)]) -> Vec<u8> {
        let header = if version == 2 { 16 } else { 8 };
        let mut b = vec![0u8; header + ranges.len() * 16];
        wr_u32(&mut b, 0, version);
        wr_u32(&mut b, if version == 2 { 8 } else { 4 }, ranges.len() as u32);
        for (i, (base, n)) in ranges.iter().enumerate() {
            wr_u64(&mut b, header + i * 16, *base);
            wr_u64(&mut b, header + i * 16 + 8, *n);
        }
        b
    }

    #[test]
    fn parses_ranges_v1_v2_and_holes() {
        let rs = [(0x100000, 0x700000), (1, 0x9E), (0x100, 0xBFE00)];
        for v in [1, 2] {
            let got = parse_ranges(&ranges_buf(v, &rs), v).unwrap();
            assert_eq!(got[0], PfnRange { base: 1, count: 0x9E });
            assert_eq!(got.len(), 3);
            assert_eq!(holes(&got), vec![
                PfnRange { base: 0, count: 1 },
                PfnRange { base: 0x9F, count: 0x100 - 0x9F },
                PfnRange { base: 0xBFF00, count: 0x100000 - 0xBFF00 },
            ]);
        }
        // Wrong version or truncated buffer is rejected.
        assert!(parse_ranges(&ranges_buf(2, &rs), 1).is_none());
        let b = ranges_buf(2, &rs);
        assert!(parse_ranges(&b[..b.len() - 1], 2).is_none());
        assert!(parse_ranges(&b, 3).is_none());
    }

    #[test]
    fn parses_cm_resource_list() {
        // The `.Translated` value of a real 32 GB machine (reg query output).
        let hex = "010000000000000000000000000000000400000003010000001000000000000000E009000000000003010000000010000000000000001438000000000301000000E0C03A0000000000100000000000000701000200000000010000000000BE0700000000";
        let b: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        let r = parse_cm_resource_list(&b).unwrap();
        assert_eq!(r, vec![
            PfnRange { base: 0x1, count: 0x9E },
            PfnRange { base: 0x100, count: 0x38140 },
            PfnRange { base: 0x3AC0E, count: 1 },
            PfnRange { base: 0x100000, count: 0x7BE000 },
        ]);
        let total: u64 = r.iter().map(|x| x.count).sum();
        assert_eq!(total * PAGE_SIZE / (1 << 20), 32609); // about 31.85 GB
        assert!(parse_cm_resource_list(&b[..30]).is_none());
        assert!(parse_cm_resource_list(&[]).is_none());
    }

    #[test]
    fn parses_privsources_with_inferred_stride() {
        for stride in [96usize, 104] {
            let mut b = vec![0u8; 16 + 2 * stride];
            wr_u32(&mut b, 0, 8);
            wr_u32(&mut b, 8, 2);
            let o = 16 + stride;
            wr_u32(&mut b, o, PRIVSOURCE_TYPE_PROCESS);
            wr_u32(&mut b, o + 4, 1234);
            wr_u64(&mut b, o + 16, 0xFFFF_9000_0000_1000);
            wr_u64(&mut b, o + 24, 0xFFFF_9000_0000_2000);
            b[o + 52..o + 52 + 9].copy_from_slice(b"notepad.e");
            let len = b.len();
            let s = parse_privsources(&b, len).unwrap();
            assert_eq!(s.len(), 2);
            assert_eq!(s[1], PrivSource {
                kind: 2,
                pid: 1234,
                unique_process_key: 0xFFFF_9000_0000_1000,
                eprocess: 0xFFFF_9000_0000_2000,
                name: "notepad.e".into(),
            });
            // Too short for the count it claims.
            assert!(parse_privsources(&b[..16 + stride], 16 + stride).is_none());
        }
    }
}
