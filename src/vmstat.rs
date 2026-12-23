//! macOS's live counts (the `vm.*` and `kern.memorystatus_*` sysctls) as the host's memory. Pure, so
//! tested on every platform.
#![deny(clippy::arithmetic_side_effects)]

use crate::{Memory, PressureLevel};

/// The sysctls read, `None` for one that is missing or failed. Counts are pages of `host_page_size`
/// unless they say bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Counts {
    /// `vm.page_free_count`: free pages, without the speculative ones (xnu's `vm_page_free_count`;
    /// `host_statistics64`'s `free_count` is this plus `speculative_count`, `vm_stat`'s "Pages free"
    /// is this).
    pub(crate) free: Option<u64>,
    /// `vm.page_pageable_external_count`: file-backed pages, the file cache, speculative ones included.
    pub(crate) external: Option<u64>,
    /// `vm.page_purgeable_count`: anonymous pages their owner marked volatile, dropped without a write.
    pub(crate) purgeable: Option<u64>,
    /// `vm.page_pageable_internal_count`: anonymous pages, purgeable ones included, wired ones not.
    pub(crate) internal: Option<u64>,
    /// `vm.page_speculative_count`: file pages read ahead, a part of `external`.
    pub(crate) speculative: Option<u64>,
    /// `vm.compressor_bytes_used`, in bytes: the compressed data in RAM. The kernel takes a segment off
    /// when it is swapped out.
    pub(crate) compressed_bytes: Option<u64>,
    /// `vm.compressor_segment_pages_compressed`: the pages that data was, in RAM and swapped out
    /// (`host_statistics64`'s `total_uncompressed_pages_in_compressor`).
    pub(crate) stored: Option<u64>,
    /// `vm.swapusage`.
    pub(crate) swap: Option<Swap>,
    /// `kern.memorystatus_vm_pressure_level`: 1, 2 or 4.
    pub(crate) pressure_level: Option<u64>,
    /// `kern.memorystatus_level`: a percentage.
    pub(crate) free_percent: Option<u64>,
}

/// `vm.swapusage`, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Swap {
    pub(crate) total: u64,
    pub(crate) used: u64,
    pub(crate) encrypted: bool,
}

/// The host's memory, in bytes, from `counts` in pages of `page_size` bytes and `total` (`hw.memsize`).
///
/// `available` is free pages plus the file cache (`external`) plus `purgeable`: Activity Monitor's
/// "Cached Files" (`external + purgeable`) and its free memory, what the VM hands out by taking a
/// free page or dropping a clean file page or a purgeable one. Inactive anonymous pages are left
/// out: reclaiming them means compressing or swapping them. Speculative pages (file pages read
/// ahead) are in `external` and not in `free`, so they count once. `None` when any of the three
/// counts is: unknown, not zero.
///
/// The counts are read one after another, not as one snapshot: a page that moved between them
/// meanwhile (freed, or read into the cache) can be counted twice or not at all. That is a few pages
/// against hundreds of thousands, and accepted.
///
/// `free` or `available` above `total` is an error: the number work is admitted on would be wrong. A
/// part that only describes (compressed, anonymous and the like) is `None` when it is out of range,
/// so it can't take `available` away from a caller.
///
/// `inactive` and `wired` are `None`: the kernel has no sysctl for them, and `host_statistics64`,
/// which has them, is rate-limited and answers rapid calls with old counts.
pub(crate) fn memory(counts: &Counts, page_size: u64, total: u64) -> Result<Memory, &'static str> {
    if page_size == 0 {
        return Err("a page size of 0");
    }
    let bytes = |n: u64| n.checked_mul(page_size).ok_or("a page count is out of range");
    let free = counts.free.map(bytes).transpose()?;
    let available = match (counts.free, counts.external, counts.purgeable) {
        (Some(f), Some(e), Some(p)) => Some(bytes(f.checked_add(e).and_then(|v| v.checked_add(p)).ok_or("a page count is out of range")?)?),
        _ => None,
    };
    if free.is_some_and(|f| f > total) || available.is_some_and(|a| a > total) {
        return Err("more pages than hw.memsize");
    }
    let in_ram = |pages: Option<u64>| pages.and_then(|n| n.checked_mul(page_size)).filter(|&b| b <= total);
    let swap = counts.swap.filter(|s| s.used <= s.total);
    Ok(Memory {
        total,
        available,
        free,
        inactive: None,
        wired: None,
        compressed: counts.compressed_bytes.filter(|&b| b <= total),
        swap_used: swap.map(|s| s.used),
        compressed_stored: counts.stored.and_then(|n| n.checked_mul(page_size)),
        anonymous: in_ram(counts.internal),
        file_backed: in_ram(counts.external),
        speculative: in_ram(counts.speculative),
        purgeable: in_ram(counts.purgeable),
        swap_total: swap.map(|s| s.total),
        swap_encrypted: swap.map(|s| s.encrypted),
        pressure_level: counts.pressure_level.and_then(pressure_level),
        free_percent: counts.free_percent.and_then(|p| u8::try_from(p).ok()).filter(|&p| p <= 100),
    })
}

