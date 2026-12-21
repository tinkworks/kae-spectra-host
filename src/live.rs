//! Live tests: this host's counters, checked against wall time, the core count std gives and the CPU
//! this process spends; its memory, checked against `sysconf` and the memory this process touches.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::sys::own;
use crate::{CpuTimes, Memory, cores, cpu_times, load_average, memory};

/// Waits until `wall` has passed: the time is what these tests measure.
fn wait(wall: Duration) {
    let start = Instant::now();
    while start.elapsed() < wall {
        std::thread::park_timeout(wall.saturating_sub(start.elapsed()));
    }
}

/// Threads that spin until dropped.
struct Spinners {
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Spinners {
    fn start(n: usize) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let threads = (0..n)
            .map(|_| {
                let stop = Arc::clone(&stop);
                std::thread::spawn(move || {
                    let mut x = 0_u64;
                    while !stop.load(Ordering::Relaxed) {
                        x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(1));
                    }
                })
            })
            .collect();
        Self { stop, threads }
    }
}

impl Drop for Spinners {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

#[test]
fn cores_match_std_and_the_counters() {
    let n = cores().unwrap();
    let std = std::thread::available_parallelism().unwrap().get();
    // Linux's std narrows by affinity and cgroup quota; macOS's doesn't.
    if cfg!(target_os = "macos") {
        assert_eq!(n, std);
    } else {
        assert!(n >= std, "{n} online, std says {std}");
    }
    let times = cpu_times().unwrap();
    assert_eq!(times.cores().len(), n, "a counter for every online core");
    assert!(times.cores().windows(2).all(|w| w[0].id < w[1].id), "id order, each once");
    assert_eq!(times.total().iowait.is_some(), cfg!(target_os = "linux"));
}

#[test]
fn idle_and_busy_add_up_to_wall_time_on_every_core() {
    let a = cpu_times().unwrap();
    wait(Duration::from_secs(1));
    let b = cpu_times().unwrap();
    let wall = b.taken().duration_since(a.taken()).as_secs_f64();
    let spent = |t: &CpuTimes| t.cores().iter().map(|c| (c.times.busy() + c.times.idle_all()).as_secs_f64()).sum::<f64>();
    let n = b.cores().len() as f64;
    let got = spent(&b) - spent(&a);
    // A wrong tick rate (Mach's 125/3 ns, or USER_HZ read as 1000) is far outside this band; a tick a
    // core at each end and the readings' skew are inside it.
    assert!((got - wall * n).abs() <= 0.15 * wall * n + 0.02 * n, "{got} core-s in {wall} s on {n} cores");
    let total = |t: &CpuTimes| (t.total().busy() + t.total().idle_all()).as_secs_f64();
    let got_total = total(&b) - total(&a);
    assert!((got_total - got).abs() <= 0.05 * got + 0.02 * n, "total {got_total}, cores {got}");
}

#[test]
fn busy_counts_at_least_what_this_process_spins() {
    let idle = {
        let a = cpu_times().unwrap();
        wait(Duration::from_millis(500));
        cpu_times().unwrap().busy_since(&a)
    };
    let threads = cores().unwrap().clamp(1, 2);
    let (before, cpu_before) = (cpu_times().unwrap(), own::cpu_time());
    let spinners = Spinners::start(threads);
    let start = Instant::now();
    // One second of CPU per thread, or 20 s on a host too busy to give it.
    while own::cpu_time().saturating_sub(cpu_before) < Duration::from_secs(1) * u32::try_from(threads).unwrap() {
        assert!(start.elapsed() < Duration::from_secs(20), "the spinners got no CPU");
        wait(Duration::from_millis(50));
    }
    let (after, cpu_after) = (cpu_times().unwrap(), own::cpu_time());
    drop(spinners);
    let busy = after.busy_since(&before);
    assert_eq!((busy.cores, busy.left_out), (after.cores().len(), 0), "{busy:?}");
    assert!(busy.busy <= busy.cores as f64);
    // This process's CPU is part of the host's busy time: at least most of it.
    let ours = cpu_after.saturating_sub(cpu_before).as_secs_f64() / busy.interval.as_secs_f64();
    assert!(busy.busy >= 0.8 * ours, "host busy {} cores, this process alone {ours}", busy.busy);
    assert!(busy.busy >= idle.busy.min(busy.cores as f64 - 1.0), "busy {} spinning, {} before", busy.busy, idle.busy);
}

#[test]
fn readings_closer_than_a_tick_compare_nothing_or_little() {
    let a = cpu_times().unwrap();
    let b = cpu_times().unwrap();
    let busy = b.busy_since(&a);
    assert_eq!(busy.cores + busy.left_out, a.cores().len());
    assert!(busy.busy >= 0.0 && busy.busy <= busy.cores as f64);
    // The reverse order: nothing moved forward, or what did is a reset.
    let back = a.busy_since(&b);
    assert!(back.busy <= back.cores as f64);
}

#[test]
fn the_load_average_is_three_finite_numbers() {
    let l = load_average().unwrap();
    for v in [l.one, l.five, l.fifteen] {
        assert!(v.is_finite() && v >= 0.0, "{l:?}");
    }
}

#[test]
fn the_memory_parts_fit_in_the_total() {
    let m = memory().unwrap();
    // hw.memsize and MemTotal are what sysconf's physical pages add up to.
    assert_eq!(m.total, own::physical_memory(), "{m:?}");
    assert!(m.available <= m.total && m.free <= m.total, "{m:?}");
    for part in [m.inactive, m.wired, m.compressed] {
        assert!(part.is_none_or(|p| p <= m.total), "{m:?}");
    }
    if cfg!(target_os = "macos") {
        // Free pages are part of what is available; every part is read.
        assert!(m.free <= m.available, "{m:?}");
        assert!([m.inactive, m.wired, m.compressed, m.swap_used].iter().all(Option::is_some), "{m:?}");
        assert!(m.wired.unwrap() > 0);
    } else {
        assert_eq!(m.wired, None);
        assert!(m.inactive.is_some() && m.swap_used.is_some(), "{m:?}");
    }
}

#[test]
fn touching_512_mib_lowers_available_by_about_that_and_freeing_it_gives_it_back() {
    const MIB: i128 = 1 << 20;
    const SIZE: usize = 512 << 20;
    let available = || i128::from(memory().map(|m: Memory| m.available).unwrap());
    // Other processes on the host take and give back memory meanwhile: a few tries, each well under
    // a second, and the first inside the band passes. Every try is printed when none does.
    let mut tries = Vec::new();
    for _ in 0..3 {
        let before = available();
        let block = own::Touched::new(SIZE);
        let during = available();
        drop(block);
        let after = available();
        let (fell, rose) = ((before - during) / MIB, (after - during) / MIB);
        if (256..=768).contains(&fell) && (256..=768).contains(&rose) {
            return;
        }
        tries.push((fell, rose));
    }
    panic!("available fell and rose by (MiB) {tries:?}, not about 512");
}
