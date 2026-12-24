//! The counters the kernel keeps, as ticks, and the busy cores between two readings of them. Pure, so
//! tested on every platform.
#![deny(clippy::arithmetic_side_effects)]

use std::time::Duration;

use crate::{BusyCores, CoreBusy, Times};

/// Where each state is in [`Ticks::v`]: `/proc/stat`'s order, which macOS's four fit into.
pub(crate) const USER: usize = 0;
pub(crate) const NICE: usize = 1;
pub(crate) const SYSTEM: usize = 2;
pub(crate) const IDLE: usize = 3;
pub(crate) const IOWAIT: usize = 4;
pub(crate) const IRQ: usize = 5;
pub(crate) const SOFTIRQ: usize = 6;
pub(crate) const STEAL: usize = 7;
/// The states read: `/proc/stat`'s `guest` and `guest_nice` are already in `user` and `nice`.
pub(crate) const STATES: usize = 8;

/// One core's counters, or the host's total.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Ticks {
    /// In the order of the constants above; past `n`, zero.
    pub(crate) v: [u64; STATES],
    /// How many of the states the kernel gave: 4 (macOS, and Linux before 2.5.41) to 8.
    pub(crate) n: usize,
}

/// How wide the kernel's counters are: macOS's `natural_t` wraps at 2^32 ticks (497 days of one
/// state of one core at 100 Hz), Linux's don't wrap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Width {
    #[cfg_attr(all(target_os = "linux", not(test)), expect(dead_code, reason = "macOS's"))]
    U32,
    #[cfg_attr(all(target_os = "macos", not(test)), expect(dead_code, reason = "Linux's"))]
    U64,
}

/// Every core's counters at one moment, in core id order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Counters {
    /// Ticks a second: `kern.clockrate`'s `hz` on macOS, `_SC_CLK_TCK` on Linux.
    pub(crate) hz: u64,
    pub(crate) width: Width,
    pub(crate) cores: Vec<(u32, Ticks)>,
}

const NANOS_PER_SEC: u128 = 1_000_000_000;

/// `ticks` of `hz` a second as time. `None` for a zero `hz`.
pub(crate) fn duration(ticks: u64, hz: u64) -> Option<Duration> {
    let nanos = u128::from(ticks).checked_mul(NANOS_PER_SEC)?.checked_div(u128::from(hz))?;
    let secs = u64::try_from(nanos.checked_div(NANOS_PER_SEC)?).ok()?;
    let sub = u32::try_from(nanos.checked_rem(NANOS_PER_SEC)?).ok()?;
    Some(Duration::new(secs, sub))
}

/// The counters as time. `None` for a zero `hz`.
pub(crate) fn times(t: &Ticks, hz: u64) -> Option<Times> {
    let at = |i: usize| duration(t.v[i], hz);
    let more = |i: usize| if i < t.n { at(i).map(Some) } else { Some(None) };
    Some(Times {
        user: at(USER)?,
        nice: at(NICE)?,
        system: at(SYSTEM)?,
        idle: at(IDLE)?,
        iowait: more(IOWAIT)?,
        irq: more(IRQ)?,
        softirq: more(SOFTIRQ)?,
        steal: more(STEAL)?,
    })
}

/// The busy cores from `earlier` to `later`, `wall` apart.
///
/// A core counts when it is in both readings, every counter moved forward (modulo 2^32 on macOS) by
/// no more than the interval allows, and at least one tick passed. Its share is busy ticks over all
/// its ticks, so `busy` is in `[0, cores]` whatever the tick rate. A Linux counter that went back is
/// read as unchanged (`iowait` does, proc(5)); one that jumped is a reset, and its core is left out.
pub(crate) fn busy(earlier: &Counters, later: &Counters, wall: Duration) -> BusyCores {
    let mut out = BusyCores { busy: 0.0, cores: 0, per_core: Vec::new(), interval: wall, left_out: 0 };
    let comparable = earlier.hz == later.hz && earlier.width == later.width && later.hz > 0;
    // The most ticks one state can gain: twice the interval and a second, for the readings' skew.
    let most = wall_ticks(wall, later.hz).saturating_mul(2).saturating_add(later.hz);
    let (mut i, mut j) = (0_usize, 0_usize);
    loop {
        let (then, now) = match (earlier.cores.get(i), later.cores.get(j)) {
            (None, None) => break,
            (Some(x), Some(y)) if x.0 == y.0 => (x, y),
            // A core in one reading only: it came or went (Linux's hotplug) between them.
            (Some(x), y) if y.is_none_or(|y| x.0 < y.0) => {
                i = i.saturating_add(1);
                out.left_out = out.left_out.saturating_add(1);
                continue;
            }
            _ => {
                j = j.saturating_add(1);
                out.left_out = out.left_out.saturating_add(1);
                continue;
            }
        };
        (i, j) = (i.saturating_add(1), j.saturating_add(1));
        match comparable.then(|| share(&then.1, &now.1, later.width, most)).flatten() {
            Some(busy) => {
                out.busy += busy;
                out.cores = out.cores.saturating_add(1);
                out.per_core.push(CoreBusy { id: now.0, busy });
            }
            None => out.left_out = out.left_out.saturating_add(1),
        }
    }
    out
}

