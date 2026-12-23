//! The parser of Linux's `/proc/meminfo` (proc(5)). Pure, so tested on every platform.
#![deny(clippy::arithmetic_side_effects)]

use crate::Memory;

/// The lines read, each `Name:   <n> kB`.
#[derive(Default)]
struct Lines {
    total: Option<u64>,
    free: Option<u64>,
    available: Option<u64>,
    buffers: Option<u64>,
    cached: Option<u64>,
    shmem: Option<u64>,
    reclaimable: Option<u64>,
    inactive: Option<u64>,
    swap_total: Option<u64>,
    swap_free: Option<u64>,
    zswap: Option<u64>,
}

/// The host's memory, in bytes.
///
/// `available` is `MemAvailable` (Linux 3.14 and later). Before it, the estimate `free(1)` made:
/// `MemFree + Buffers + Cached + SReclaimable - Shmem`, which counts all the page cache as
/// reclaimable and is high when much of it is dirty or mapped. `compressed` is `Zswap` (Linux 5.19
/// and later, with zswap built in), `swap_used` is `SwapTotal - SwapFree`; `wired` is macOS's.
pub(crate) fn parse(raw: &[u8]) -> Result<Memory, &'static str> {
    let mut l = Lines::default();
    for line in raw.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let colon = line.iter().position(|&b| b == b':').ok_or("a line has no colon")?;
        let (name, rest) = line.split_at(colon);
        let rest = rest.strip_prefix(b":").ok_or("a line has no colon")?;
        let slot = match name {
            b"MemTotal" => &mut l.total,
            b"MemFree" => &mut l.free,
            b"MemAvailable" => &mut l.available,
            b"Buffers" => &mut l.buffers,
            b"Cached" => &mut l.cached,
            b"Shmem" => &mut l.shmem,
            b"SReclaimable" => &mut l.reclaimable,
            b"Inactive" => &mut l.inactive,
            b"SwapTotal" => &mut l.swap_total,
            b"SwapFree" => &mut l.swap_free,
            b"Zswap" => &mut l.zswap,
            _ => continue,
        };
        if slot.replace(bytes(rest)?).is_some() {
            return Err("a line twice");
        }
    }
    let total = l.total.ok_or("no MemTotal")?;
    let free = l.free.ok_or("no MemFree")?;
    let available = if let Some(a) = l.available {
        a
    } else {
        let (Some(buffers), Some(cached), Some(shmem)) = (l.buffers, l.cached, l.shmem) else {
            return Err("no MemAvailable, and no Buffers, Cached or Shmem to estimate it");
        };
        free.checked_add(buffers)
            .and_then(|v| v.checked_add(cached))
            .and_then(|v| v.checked_add(l.reclaimable.unwrap_or(0)))
            .and_then(|v| v.checked_sub(shmem))
            .ok_or("no MemAvailable, and the estimate from Buffers, Cached and Shmem is out of range")?
    };
    if free > total || available > total {
        return Err("more free or available than MemTotal");
    }
    let swap_used = match (l.swap_total, l.swap_free) {
        (Some(t), Some(f)) => Some(t.checked_sub(f).ok_or("more SwapFree than SwapTotal")?),
        _ => None,
    };
    Ok(Memory {
        total,
        available: Some(available),
        free: Some(free),
        inactive: l.inactive,
        compressed: l.zswap,
        swap_used,
        ..Memory::default()
    })
}

/// `   <n> kB` as bytes.
fn bytes(raw: &[u8]) -> Result<u64, &'static str> {
    let raw = raw.trim_ascii();
    let digits = raw.strip_suffix(b"kB").ok_or("a value is not in kB")?.trim_ascii_end();
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Err("a value is not a number");
    }
    let kib: u64 = std::str::from_utf8(digits).ok().and_then(|d| d.parse().ok()).ok_or("a value is not a number")?;
    kib.checked_mul(1024).ok_or("a value is out of range")
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    /// From a 4-core, 16 GiB Linux 6.8 machine, every line.
    const MEMINFO: &[u8] = b"MemTotal:       16303100 kB
MemFree:         1137228 kB
MemAvailable:   11286344 kB
Buffers:          610964 kB
Cached:          9417012 kB
SwapCached:         5124 kB
Active:          6036108 kB
Inactive:        7427680 kB
Active(anon):    2731524 kB
Inactive(anon):   832188 kB
Active(file):    3304584 kB
Inactive(file):  6595492 kB
Unevictable:      125544 kB
Mlocked:              48 kB
SwapTotal:       4194300 kB
SwapFree:        4011260 kB
Zswap:                 0 kB
Zswapped:              0 kB
Dirty:              1540 kB
Writeback:             0 kB
AnonPages:       3555340 kB
Mapped:           934840 kB
Shmem:            128020 kB
KReclaimable:     664600 kB
Slab:            1052472 kB
SReclaimable:     664600 kB
SUnreclaim:       387872 kB
KernelStack:       20368 kB
PageTables:        44512 kB
SecPageTables:         0 kB
NFS_Unstable:          0 kB
Bounce:                0 kB
WritebackTmp:          0 kB
CommitLimit:    12345848 kB
Committed_AS:   13021668 kB
VmallocTotal:   34359738367 kB
VmallocUsed:      104908 kB
VmallocChunk:          0 kB
Percpu:             9152 kB
HardwareCorrupted:     0 kB
AnonHugePages:         0 kB
ShmemHugePages:        0 kB
ShmemPmdMapped:        0 kB
FileHugePages:         0 kB
FilePmdMapped:         0 kB
Unaccepted:            0 kB
HugePages_Total:       0
HugePages_Free:        0
HugePages_Rsvd:        0
HugePages_Surp:        0
Hugepagesize:       2048 kB
Hugetlb:               0 kB
DirectMap4k:      456704 kB
DirectMap2M:    12052480 kB
DirectMap1G:     4194304 kB
";

    /// Linux 3.10 before `MemAvailable` was backported: no `MemAvailable`, no `Zswap`.
    const OLD: &[u8] = b"MemTotal:        1017764 kB