/// `NOTE_MEMORYSTATUS_PRESSURE_NORMAL`, `_WARN` and `_CRITICAL` (xnu's `sys/event_private.h`). The kernel
/// gives a 32-bit number; a larger one is no level at all.
fn pressure_level(raw: u64) -> Option<PressureLevel> {
    Some(match u32::try_from(raw).ok()? {
        1 => PressureLevel::Normal,
        2 => PressureLevel::Warning,
        4 => PressureLevel::Critical,
        other => PressureLevel::Other(other),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: u64 = 16_384;
    const TOTAL: u64 = 128 << 30;

    /// An Apple M3 Max with 128 GiB, macOS 26.6.2, beside `vm_stat`'s and `memory_pressure -Q`'s
    /// lines: the first three on 2026-12-21, the rest on 2026-12-22. The swap is made up: it had none.
    const M3: Counts = Counts {
        free: Some(5_784_558),               // "Pages free" 5,784,569
        external: Some(1_089_534),           // "File-backed pages" 1,089,533
        purgeable: Some(49_253),             // "Pages purgeable" 49,253
        internal: Some(905_524),             // "Anonymous pages" 907,280
        speculative: Some(88_125),           // "Pages speculative" 88,149
        compressed_bytes: Some(515_883_008), // "Pages occupied by compressor" 35,096, 575,012,864 bytes
        stored: Some(95_234),                // "Pages stored in compressor" 95,234
        swap: Some(Swap { total: 1 << 30, used: 190 << 20, encrypted: true }),
        pressure_level: Some(1),
        free_percent: Some(96), // "System-wide memory free percentage" 96%
    };

    #[test]
    fn available_is_free_plus_the_file_cache_plus_purgeable() {
        let m = memory(&M3, PAGE, TOTAL).unwrap();
        assert_eq!(m.available, Some((5_784_558 + 1_089_534 + 49_253) * PAGE));
        assert_eq!(m.free, Some(5_784_558 * PAGE));
        assert_eq!((m.inactive, m.wired), (None, None));
        assert_eq!(m.swap_used, Some(190 << 20));
    }

    #[test]
    fn anonymous_memory_lowers_available_and_cache_does_not() {
        let base = memory(&M3, PAGE, TOTAL).unwrap().available.unwrap();
        let free = M3.free.unwrap();
        // 1000 free pages become anonymous ones: 1000 fewer available.
        let anon = Counts { free: Some(free - 1000), ..M3 };
        assert_eq!(memory(&anon, PAGE, TOTAL).unwrap().available, Some(base - 1000 * PAGE));
        // 1000 free pages become file cache: as available as before.
        let cache = Counts { free: Some(free - 1000), external: Some(M3.external.unwrap() + 1000), ..M3 };
        assert_eq!(memory(&cache, PAGE, TOTAL).unwrap().available, Some(base));
    }

    #[test]
    fn a_count_not_read_leaves_available_unknown_not_zero() {
        for pages in [Counts { free: None, ..M3 }, Counts { external: None, ..M3 }, Counts { purgeable: None, ..M3 }] {
            let m = memory(&pages, PAGE, TOTAL).unwrap();
            assert_eq!(m.available, None, "{pages:?}");
            assert_eq!(m.free, pages.free.map(|f| f * PAGE));
        }
        let m = memory(&Counts::default(), PAGE, TOTAL).unwrap();
        assert_eq!(m, Memory { total: TOTAL, ..Memory::default() }, "nothing read, nothing known");
    }

    #[test]
    fn refuses_counts_that_do_not_fit() {
        assert_eq!(memory(&M3, 0, TOTAL), Err("a page size of 0"));
        assert_eq!(memory(&M3, PAGE, 1 << 30), Err("more pages than hw.memsize"));
        assert_eq!(memory(&Counts { external: Some(u64::MAX), ..M3 }, PAGE, TOTAL), Err("a page count is out of range"));
        assert_eq!(memory(&Counts { free: Some(u64::MAX / 2), ..M3 }, PAGE, u64::MAX), Err("a page count is out of range"));
        assert_eq!(memory(&M3, u64::MAX, u64::MAX), Err("a page count is out of range"));
    }

    #[test]
    fn an_empty_host_has_nothing_available() {
        let none = Counts { free: Some(0), external: Some(0), purgeable: Some(0), ..M3 };
        let m = memory(&none, PAGE, TOTAL).unwrap();
        assert_eq!((m.available, m.free, m.total), (Some(0), Some(0), TOTAL));
    }

    #[test]
    fn page_counts_become_bytes_and_byte_counts_stay() {
        let m = memory(&M3, PAGE, TOTAL).unwrap();
        assert_eq!(m.compressed, Some(515_883_008));
        assert_eq!(m.compressed_stored, Some(95_234 * PAGE));
        assert_eq!(m.anonymous, Some(905_524 * PAGE));
        assert_eq!(m.file_backed, Some(1_089_534 * PAGE));
        assert_eq!(m.speculative, Some(88_125 * PAGE));
        assert_eq!(m.purgeable, Some(49_253 * PAGE));
        assert_eq!((m.swap_total, m.swap_encrypted), (Some(1 << 30), Some(true)));
        assert_eq!((m.pressure_level, m.free_percent), (Some(PressureLevel::Normal), Some(96)));
        // An Intel Mac's pages are 4 KiB; the compressor's bytes don't change with the page size.
        let intel = memory(&M3, 4096, TOTAL).unwrap();
        assert_eq!((intel.compressed, intel.compressed_stored), (Some(515_883_008), Some(95_234 * 4096)));
    }

    #[test]
    fn a_part_out_of_range_is_unknown_and_leaves_available() {
        let known = memory(&M3, PAGE, TOTAL).unwrap();
        let pages = TOTAL / PAGE;
        let full = Counts { internal: Some(pages), speculative: Some(pages), compressed_bytes: Some(TOTAL), ..M3 };
        let m = memory(&full, PAGE, TOTAL).unwrap();
        assert_eq!((m.anonymous, m.speculative, m.compressed), (Some(TOTAL), Some(TOTAL), Some(TOTAL)), "all of it is in range");
        for over in [pages + 1, u64::MAX] {
            let bad = Counts { internal: Some(over), speculative: Some(over), compressed_bytes: Some(TOTAL + 1), ..M3 };
            let m = memory(&bad, PAGE, TOTAL).unwrap();
            assert_eq!(m, Memory { anonymous: None, speculative: None, compressed: None, ..known });
        }
        // Without `free` there is no sum to refuse, and the two others are still checked alone.
        let bad = Counts { free: None, external: Some(pages + 1), purgeable: Some(pages + 1), ..M3 };
        let m = memory(&bad, PAGE, TOTAL).unwrap();
        assert_eq!((m.available, m.file_backed, m.purgeable), (None, None, None));
    }

    #[test]
    fn what_was_compressed_can_be_more_than_the_ram() {
        let pages = 3 * TOTAL / PAGE;
        assert_eq!(memory(&Counts { stored: Some(pages), ..M3 }, PAGE, TOTAL).unwrap().compressed_stored, Some(3 * TOTAL));
        assert_eq!(memory(&Counts { stored: Some(u64::MAX), ..M3 }, PAGE, TOTAL).unwrap().compressed_stored, None);
    }

    #[test]
    fn more_swap_used_than_there_is_is_unknown() {
        let swap = |total, used| {
            let m = memory(&Counts { swap: Some(Swap { total, used, encrypted: false }), ..M3 }, PAGE, TOTAL).unwrap();
            (m.swap_total, m.swap_used, m.swap_encrypted)
        };
        assert_eq!(swap(0, 0), (Some(0), Some(0), Some(false)));
        assert_eq!(swap(5, 5), (Some(5), Some(5), Some(false)));
        assert_eq!(swap(5, 6), (None, None, None));
    }

    #[test]
    fn a_level_it_does_not_know_keeps_its_number() {
        let level = |raw| memory(&Counts { pressure_level: raw, ..M3 }, PAGE, TOTAL).unwrap().pressure_level;
        assert_eq!(level(Some(1)), Some(PressureLevel::Normal));
        assert_eq!(level(Some(2)), Some(PressureLevel::Warning));
        assert_eq!(level(Some(4)), Some(PressureLevel::Critical));
        for raw in [0, 3, 5, u32::MAX] {
            assert_eq!(level(Some(u64::from(raw))), Some(PressureLevel::Other(raw)));
        }
        assert_eq!(level(Some(1 << 32 | 1)), None, "not a 32-bit number");
        assert_eq!(level(None), None);
    }

    #[test]
    fn a_percentage_above_100_is_unknown() {
        let percent = |raw| memory(&Counts { free_percent: raw, ..M3 }, PAGE, TOTAL).unwrap().free_percent;
        assert_eq!([Some(0), Some(100), Some(101), Some(356), None].map(percent), [Some(0), Some(100), None, None, None]);
    }
}

#[cfg(test)]
mod props {
    use proptest::prelude::*;

    use super::*;

    /// A count: mostly small, sometimes anything, sometimes missing.
    fn count() -> impl Strategy<Value = Option<u64>> {
        prop_oneof![
            1 => Just(None),
            4 => (0..100_000_000_u64).prop_map(Some),
            2 => any::<u64>().prop_map(Some),
        ]
    }

    fn counts() -> impl Strategy<Value = Counts> {
        let swap = prop::option::of((any::<u64>(), any::<u64>(), any::<bool>()).prop_map(|(total, used, encrypted)| Swap {
            total,
            used,
            encrypted,
        }));
        (count(), count(), count(), count(), count(), count(), count(), swap, count(), count()).prop_map(
            |(free, external, purgeable, internal, speculative, compressed_bytes, stored, swap, pressure_level, free_percent)| Counts {
                free,
                external,
                purgeable,
                internal,
                speculative,
                compressed_bytes,
                stored,
                swap,
                pressure_level,
                free_percent,
            },
        )
    }

    fn page_size() -> impl Strategy<Value = u64> {
        prop_oneof![Just(4096_u64), Just(16_384), any::<u64>()]
    }

    proptest! {
        #[test]
        fn available_and_free_are_within_total_and_a_part_is_none_not_wrong(
            c in counts(),
            page in page_size(),
            total in prop_oneof![1 << 20..(1_u64 << 40), any::<u64>()],
        ) {
            if let Ok(m) = memory(&c, page, total) {
                    prop_assert_eq!(m.total, total);
                    prop_assert!(m.available.is_none_or(|a| a <= total), "{m:?}");
                    prop_assert!(m.free.is_none_or(|f| f <= total), "{m:?}");
                    // Unknown stays unknown: no count, no number.
                    prop_assert_eq!(m.free.is_some(), c.free.is_some());
                    prop_assert_eq!(
                        m.available.is_some(),
                        c.free.is_some() && c.external.is_some() && c.purgeable.is_some(),
                    );
                    for part in [m.compressed, m.anonymous, m.file_backed, m.speculative, m.purgeable] {
                        prop_assert!(part.is_none_or(|p| p <= total), "{m:?}");
                    }
                    prop_assert!(m.swap_used.zip(m.swap_total).is_none_or(|(u, t)| u <= t), "{m:?}");
                    prop_assert!(m.free_percent.is_none_or(|p| p <= 100), "{m:?}");
            }
        }

        #[test]
        fn a_page_size_of_0_is_an_error(c in counts(), total in any::<u64>()) {
            prop_assert!(memory(&c, 0, total).is_err());
        }

        /// The sum of free, file cache and purgeable pages, when it fits, is `available`.
        #[test]
        fn available_is_free_plus_external_plus_purgeable(
            free in 0..1_000_000_u64,
            external in 0..1_000_000_u64,
            purgeable in 0..1_000_000_u64,
            page in prop_oneof![Just(4096_u64), Just(16_384)],
        ) {
            let c = Counts { free: Some(free), external: Some(external), purgeable: Some(purgeable), ..Counts::default() };
            let m = memory(&c, page, 1 << 40).unwrap();
            prop_assert_eq!(m.available, Some(free.saturating_add(external).saturating_add(purgeable).saturating_mul(page)));
        }
    }
}
