//! Parsers of Linux's `/proc/stat` cpu lines and `/proc/loadavg` (proc(5)). Pure, so tested on every
//! platform.
#![deny(clippy::arithmetic_side_effects)]

use crate::LoadAverage;
use crate::ticks::{STATES, Ticks};

/// The host's total and each core's counters, by core id.
pub(crate) type Table = (Ticks, Vec<(u32, Ticks)>);

/// The `cpu` line (the host's total) and every `cpuN` line, in core id order.
///
/// Only the cores that are online have a line, so the ids may have gaps. A line needs `user nice
/// system idle`; `iowait irq softirq steal` are read where the kernel gives them, and `guest
/// guest_nice` after them are not: they are already in `user` and `nice`.
pub(crate) fn parse_stat(raw: &[u8]) -> Result<Table, &'static str> {
    let mut total = None;
    let mut cores = Vec::new();
    for line in raw.split(|&b| b == b'\n') {
        let Some(rest) = line.strip_prefix(b"cpu") else { continue };
        let name_end = rest.iter().position(|&b| b == b' ').ok_or("a cpu line has no counters")?;
        let (name, counters) = rest.split_at(name_end);
        let ticks = counters_of(counters)?;
        if name.is_empty() {
            if total.replace(ticks).is_some() {
                return Err("two cpu lines");
            }
        } else {
            let id = number(name).and_then(|n| u32::try_from(n).ok()).ok_or("a cpuN line's N is not a number")?;
            cores.push((id, ticks));
        }
    }
    let total = total.ok_or("no cpu line")?;
    if cores.is_empty() {
        return Err("no cpuN line");
    }
    cores.sort_unstable_by_key(|c| c.0);
    if cores.windows(2).any(|w| w[0].0 == w[1].0) {
        return Err("two lines for one core");
    }
    Ok((total, cores))
}

fn counters_of(raw: &[u8]) -> Result<Ticks, &'static str> {
    let mut t = Ticks::default();
    for field in raw.split(|&b| b == b' ').filter(|f| !f.is_empty()) {
        if t.n == STATES {
            break;
        }
        t.v[t.n] = number(field.trim_ascii()).ok_or("a counter is not a number")?;
        t.n = t.n.checked_add(1).ok_or("too many counters")?;
    }
    if t.n < 4 {
        return Err("a cpu line has fewer than 4 counters");
    }
    Ok(t)
}

/// `1 5 15 running/total last_pid`: the first three.
pub(crate) fn parse_loadavg(raw: &[u8]) -> Result<LoadAverage, &'static str> {
    let text = std::str::from_utf8(raw).map_err(|_| "not UTF-8")?;
    let mut fields = text.split_ascii_whitespace().map(|f| f.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0));
    let mut next = || fields.next().flatten().ok_or("a load average is not a number");
    Ok(LoadAverage { one: next()?, five: next()?, fifteen: next()? })
}