MemFree:          101136 kB
Buffers:           52748 kB
Cached:           600200 kB
SwapCached:            0 kB
Active:           441660 kB
Inactive:         366492 kB
SwapTotal:       2097148 kB
SwapFree:        2097148 kB
Shmem:             12000 kB
Slab:              80000 kB
SReclaimable:      60000 kB
SUnreclaim:        20000 kB
";

    #[test]
    fn reads_every_part() {
        let m = parse(MEMINFO).unwrap();
        assert_eq!(m.total, 16_303_100 * 1024);
        assert_eq!(m.available, Some(11_286_344 * 1024));
        assert_eq!(m.free, Some(1_137_228 * 1024));
        assert_eq!(m.inactive, Some(7_427_680 * 1024));
        assert_eq!(m.wired, None);
        assert_eq!(m.compressed, Some(0));
        assert_eq!(m.swap_used, Some((4_194_300 - 4_011_260) * 1024));
        assert!(m.total > 15 * GIB && m.total < 16 * GIB);
    }

    #[test]
    fn without_mem_available_it_is_estimated() {
        let m = parse(OLD).unwrap();
        assert_eq!(m.available, Some((101_136 + 52_748 + 600_200 + 60_000 - 12_000) * 1024));
        assert_eq!((m.compressed, m.swap_used), (None, Some(0)));
        // Without SReclaimable (Linux before 2.6.19) the slab is not counted.
        let no_slab: Vec<u8> =
            OLD.split(|&b| b == b'\n').filter(|l| !l.starts_with(b"SReclaimable")).flat_map(|l| [l, b"\n"].concat()).collect();
        assert_eq!(parse(&no_slab).unwrap().available, Some((101_136 + 52_748 + 600_200 - 12_000) * 1024));
    }

    #[test]
    fn a_part_a_kernel_lacks_is_none() {
        let m = parse(b"MemTotal: 2048 kB\nMemFree: 1024 kB\nMemAvailable: 1536 kB\n").unwrap();
        assert_eq!((m.total, m.available, m.free), (2048 * 1024, Some(1536 * 1024), Some(1024 * 1024)));
        assert_eq!((m.inactive, m.wired, m.compressed, m.swap_used), (None, None, None, None));
    }

    #[test]
    fn refuses_what_is_not_a_meminfo() {
        assert_eq!(parse(b""), Err("no MemTotal"));
        assert_eq!(parse(b"MemTotal: 2 kB\n"), Err("no MemFree"));
        assert_eq!(parse(b"MemTotal: 2 kB\nMemFree: 1 kB\n"), Err("no MemAvailable, and no Buffers, Cached or Shmem to estimate it"));
        assert_eq!(parse(b"MemTotal 2 kB\n"), Err("a line has no colon"));
        assert_eq!(parse(b"MemTotal: 2\n"), Err("a value is not in kB"));
        assert_eq!(parse(b"MemTotal: 2 MB\n"), Err("a value is not in kB"));
        assert_eq!(parse(b"MemTotal: x kB\n"), Err("a value is not a number"));
        assert_eq!(parse(b"MemTotal: -2 kB\n"), Err("a value is not a number"));
        assert_eq!(parse(b"MemTotal:  kB\n"), Err("a value is not a number"));
        assert_eq!(parse(b"MemTotal: 99999999999999999999 kB\n"), Err("a value is not a number"));
        assert_eq!(parse(b"MemTotal: 18014398509481984 kB\n"), Err("a value is out of range"));
        assert_eq!(parse(b"MemTotal: 2 kB\nMemTotal: 2 kB\n"), Err("a line twice"));
        assert_eq!(parse(b"MemTotal: 2 kB\nMemFree: 3 kB\nMemAvailable: 1 kB\n"), Err("more free or available than MemTotal"));
        assert_eq!(parse(b"MemTotal: 2 kB\nMemFree: 1 kB\nMemAvailable: 3 kB\n"), Err("more free or available than MemTotal"));
        assert_eq!(
            parse(b"MemTotal: 9 kB\nMemFree: 1 kB\nMemAvailable: 1 kB\nSwapTotal: 1 kB\nSwapFree: 2 kB\n"),
            Err("more SwapFree than SwapTotal")
        );
        assert_eq!(
            parse(b"MemTotal: 9 kB\nMemFree: 1 kB\nBuffers: 0 kB\nCached: 1 kB\nShmem: 5 kB\n"),
            Err("no MemAvailable, and the estimate from Buffers, Cached and Shmem is out of range")
        );
    }

    #[test]
    fn every_truncation_of_a_real_meminfo_is_read_without_a_panic() {
        for at in 0..=MEMINFO.len() {
            if let Ok(m) = parse(&MEMINFO[..at]) {
                assert!(m.available.is_some_and(|a| a <= m.total) && m.free.is_some_and(|f| f <= m.total));
            }
        }
    }
}