/// One core's busy share of the ticks between two readings, or `None` if it can't be told.
fn share(then: &Ticks, now: &Ticks, width: Width, most: u64) -> Option<f64> {
    let mut delta = [0_u64; STATES];
    for (i, d) in delta.iter_mut().enumerate() {
        *d = match width {
            // A counter of 32 bits stored in 64: the difference modulo 2^32 is right across a wrap.
            Width::U32 => u64::from(low32(now.v[i]).wrapping_sub(low32(then.v[i]))),
            Width::U64 => now.v[i].saturating_sub(then.v[i]),
        };
        if *d > most {
            return None;
        }
    }
    let all = delta.iter().try_fold(0_u64, |s, &d| s.checked_add(d))?;
    let idle = delta[IDLE].checked_add(delta[IOWAIT])?;
    let busy = all.checked_sub(idle)?;
    if all == 0 {
        return None;
    }
    #[expect(clippy::cast_precision_loss, reason = "tick counts of one interval are far below 2^52")]
    Some(busy as f64 / all as f64)
}

fn low32(v: u64) -> u32 {
    u32::try_from(v & u64::from(u32::MAX)).unwrap_or(u32::MAX)
}

/// How many ticks of `hz` fit in `wall`, saturating.
fn wall_ticks(wall: Duration, hz: u64) -> u64 {
    let t = wall.as_nanos().saturating_mul(u128::from(hz)).checked_div(NANOS_PER_SEC).unwrap_or(0);
    u64::try_from(t).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[expect(clippy::cast_precision_loss, reason = "tests: small numbers")]
mod tests {
    use super::*;

    fn core(user: u64, system: u64, idle: u64) -> Ticks {
        let mut t = Ticks { v: [0; STATES], n: 4 };
        t.v[USER] = user;
        t.v[SYSTEM] = system;
        t.v[IDLE] = idle;
        t
    }

    fn counters(width: Width, cores: Vec<(u32, Ticks)>) -> Counters {
        Counters { hz: 100, width, cores }
    }

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn durations_at_100_hz() {
        assert_eq!(duration(250, 100), Some(Duration::from_millis(2500)));
        assert_eq!(duration(1, 100), Some(Duration::from_millis(10)));
        assert_eq!(duration(0, 100), Some(Duration::ZERO));
        assert_eq!(duration(1, 0), None);
        assert_eq!(duration(u64::MAX, 1), Some(Duration::from_secs(u64::MAX)));
    }

    #[test]
    fn times_has_the_linux_states_only_where_given() {
        let mut t = core(100, 50, 850);
        assert_eq!(times(&t, 100).unwrap().iowait, None);
        t.n = 8;
        t.v[STEAL] = 3;
        let times = times(&t, 100).unwrap();
        assert_eq!((times.user, times.idle), (SECOND, Duration::from_millis(8500)));
        assert_eq!((times.iowait, times.steal), (Some(Duration::ZERO), Some(Duration::from_millis(30))));
    }

    #[test]
    fn one_core_half_busy_and_one_idle() {
        let a = counters(Width::U64, vec![(0, core(0, 0, 0)), (1, core(0, 0, 0))]);
        let b = counters(Width::U64, vec![(0, core(30, 20, 50)), (1, core(0, 0, 100))]);
        let busy = busy(&a, &b, SECOND);
        assert!((busy.busy - 0.5).abs() < 1e-12, "{busy:?}");
        assert_eq!((busy.cores, busy.left_out), (2, 0));
        assert_eq!(busy.per_core, vec![CoreBusy { id: 0, busy: 0.5 }, CoreBusy { id: 1, busy: 0.0 }]);
    }

    #[test]
    fn iowait_is_idle_and_steal_is_busy() {
        let mut then = core(0, 0, 0);
        then.n = 8;
        let mut now = then;
        now.v[IDLE] = 40;
        now.v[IOWAIT] = 40;
        now.v[STEAL] = 20;
        let b = busy(&counters(Width::U64, vec![(0, then)]), &counters(Width::U64, vec![(0, now)]), SECOND);
        assert!((b.busy - 0.2).abs() < 1e-12, "{b:?}");
    }

    #[test]
    fn a_macos_counter_that_wraps_is_read_across_the_wrap() {
        let then = core(u64::from(u32::MAX) - 9, 0, 0);
        let now = core(20, 0, 70);
        let b = busy(&counters(Width::U32, vec![(0, then)]), &counters(Width::U32, vec![(0, now)]), SECOND);
        // 30 user ticks across the wrap, 70 idle.
        assert!((b.busy - 0.3).abs() < 1e-12, "{b:?}");
        assert_eq!((b.cores, b.left_out), (1, 0));
    }

    #[test]
    fn a_macos_counter_that_went_back_is_a_reset() {
        let b = busy(&counters(Width::U32, vec![(0, core(500, 0, 500))]), &counters(Width::U32, vec![(0, core(400, 0, 600))]), SECOND);
        assert_eq!((b.cores, b.left_out, b.busy), (0, 1, 0.0));
    }

    #[test]
    fn a_linux_counter_that_went_back_reads_as_unchanged() {
        let mut then = core(0, 0, 0);
        then.n = 5;
        then.v[IOWAIT] = 10;
        let mut now = core(50, 0, 50);
        now.n = 5;
        now.v[IOWAIT] = 9;
        let b = busy(&counters(Width::U64, vec![(0, then)]), &counters(Width::U64, vec![(0, now)]), SECOND);
        assert!((b.busy - 0.5).abs() < 1e-12, "{b:?}");
    }

    #[test]
    fn a_linux_core_whose_counters_all_went_back_is_left_out() {
        let b = busy(&counters(Width::U64, vec![(0, core(500, 0, 500))]), &counters(Width::U64, vec![(0, core(1, 0, 1))]), SECOND);
        assert_eq!((b.cores, b.left_out), (0, 1));
    }

    #[test]
    fn a_jump_past_the_interval_is_a_reset() {
        let b = busy(&counters(Width::U64, vec![(0, core(0, 0, 0))]), &counters(Width::U64, vec![(0, core(10_000, 0, 0))]), SECOND);
        assert_eq!((b.cores, b.left_out), (0, 1));
    }

    #[test]
    fn no_tick_between_the_readings_tells_nothing() {
        let c = counters(Width::U64, vec![(0, core(5, 5, 5))]);
        let b = busy(&c, &c, Duration::ZERO);
        assert_eq!((b.cores, b.left_out), (0, 1));
    }

    #[test]
    fn cores_that_came_or_went_are_left_out_and_the_rest_compared() {
        let a = counters(Width::U64, vec![(0, core(0, 0, 0)), (1, core(0, 0, 0)), (3, core(0, 0, 0))]);
        let b = counters(Width::U64, vec![(0, core(100, 0, 0)), (2, core(100, 0, 0)), (3, core(0, 0, 100)), (4, core(9, 0, 0))]);
        let r = busy(&a, &b, SECOND);
        assert_eq!(r.per_core, vec![CoreBusy { id: 0, busy: 1.0 }, CoreBusy { id: 3, busy: 0.0 }]);
        // 1 went, 2 and 4 came.
        assert_eq!((r.cores, r.left_out), (2, 3));
        assert!((r.busy - 1.0).abs() < 1e-12);
    }

    #[test]
    fn readings_at_other_rates_are_not_compared() {
        let a = counters(Width::U64, vec![(0, core(0, 0, 0))]);
        let mut b = counters(Width::U64, vec![(0, core(50, 0, 50))]);
        b.hz = 1000;
        assert_eq!(busy(&a, &b, SECOND).cores, 0);
    }

    /// Every split of a second's ticks over the states, on 1 to 4 cores, after every start near a
    /// wrap: busy stays in `[0, cores]`, is the busy ticks' share, and never panics.
    #[test]
    fn sweep_busy_is_the_share_and_stays_in_bounds() {
        let starts = [0_u64, 1, u64::from(u32::MAX) - 50, u64::from(u32::MAX), 1 << 40];
        let splits: Vec<(u64, u64, u64, u64)> = (0..=100_u64)
            .step_by(10)
            .flat_map(|u| (0..=100 - u).step_by(10).map(move |s| (u, s)))
            .flat_map(|(u, s)| (0..=100 - u - s).step_by(10).map(move |i| (u, s, i, 100 - u - s - i)))
            .collect();
        for width in [Width::U32, Width::U64] {
            for &start in &starts {
                if width == Width::U64 && start > u64::from(u32::MAX) {
                    continue;
                }
                for n in 1..=4_u32 {
                    for &(u, s, i, w) in &splits {
                        let mut then = core(start, start, start);
                        then.n = 5;
                        then.v[IOWAIT] = start;
                        let mut now = then;
                        let add = |v: u64, d: u64| if width == Width::U32 { (v + d) & u64::from(u32::MAX) } else { v + d };
                        now.v[USER] = add(start, u);
                        now.v[SYSTEM] = add(start, s);
                        now.v[IDLE] = add(start, i);
                        now.v[IOWAIT] = add(start, w);
                        let a = counters(width, (0..n).map(|id| (id, then)).collect());
                        let b = counters(width, (0..n).map(|id| (id, now)).collect());
                        let r = busy(&a, &b, SECOND);
                        assert_eq!((r.cores, r.left_out), (n as usize, 0), "{width:?} {start} {n} {u},{s},{i},{w}");
                        let want = f64::from(n) * (u + s) as f64 / 100.0;
                        assert!((r.busy - want).abs() < 1e-9, "{r:?} want {want}");
                        assert!((0.0..=f64::from(n)).contains(&r.busy));
                    }
                }
            }
        }
    }

    /// Arbitrary readings never panic and never leave `[0, cores]`, whatever the counters do.
    #[test]
    fn sweep_arbitrary_readings_stay_in_bounds() {
        let values = [0_u64, 1, 50, 99, 100, 101, 250, u64::from(u32::MAX), u64::from(u32::MAX) + 1, u64::MAX];
        let walls = [Duration::ZERO, Duration::from_millis(10), SECOND, Duration::MAX];
        for width in [Width::U32, Width::U64] {
            for &wall in &walls {
                for &a in &values {
                    for &b in &values {
                        for &c in &values {
                            let r = busy(
                                &counters(width, vec![(0, core(a, b, c)), (1, core(c, a, b))]),
                                &counters(width, vec![(0, core(c, b, a)), (1, core(b, c, a))]),
                                wall,
                            );
                            assert!(r.busy >= 0.0 && r.busy <= r.cores as f64, "{r:?}");
                            assert_eq!(r.cores + r.left_out, 2);
                            assert!(r.per_core.iter().all(|c| (0.0..=1.0).contains(&c.busy)));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod props {
    use std::collections::BTreeMap;

    use proptest::prelude::*;

    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn core(user: u64, system: u64, idle: u64) -> Ticks {
        let mut t = Ticks { v: [0; STATES], n: 4 };
        t.v[USER] = user;
        t.v[SYSTEM] = system;
        t.v[IDLE] = idle;
        t
    }

    fn counters(width: Width, cores: Vec<(u32, Ticks)>) -> Counters {
        Counters { hz: 100, width, cores }
    }

    fn ticks() -> impl Strategy<Value = Ticks> {
        (prop::array::uniform8(any::<u64>()), 4..=STATES).prop_map(|(mut v, n)| {
            v[n..].fill(0);
            Ticks { v, n }
        })
    }

    /// Ticks whose counters are small, so that two readings of them are comparable.
    fn small_ticks() -> impl Strategy<Value = Ticks> {
        (prop::array::uniform8(0..10_000_u64), 4..=STATES).prop_map(|(mut v, n)| {
            v[n..].fill(0);
            Ticks { v, n }
        })
    }

    fn cores(ticks: impl Strategy<Value = Ticks>) -> impl Strategy<Value = Vec<(u32, Ticks)>> {
        prop::collection::btree_map(0..64_u32, ticks, 0..8).prop_map(BTreeMap::into_iter).prop_map(Iterator::collect)
    }

    fn width() -> impl Strategy<Value = Width> {
        prop_oneof![Just(Width::U32), Just(Width::U64)]
    }

    fn wall() -> impl Strategy<Value = Duration> {
        prop_oneof![
            (0..=u64::MAX, 0..1_000_000_000_u32).prop_map(|(s, n)| Duration::new(s, n)),
            (0..5_000_u64).prop_map(Duration::from_millis),
        ]
    }

    fn check(a: &Counters, b: &Counters, wall: Duration) -> Result<(), TestCaseError> {
        let out = busy(a, b, wall);
        prop_assert_eq!(out.cores, out.per_core.len());
        prop_assert!(out.busy.is_finite() && out.busy >= 0.0, "{out:?}");
        #[expect(clippy::cast_precision_loss, reason = "at most a few cores")]
        let bound = out.cores as f64;
        prop_assert!(out.busy <= bound, "{out:?}");
        prop_assert!(out.per_core.iter().all(|c| (0.0..=1.0).contains(&c.busy)), "{out:?}");
        prop_assert!(out.per_core.windows(2).all(|w| w[0].id < w[1].id), "{out:?}");
        // Every core of either reading is compared or left out, and a core in both is one or the other.
        prop_assert!(out.cores.saturating_add(out.left_out) >= a.cores.len().max(b.cores.len()), "{out:?}");
        prop_assert_eq!(out.interval, wall);
        Ok(())
    }

    proptest! {
        #[test]
        fn busy_is_within_the_cores_for_any_readings(
            hz in prop_oneof![Just(0_u64), Just(100), 0..=u64::MAX],
            hz_later in prop::option::of(0..=u64::MAX),
            w1 in width(),
            w2 in width(),
            a in cores(ticks()),
            b in cores(ticks()),
            wall in wall(),
        ) {
            let earlier = Counters { hz, width: w1, cores: a };
            let later = Counters { hz: hz_later.unwrap_or(hz), width: w2, cores: b };
            check(&earlier, &later, wall)?;
        }

        #[test]
        fn busy_is_within_the_cores_for_readings_that_compare(
            w in width(),
            a in cores(small_ticks()),
            b in cores(small_ticks()),
            millis in 0..5_000_u64,
        ) {
            let earlier = Counters { hz: 100, width: w, cores: a };
            let later = Counters { hz: 100, width: w, cores: b };
            check(&earlier, &later, Duration::from_millis(millis))?;
        }

        /// Counters of 32 bits that wrap between two readings: the share is what the ticks gained say,
        /// whichever side of 2^32 each reading is on.
        #[test]
        fn a_32_bit_wrap_is_read_across(
            // Mostly just below 2^32, where a wrap is.
            start in prop_oneof![0..=u64::from(u32::MAX), (u64::from(u32::MAX).saturating_sub(300))..=u64::from(u32::MAX)],
            busy_gain in 0..150_u64,
            idle_gain in 0..150_u64,
        ) {
            let at = |gain: u64, from: u64| from.wrapping_add(gain) & u64::from(u32::MAX);
            let (mut then, mut now) = (core(0, 0, 0), core(0, 0, 0));
            then.v[USER] = start;
            then.v[IDLE] = start;
            now.v[USER] = at(busy_gain, start);
            now.v[IDLE] = at(idle_gain, start);
            let a = counters(Width::U32, vec![(0, then)]);
            let b = counters(Width::U32, vec![(0, now)]);
            let out = busy(&a, &b, SECOND);
            let all = busy_gain.saturating_add(idle_gain);
            if all == 0 {
                prop_assert_eq!((out.cores, out.left_out), (0, 1));
            } else {
                prop_assert_eq!((out.cores, out.left_out), (1, 0));
                #[expect(clippy::cast_precision_loss, reason = "tests: small numbers")]
                let expected = busy_gain as f64 / all as f64;
                prop_assert!((out.busy - expected).abs() < 1e-12, "{out:?} {expected}");
            }
        }

        #[test]
        fn a_reading_against_itself_compares_no_core(w in width(), a in cores(ticks()), wall in wall()) {
            let c = Counters { hz: 100, width: w, cores: a };
            let out = busy(&c, &c, wall);
            prop_assert_eq!((out.cores, out.busy), (0, 0.0));
            prop_assert_eq!(out.left_out, c.cores.len());
        }

        #[test]
        fn duration_is_exact_and_none_only_for_a_zero_rate(t in any::<u64>(), hz in any::<u64>()) {
            let d = duration(t, hz);
            // u64 ticks at 1 Hz are u64 seconds: only a zero rate gives no time.
            prop_assert_eq!(d.is_none(), hz == 0);
            if let Some(d) = d {
                let exact = u128::from(t).saturating_mul(NANOS_PER_SEC).checked_div(u128::from(hz));
                prop_assert_eq!(Some(d.as_nanos()), exact);
            }
        }

        #[test]
        fn times_is_never_a_panic(t in ticks(), hz in any::<u64>()) {
            let out = times(&t, hz);
            prop_assert_eq!(out.is_none(), hz == 0);
            if let Some(out) = out {
                prop_assert_eq!(out.iowait.is_some(), t.n > IOWAIT);
                prop_assert_eq!(out.steal.is_some(), t.n > STEAL);
            }
        }
    }
}