fn number(raw: &[u8]) -> Option<u64> {
    if raw.is_empty() || !raw.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(raw).ok()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ticks::{IDLE, IOWAIT, STEAL, USER};

    /// From a 4-core Linux 6.8 machine, guest fields and all.
    const STAT: &[u8] = b"cpu  10132153 290696 3084719 46828483 16683 0 25195 0 175628 0
cpu0 1393280 32966 572056 13366730 2701 0 1530 0 23011 0
cpu1 1335707 26431 464523 11165326 4542 0 15412 0 31402 0
cpu2 3797283 57393 882574 9886003 3988 0 5021 0 81023 0
cpu3 3605883 173906 1165566 12410424 5452 0 3232 0 40192 0
intr 1462898 0 9 0 0 0 0 0 0 1 0 0 0 0 0 0 0
ctxt 115315
btime 1769000000
processes 86031
procs_running 6
procs_blocked 0
softirq 1018 0 0 0 0 0 0 0 0 0 0
";

    #[test]
    fn reads_the_total_and_every_core() {
        let (total, cores) = parse_stat(STAT).unwrap();
        assert_eq!((total.n, total.v[USER], total.v[IDLE], total.v[STEAL]), (8, 10_132_153, 46_828_483, 0));
        assert_eq!(cores.iter().map(|c| c.0).collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert_eq!(cores[3].1.v[IOWAIT], 5452);
        // guest (175628) is not read: it is in user already.
        assert!(!total.v.contains(&175_628));
    }

    #[test]
    fn a_line_without_the_newer_counters() {
        // Linux 2.4: user nice system idle only.
        let (total, cores) = parse_stat(b"cpu 1 2 3 4\ncpu0 1 2 3 4\n").unwrap();
        assert_eq!((total.n, total.v), (4, [1, 2, 3, 4, 0, 0, 0, 0]));
        assert_eq!(cores, vec![(0, total)]);
        // Linux 2.6.11: iowait, irq, softirq, steal; no guest.
        let (total, _) = parse_stat(b"cpu 1 2 3 4 5 6 7 8\ncpu0 1 2 3 4 5 6 7 8\n").unwrap();
        assert_eq!(total.n, 8);
    }

    #[test]
    fn an_offline_core_has_no_line() {
        let (_, cores) = parse_stat(b"cpu 2 0 0 2\ncpu0 1 0 0 1\ncpu2 1 0 0 1\n").unwrap();
        assert_eq!(cores.iter().map(|c| c.0).collect::<Vec<_>>(), [0, 2]);
    }

    #[test]
    fn cores_out_of_order_are_sorted() {
        let (_, cores) = parse_stat(b"cpu 2 0 0 2\ncpu10 1 0 0 1\ncpu9 1 0 0 1\n").unwrap();
        assert_eq!(cores.iter().map(|c| c.0).collect::<Vec<_>>(), [9, 10]);
    }

    #[test]
    fn refuses_what_is_not_a_cpu_table() {
        assert_eq!(parse_stat(b""), Err("no cpu line"));
        assert_eq!(parse_stat(b"cpu 1 2 3 4\n"), Err("no cpuN line"));
        assert_eq!(parse_stat(b"cpu 1 2 3\ncpu0 1 2 3 4\n"), Err("a cpu line has fewer than 4 counters"));
        assert_eq!(parse_stat(b"cpu 1 2 3 x\ncpu0 1 2 3 4\n"), Err("a counter is not a number"));
        assert_eq!(parse_stat(b"cpu 1 2 3 -4\ncpu0 1 2 3 4\n"), Err("a counter is not a number"));
        assert_eq!(parse_stat(b"cpu 1 2 3 4\ncpux 1 2 3 4\n"), Err("a cpuN line's N is not a number"));
        assert_eq!(parse_stat(b"cpu 1 2 3 4\ncpu0 1 2 3 4\ncpu0 1 2 3 4\n"), Err("two lines for one core"));
        assert_eq!(parse_stat(b"cpu 1 2 3 4\ncpu 1 2 3 4\ncpu0 1 2 3 4\n"), Err("two cpu lines"));
        assert_eq!(parse_stat(b"cpu\ncpu0 1 2 3 4\n"), Err("a cpu line has no counters"));
        assert_eq!(parse_stat(b"cpu 1 2 3 99999999999999999999\ncpu0 1 2 3 4\n"), Err("a counter is not a number"));
        assert_eq!(parse_stat(b"cpu 1 2 3 4\ncpu4294967296 1 2 3 4\n"), Err("a cpuN line's N is not a number"));
    }

    #[test]
    fn every_truncation_of_a_real_table_is_read_without_a_panic() {
        // Never a panic, and never a core with fewer than the 4 counters.
        for at in 0..=STAT.len() {
            if let Ok((_, cores)) = parse_stat(&STAT[..at]) {
                assert!(cores.iter().all(|c| c.1.n >= 4));
            }
        }
    }

    #[test]
    fn reads_the_load_average() {
        let l = parse_loadavg(b"0.52 0.58 0.59 3/1234 56789\n").unwrap();
        assert_eq!((l.one, l.five, l.fifteen), (0.52, 0.58, 0.59));
        assert_eq!(parse_loadavg(b"12.00 3.5 0.00").map(|l| l.one), Ok(12.0));
    }

    #[test]
    fn refuses_a_load_average_that_is_not_one() {
        assert!(parse_loadavg(b"").is_err());
        assert!(parse_loadavg(b"0.5 0.5").is_err());
        assert!(parse_loadavg(b"0.5 x 0.5").is_err());
        assert!(parse_loadavg(b"-1 0.5 0.5").is_err());
        assert!(parse_loadavg(b"inf 0.5 0.5").is_err());
        assert!(parse_loadavg(b"NaN 0.5 0.5").is_err());
        assert!(parse_loadavg(&[0xff, b' ', b'1']).is_err());
    }
}

#[cfg(test)]
mod props {
    use proptest::prelude::*;

    use super::*;

    /// A `cpu` line (`id` `None`) or a `cpuN` line with `n` counters.
    fn line(id: Option<u32>, counters: &[u64]) -> String {
        let name = id.map(|i| i.to_string()).unwrap_or_default();
        let nums: Vec<String> = counters.iter().map(u64::to_string).collect();
        format!("cpu{name}  {}\n", nums.join(" "))
    }

    proptest! {
        #[test]
        fn parse_stat_is_never_a_panic(raw in prop::collection::vec(any::<u8>(), 0..512)) {
            let _ = parse_stat(&raw);
        }

        /// Text shaped like /proc/stat, with fields cut, doubled and garbled.
        #[test]
        fn parse_stat_is_never_a_panic_on_text_like_it(
            raw in "((cpu[0-9]{0,3}|intr|x)( [0-9a-z-]{0,22}){0,12}\n){0,8}",
        ) {
            let _ = parse_stat(raw.as_bytes());
        }

        #[test]
        fn parse_stat_reads_what_it_is_given(
            total in prop::collection::vec(any::<u64>(), 4..12),
            cores in prop::collection::btree_map(any::<u32>(), prop::collection::vec(any::<u64>(), 4..12), 1..8),
        ) {
            let mut raw = line(None, &total);
            // Reversed: the file's order doesn't matter, the result is by id.
            for (id, c) in cores.iter().rev() {
                raw.push_str(&line(Some(*id), c));
            }
            raw.push_str("intr 1 2 3\n");
            let (t, parsed) = parse_stat(raw.as_bytes()).unwrap();
            prop_assert_eq!(t.n, total.len().min(STATES));
            prop_assert_eq!(&t.v[..t.n], &total[..t.n]);
            prop_assert!(t.v[t.n..].iter().all(|&v| v == 0));
            let ids: Vec<u32> = parsed.iter().map(|c| c.0).collect();
            prop_assert_eq!(ids, cores.keys().copied().collect::<Vec<_>>());
            for ((_, ticks), want) in parsed.iter().zip(cores.values()) {
                prop_assert_eq!(&ticks.v[..ticks.n], &want[..ticks.n]);
            }
        }

        #[test]
        fn a_core_twice_is_an_error(id in any::<u32>(), c in prop::collection::vec(any::<u64>(), 4..9)) {
            let raw = format!("{}{}{}", line(None, &c), line(Some(id), &c), line(Some(id), &c));
            prop_assert!(parse_stat(raw.as_bytes()).is_err());
        }

        #[test]
        fn a_line_of_fewer_than_4_counters_is_an_error(c in prop::collection::vec(any::<u64>(), 0..4)) {
            let raw = format!("{}{}", line(None, &c), line(Some(0), &[1, 2, 3, 4]));
            prop_assert!(parse_stat(raw.as_bytes()).is_err());
        }

        #[test]
        fn parse_loadavg_is_finite_and_not_negative(raw in prop::collection::vec(any::<u8>(), 0..64)) {
            if let Ok(l) = parse_loadavg(&raw) {
                for v in [l.one, l.five, l.fifteen] {
                    prop_assert!(v.is_finite() && v >= 0.0, "{l:?}");
                }
            }
        }

        #[test]
        fn parse_loadavg_is_finite_and_not_negative_on_text_like_it(raw in "[-+0-9a-zA-Z. /]{0,48}") {
            if let Ok(l) = parse_loadavg(raw.as_bytes()) {
                for v in [l.one, l.five, l.fifteen] {
                    prop_assert!(v.is_finite() && v >= 0.0, "{l:?}");
                }
            }
        }
    }
}