#[cfg(test)]
mod props {
    use proptest::prelude::*;

    use super::*;

    /// A value as the kernel writes it, or one that isn't.
    fn kib() -> impl Strategy<Value = String> {
        prop_oneof![
            4 => (0..=u64::MAX / 1024).prop_map(|n| format!("{n} kB")),
            1 => any::<u64>().prop_map(|n| format!("{n} kB")),
            1 => "[ 0-9kBMg-]{0,12}",
        ]
    }

    fn lines(names: &[&str], values: Vec<Option<String>>) -> String {
        names.iter().zip(values).filter_map(|(n, v)| v.map(|v| format!("{n}: {v:>12}\n"))).collect()
    }

    const NAMES: [&str; 11] =
        ["MemTotal", "MemFree", "MemAvailable", "Buffers", "Cached", "Shmem", "SReclaimable", "Inactive", "SwapTotal", "SwapFree", "Zswap"];

    /// A value and the `MemTotal` it fits under, so most generated files are readable.
    fn file() -> impl Strategy<Value = String> {
        let total = 1..=u64::MAX / 4096;
        total.prop_flat_map(|t| {
            let part = prop::option::weighted(0.8, (0..=t).prop_map(|n| format!("{n} kB")));
            let any = prop::option::weighted(0.8, kib());
            (Just(t), prop::collection::vec(part, 10), prop::collection::vec(any, 10)).prop_map(|(t, parts, anys)| {
                let mut values = vec![Some(format!("{t} kB"))];
                values.extend(parts.into_iter().zip(anys).map(|(p, a)| if t % 7 == 0 { a } else { p }));
                lines(&NAMES, values)
            })
        })
    }

    proptest! {
        #[test]
        fn parse_is_never_a_panic(raw in prop::collection::vec(any::<u8>(), 0..512)) {
            let _ = parse(&raw);
        }

        #[test]
        fn parse_is_never_a_panic_on_text_like_it(
            raw in prop::collection::vec(
                (prop::sample::select(NAMES.to_vec()), kib()).prop_map(|(n, v)| format!("{n}: {v}\n")),
                0..14,
            ),
        ) {
            let _ = parse(raw.concat().as_bytes());
        }

        /// Whatever the file, a reading has the memory available and free within the total, and swap
        /// used within the swap.
        #[test]
        fn available_and_free_are_within_total(raw in file()) {
            if let Ok(m) = parse(raw.as_bytes()) {
                prop_assert!(m.available.is_some_and(|a| a <= m.total), "{raw}\n{m:?}");
                prop_assert!(m.free.is_some_and(|f| f <= m.total), "{raw}\n{m:?}");
            }
        }

        #[test]
        fn the_estimate_without_memavailable_is_within_total_too(
            total in 1..=u64::MAX / 4096,
            free in any::<u32>(),
            buffers in any::<u32>(),
            cached in any::<u32>(),
            shmem in any::<u32>(),
            reclaimable in prop::option::of(any::<u32>()),
        ) {
            let mut raw = format!("MemTotal: {total} kB\nMemFree: {free} kB\nBuffers: {buffers} kB\nCached: {cached} kB\nShmem: {shmem} kB\n");
            if let Some(r) = reclaimable {
                raw.push_str(&format!("SReclaimable: {r} kB\n"));
            }
            if let Ok(m) = parse(raw.as_bytes()) {
                prop_assert!(m.available.is_some_and(|a| a <= m.total), "{raw}\n{m:?}");
            }
        }

        #[test]
        fn a_file_that_fits_is_read(
            total in 1..=u64::MAX / 4096,
            free_pct in 0..=100_u64,
            avail_pct in 0..=100_u64,
        ) {
            let pct = |p: u64| total.saturating_mul(p).checked_div(100).unwrap_or(0);
            let raw = format!("MemTotal: {total} kB\nMemFree: {} kB\nMemAvailable: {} kB\n", pct(free_pct), pct(avail_pct));
            let m = parse(raw.as_bytes()).unwrap();
            prop_assert_eq!(m.total, total.saturating_mul(1024));
            prop_assert_eq!(m.free, Some(pct(free_pct).saturating_mul(1024)));
            prop_assert_eq!(m.available, Some(pct(avail_pct).saturating_mul(1024)));
        }
    }
}
