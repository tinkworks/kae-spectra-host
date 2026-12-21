//! macOS's page counts (`host_statistics64(HOST_VM_INFO64)`'s `vm_statistics64`) as the host's
//! memory. Pure, so tested on every platform.
#![deny(clippy::arithmetic_side_effects)]

use crate::Memory;

/// The counts of `vm_statistics64` read, in pages of `host_page_size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Pages {
    /// `free_count`: free pages, speculative ones included (`vm_stat` prints it less `speculative`).
    pub(crate) free: u64,
    /// `active_count`.
    pub(crate) active: u64,
    /// `inactive_count`.
    pub(crate) inactive: u64,
    /// `speculative_count`: file pages read ahead, not yet used, counted in `free` as well.
    pub(crate) speculative: u64,
    /// `throttled_count`.
    pub(crate) throttled: u64,
    /// `wire_count`.
    pub(crate) wired: u64,
    /// `purgeable_count`: anonymous pages their owner marked volatile, dropped without a write.
    pub(crate) purgeable: u64,
    /// `external_page_count`: file-backed pages, the file cache.
    pub(crate) external: u64,
    /// `internal_page_count`: anonymous pages, purgeable ones included.
    pub(crate) internal: u64,
    /// `compressor_page_count`: pages the compressor's store occupies.
    pub(crate) compressor: u64,
}

/// The host's memory, in bytes, from `pages` of `page_size` bytes, `total` (`hw.memsize`) and the
/// swap used (`vm.swapusage`).
///
/// Activity Monitor's "Memory Used" is app memory (`internal - purgeable`) plus wired plus compressed.
/// `available` is what it leaves the VM to hand out without paging anything out or compressing it:
/// free pages (`free - speculative`) plus the file cache (`external`, speculative pages included) plus
/// `purgeable`, Activity Monitor's "Cached Files" (`external + purgeable`) and its free memory.
/// That is `total` minus "Memory Used" minus the pages the VM doesn't manage (the firmware's and the
/// boot's, under 1% of `total`). Inactive anonymous pages are left out: reclaiming them means
/// compressing or swapping them. `memory_pressure`'s "free percentage" (`kern.memorystatus_level`)
/// counts them in, and is higher.
pub(crate) fn memory(pages: &Pages, page_size: u64, total: u64, swap_used: u64) -> Result<Memory, &'static str> {
    let bytes = |n: u64| n.checked_mul(page_size).ok_or("a page count is out of range");
    if page_size == 0 {
        return Err("a page size of 0");
    }
    let free = pages.free.checked_sub(pages.speculative).ok_or("more speculative pages than free ones")?;
    if pages.purgeable > pages.internal {
        return Err("more purgeable pages than anonymous ones");
    }
    // Every pageable page is anonymous or file-backed; the counts are read apart, so a page that moved
    // between queues meanwhile can make them differ by a few.
    let available = free.checked_add(pages.external).and_then(|v| v.checked_add(pages.purgeable)).ok_or("a page count is out of range")?;
    let available = bytes(available)?;
    let resident = [pages.active, pages.inactive, pages.throttled, pages.wired, pages.compressor]
        .into_iter()
        .try_fold(pages.free, u64::checked_add)
        .ok_or("a page count is out of range")?;
    if bytes(resident)? > total || available > total {
        return Err("more pages than hw.memsize");
    }
    Ok(Memory {
        total,
        available,
        free: bytes(free)?,
        inactive: Some(bytes(pages.inactive)?),
        wired: Some(bytes(pages.wired)?),
        compressed: Some(bytes(pages.compressor)?),
        swap_used: Some(swap_used),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: u64 = 16_384;
    const TOTAL: u64 = 128 << 30;

    /// An Apple M3 Max with 128 GiB, macOS 26.6, on 2026-12-20, beside `vm_stat`'s lines.
    const M3: Pages = Pages {
        free: 5_606_965 + 598_126, // "Pages free" + "Pages speculative"
        active: 1_016_171,
        inactive: 603_495,
        speculative: 598_126,
        throttled: 0,
        wired: 462_480,
        purgeable: 49_348,
        external: 1_269_179, // "File-backed pages"
        internal: 948_613,   // "Anonymous pages"
        compressor: 42_145,  // "Pages occupied by compressor"
    };

    #[test]
    fn available_is_free_plus_the_file_cache_plus_purgeable() {
        let m = memory(&M3, PAGE, TOTAL, 190 << 20).unwrap();
        assert_eq!(m.available, (5_606_965 + 1_269_179 + 49_348) * PAGE);
        assert_eq!(m.free, 5_606_965 * PAGE);
        assert_eq!((m.inactive, m.wired, m.compressed), (Some(603_495 * PAGE), Some(462_480 * PAGE), Some(42_145 * PAGE)));
        assert_eq!(m.swap_used, Some(190 << 20));
        // Total minus Activity Monitor's "Memory Used", less the pages no queue holds (59,226 here).
        let used = (948_613 - 49_348 + 462_480 + 42_145) * PAGE;
        assert_eq!(TOTAL - used - m.available, 59_226 * PAGE);
    }

    #[test]
    fn anonymous_memory_lowers_available_and_cache_does_not() {
        let base = memory(&M3, PAGE, TOTAL, 0).unwrap().available;
        // 1000 free pages become anonymous ones: 1000 fewer available.
        let anon = Pages { free: M3.free - 1000, active: M3.active + 1000, internal: M3.internal + 1000, ..M3 };
        assert_eq!(memory(&anon, PAGE, TOTAL, 0).unwrap().available, base - 1000 * PAGE);
        // 1000 free pages become file cache: as available as before.
        let cache = Pages { free: M3.free - 1000, inactive: M3.inactive + 1000, external: M3.external + 1000, ..M3 };
        assert_eq!(memory(&cache, PAGE, TOTAL, 0).unwrap().available, base);
    }

    #[test]
    fn refuses_counts_that_do_not_fit() {
        assert_eq!(memory(&M3, 0, TOTAL, 0), Err("a page size of 0"));
        assert_eq!(memory(&Pages { speculative: M3.free + 1, ..M3 }, PAGE, TOTAL, 0), Err("more speculative pages than free ones"));
        assert_eq!(memory(&Pages { purgeable: M3.internal + 1, ..M3 }, PAGE, TOTAL, 0), Err("more purgeable pages than anonymous ones"));
        assert_eq!(memory(&M3, PAGE, 1 << 30, 0), Err("more pages than hw.memsize"));
        assert_eq!(memory(&Pages { external: u64::MAX, ..M3 }, PAGE, TOTAL, 0), Err("a page count is out of range"));
        assert_eq!(memory(&Pages { wired: u64::MAX / 2, ..M3 }, PAGE, u64::MAX, 0), Err("a page count is out of range"));
        assert_eq!(memory(&M3, u64::MAX, u64::MAX, 0), Err("a page count is out of range"));
    }

    #[test]
    fn an_empty_host_has_nothing_available() {
        let m = memory(&Pages::default(), PAGE, TOTAL, 0).unwrap();
        assert_eq!((m.available, m.free, m.total), (0, 0, TOTAL));
    }
}
