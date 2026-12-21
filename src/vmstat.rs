//! macOS's live page counts (the `vm.page_*` sysctls) as the host's memory. Pure, so tested on every
//! platform.
#![deny(clippy::arithmetic_side_effects)]

use crate::Memory;

/// The counts read, in pages of `host_page_size`; `None` for a sysctl that is missing or failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Pages {
    /// `vm.page_free_count`: free pages, without the speculative ones (xnu's `vm_page_free_count`;
    /// `host_statistics64`'s `free_count` is this plus `speculative_count`, `vm_stat`'s "Pages free"
    /// is this).
    pub(crate) free: Option<u64>,
    /// `vm.page_pageable_external_count`: file-backed pages, the file cache, speculative ones included.
    pub(crate) external: Option<u64>,
    /// `vm.page_purgeable_count`: anonymous pages their owner marked volatile, dropped without a write.
    pub(crate) purgeable: Option<u64>,
}

/// The host's memory, in bytes, from `pages` of `page_size` bytes, `total` (`hw.memsize`) and the
/// swap used (`vm.swapusage`).
///
/// `available` is free pages plus the file cache (`external`) plus `purgeable`: Activity Monitor's
/// "Cached Files" (`external + purgeable`) and its free memory, what the VM hands out by taking a
/// free page or dropping a clean file page or a purgeable one. Inactive anonymous pages are left
/// out: reclaiming them means compressing or swapping them. Speculative pages (file pages read
/// ahead) are in `external` and not in `free`, so they count once. `None` when any of the three
/// counts is: unknown, not zero.
///
/// The three are read one after another, not as one snapshot: a page that moved between them
/// meanwhile (freed, or read into the cache) can be counted twice or not at all. That is a few pages
/// against hundreds of thousands, and accepted.
///
/// `inactive`, `wired` and `compressed` are `None`: the kernel has no live sysctl for them, and
/// `host_statistics64`, which has them, is rate-limited and answers rapid calls with old counts.
pub(crate) fn memory(pages: &Pages, page_size: u64, total: u64, swap_used: Option<u64>) -> Result<Memory, &'static str> {
    if page_size == 0 {
        return Err("a page size of 0");
    }
    let bytes = |n: u64| n.checked_mul(page_size).ok_or("a page count is out of range");
    let free = pages.free.map(bytes).transpose()?;
    let available = match (pages.free, pages.external, pages.purgeable) {
        (Some(f), Some(e), Some(p)) => Some(bytes(f.checked_add(e).and_then(|v| v.checked_add(p)).ok_or("a page count is out of range")?)?),
        _ => None,
    };
    if free.is_some_and(|f| f > total) || available.is_some_and(|a| a > total) {
        return Err("more pages than hw.memsize");
    }
    Ok(Memory { total, available, free, inactive: None, wired: None, compressed: None, swap_used })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: u64 = 16_384;
    const TOTAL: u64 = 128 << 30;

    /// An Apple M3 Max with 128 GiB, macOS 26.6.2, on 2026-12-21, beside `vm_stat`'s lines.
    const M3: Pages = Pages {
        free: Some(5_784_558),     // "Pages free" 5,784,569
        external: Some(1_089_534), // "File-backed pages" 1,089,533
        purgeable: Some(49_253),   // "Pages purgeable" 49,253
    };

    #[test]
    fn available_is_free_plus_the_file_cache_plus_purgeable() {
        let m = memory(&M3, PAGE, TOTAL, Some(190 << 20)).unwrap();
        assert_eq!(m.available, Some((5_784_558 + 1_089_534 + 49_253) * PAGE));
        assert_eq!(m.free, Some(5_784_558 * PAGE));
        assert_eq!((m.inactive, m.wired, m.compressed), (None, None, None));
        assert_eq!(m.swap_used, Some(190 << 20));
    }

    #[test]
    fn anonymous_memory_lowers_available_and_cache_does_not() {
        let base = memory(&M3, PAGE, TOTAL, None).unwrap().available.unwrap();
        let free = M3.free.unwrap();
        // 1000 free pages become anonymous ones: 1000 fewer available.
        let anon = Pages { free: Some(free - 1000), ..M3 };
        assert_eq!(memory(&anon, PAGE, TOTAL, None).unwrap().available, Some(base - 1000 * PAGE));
        // 1000 free pages become file cache: as available as before.
        let cache = Pages { free: Some(free - 1000), external: Some(M3.external.unwrap() + 1000), ..M3 };
        assert_eq!(memory(&cache, PAGE, TOTAL, None).unwrap().available, Some(base));
    }

    #[test]
    fn a_count_not_read_leaves_available_unknown_not_zero() {
        for pages in [Pages { free: None, ..M3 }, Pages { external: None, ..M3 }, Pages { purgeable: None, ..M3 }] {
            let m = memory(&pages, PAGE, TOTAL, None).unwrap();
            assert_eq!(m.available, None, "{pages:?}");
            assert_eq!(m.free, pages.free.map(|f| f * PAGE));
        }
        let m = memory(&Pages::default(), PAGE, TOTAL, None).unwrap();
        assert_eq!((m.total, m.available, m.free, m.swap_used), (TOTAL, None, None, None));
    }

    #[test]
    fn refuses_counts_that_do_not_fit() {
        assert_eq!(memory(&M3, 0, TOTAL, None), Err("a page size of 0"));
        assert_eq!(memory(&M3, PAGE, 1 << 30, None), Err("more pages than hw.memsize"));
        assert_eq!(memory(&Pages { external: Some(u64::MAX), ..M3 }, PAGE, TOTAL, None), Err("a page count is out of range"));
        assert_eq!(memory(&Pages { free: Some(u64::MAX / 2), ..M3 }, PAGE, u64::MAX, None), Err("a page count is out of range"));
        assert_eq!(memory(&M3, u64::MAX, u64::MAX, None), Err("a page count is out of range"));
    }

    #[test]
    fn an_empty_host_has_nothing_available() {
        let none = Pages { free: Some(0), external: Some(0), purgeable: Some(0) };
        let m = memory(&none, PAGE, TOTAL, None).unwrap();
        assert_eq!((m.available, m.free, m.total), (Some(0), Some(0), TOTAL));
    }
}
