//! Live tests: this host's counters, checked against wall time, the core count std gives and the CPU
//! this process spends; its memory, checked against `sysconf` and the memory this process touches;
//! the cgroup limits, checked against std's and the memory this process touches; the pressure,
//! checked against more threads spinning than there are cores.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use crate::sys;
use crate::sys::own;
use crate::{
    CgroupLimit, CpuTimes, Error, cgroup_pressure, cores, cpu_limit, cpu_times, cpuset, load_average, memory, memory_high, memory_limit,
    pressure, swap_limit,
};
#[cfg(target_os = "macos")]
use crate::{Memory, PressureLevel};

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
    let (available, free) = (m.available.unwrap(), m.free.unwrap());
    // Free pages are part of what is available.
    assert!(free <= available && available <= m.total, "{m:?}");
    for part in [m.inactive, m.compressed] {
        assert!(part.is_none_or(|p| p <= m.total), "{m:?}");
    }
    assert_eq!(m.wired, None);
    assert!(m.swap_used.is_some(), "{m:?}");
    #[cfg(target_os = "macos")]
    {
        // Only the live sysctls are read: host_statistics64's parts are left out.
        assert_eq!(m.inactive, None, "{m:?}");
        for part in [m.compressed, m.anonymous, m.file_backed, m.speculative, m.purgeable] {
            assert!(part.is_some_and(|p| p <= m.total), "{m:?}");
        }
        assert!(m.compressed_stored.is_some(), "macOS 15 and later have it: {m:?}");
        assert!(m.swap_total >= m.swap_used && m.swap_encrypted.is_some(), "{m:?}");
        assert!(matches!(m.pressure_level, Some(PressureLevel::Normal | PressureLevel::Warning | PressureLevel::Critical)), "{m:?}");
        assert!(m.free_percent.is_some(), "{m:?}");
    }
    #[cfg(target_os = "linux")]
    assert!(m.inactive.is_some(), "{m:?}");
}

/// One reading for the test below: `available`, and on Linux the free pages on the per-CPU lists.
///
/// Linux keeps freed pages on a list per CPU before they go back to the buddy allocator, and
/// `MemFree` and `MemAvailable` count only the buddy's. Since Linux 6.7 the kernel grows a list
/// while one CPU frees many pages (`mm/page_alloc.c`, `zone_highsize` and the PCP high auto-tuning),
/// so after a 512 MiB munmap most of it can sit there for seconds, and the next faults take it back
/// from there without lowering `MemFree`. That is what CI's ubuntu-26.04 runner showed (run
/// 50732488126: fell and rose by (464, 125), (125, 228), (393, 94) MiB); it was reasoned from the
/// kernel, not reproduced on Linux. `/proc/zoneinfo` prints each list's `count:`, so the test adds
/// it: available plus those pages is what moves by the block.
///
/// macOS's `vm.page_*` sysctls are live, so the readings follow one another with no wait. (With
/// `host_statistics64`, rate-limited for an unentitled process, this test failed 10 of 10 when run
/// alone: rapid calls got the counts of a call before.)
struct Reading {
    available: i128,
    on_cpu_lists: i128,
}

impl Reading {
    fn take() -> Self {
        let m = memory().expect("memory");
        let available = m.available.expect("available is read");
        assert!(available <= m.total && m.free.is_some_and(|f| f <= available), "{m:?}");
        let on_cpu_lists = if cfg!(target_os = "linux") {
            let zoneinfo = std::fs::read_to_string("/proc/zoneinfo").expect("/proc/zoneinfo");
            let pages = cpu_list_pages(&zoneinfo).expect("/proc/zoneinfo has per-CPU counts");
            i128::from(pages) * i128::from(own::page_size())
        } else {
            0
        };
        Self { available: i128::from(available), on_cpu_lists }
    }

    fn sum(&self) -> i128 {
        self.available + self.on_cpu_lists
    }
}

/// The pages on every zone's per-CPU free lists: the sum of `/proc/zoneinfo`'s `count:` lines, one
/// under `pagesets` for each CPU. `None` when there is none or one isn't a number.
fn cpu_list_pages(zoneinfo: &str) -> Option<u64> {
    let mut counts = zoneinfo.lines().filter_map(|l| l.trim_start().strip_prefix("count:")).peekable();
    counts.peek()?;
    counts.map(|n| n.trim().parse::<u64>().ok()).sum()
}

#[test]
fn the_per_cpu_counts_of_zoneinfo_add_up() {
    let zoneinfo = "Node 0, zone   Normal\n  pages free     1000\n        min      10\n  pagesets\n    cpu: 0\n              count: 63\n              high:  378\n              batch: 63\n  vm stats threshold: 24\n    cpu: 1\n              count: 7\n              high:  378\nNode 0, zone  DMA32\n  pagesets\n    cpu: 0\n              count: 2\n";
    assert_eq!(cpu_list_pages(zoneinfo), Some(72));
    assert_eq!(cpu_list_pages("Node 0, zone   Normal\n  pages free     1000\n"), None);
    assert_eq!(cpu_list_pages("    cpu: 0\n              count: x\n"), None);
}

#[test]
fn touching_512_mib_lowers_available_by_about_that_and_freeing_it_gives_it_back() {
    const MIB: i128 = 1 << 20;
    const SIZE: usize = 512 << 20;
    // Other processes on the host take and give back memory meanwhile: a few tries, each well under
    // a second, and the first inside the band passes. Every try is printed when none does, with `available` alone beside it.
    let mut tries = Vec::new();
    for _ in 0..3 {
        let before = Reading::take();
        let block = own::Touched::new(SIZE);
        let during = Reading::take();
        drop(block);
        let after = Reading::take();
        let (fell, rose) = ((before.sum() - during.sum()) / MIB, (after.sum() - during.sum()) / MIB);
        if (256..=768).contains(&fell) && (256..=768).contains(&rose) {
            return;
        }
        let raw = ((before.available - during.available) / MIB, (after.available - during.available) / MIB);
        tries.push(((fell, rose), raw));
    }
    panic!("available plus per-CPU free pages fell and rose by (MiB), available alone beside it: {tries:?}, not about 512");
}

/// `vm_stat`'s counts in pages, by line name. It is the system's own reader of `host_statistics64`, and as a
/// platform binary not rate-limited. It prints once and exits; nextest's time limit stops it otherwise.
#[cfg(target_os = "macos")]
fn vm_stat() -> impl Fn(&str) -> u64 {
    let out = std::process::Command::new("/usr/bin/vm_stat").output().expect("vm_stat runs");
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).expect("vm_stat prints text");
    move |name| {
        let line = text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':'));
        let n = line.unwrap_or_else(|| panic!("no {name:?} in {text}")).trim().trim_end_matches('.');
        n.parse().unwrap_or_else(|_| panic!("{name:?} is {n:?}"))
    }
}

/// A test can't have its own memory compressed on a release kernel (README), so what the compressor
/// holds is checked against the system's own reader instead of being moved.
#[cfg(target_os = "macos")]
#[test]
fn the_parts_agree_with_vm_stat_run_between_two_readings() {
    // Other processes move pages meanwhile: a value may lie this far outside the two readings.
    const SLACK: u64 = 128 << 20;
    let page = sys::page_size().unwrap();
    let mut tries = Vec::new();
    for _ in 0..3 {
        let before = memory().unwrap();
        let vm_stat = vm_stat();
        let after = memory().unwrap();
        let near = |slack: u64, part: fn(&Memory) -> Option<u64>, name: &str| {
            let (a, b, theirs) = (part(&before).unwrap(), part(&after).unwrap(), vm_stat(name) * page);
            (a.min(b).saturating_sub(slack)..=a.max(b) + slack).contains(&theirs)
        };
        let occupied = vm_stat("Pages occupied by compressor") * page;
        let agree = [
            // The compressor is quiet without memory pressure, so its count is the same to the page.
            near(0, |m| m.compressed_stored, "Pages stored in compressor"),
            // The compressed bytes are in the compressor's pages, and fill a good part of them.
            (occupied / 8..=occupied).contains(&before.compressed.unwrap().min(after.compressed.unwrap())),
            near(SLACK, |m| m.anonymous, "Anonymous pages"),
            near(SLACK, |m| m.file_backed, "File-backed pages"),
            near(SLACK, |m| m.speculative, "Pages speculative"),
            near(SLACK, |m| m.purgeable, "Pages purgeable"),
        ];
        if agree == [true; 6] {
            return;
        }
        tries.push((agree, before, after));
    }
    panic!("stored, compressed, anonymous, file-backed, speculative, purgeable: {tries:#?}");
}

#[cfg(target_os = "macos")]
#[test]
fn the_free_percentage_agrees_with_memory_pressure() {
    let out = std::process::Command::new("/usr/bin/memory_pressure").arg("-Q").output().expect("memory_pressure runs");
    let text = String::from_utf8(out.stdout).expect("memory_pressure prints text");
    let theirs = text.lines().find_map(|l| l.strip_prefix("System-wide memory free percentage: ")?.strip_suffix('%'));
    let theirs: u8 = theirs.unwrap_or_else(|| panic!("no percentage in {text}")).parse().unwrap();
    let ours = memory().unwrap().free_percent.unwrap();
    // It moves by a point or two while other processes run.
    assert!(ours.abs_diff(theirs) <= 10, "{ours}, memory_pressure says {theirs}");
}

#[cfg(target_os = "macos")]
#[test]
fn touching_512_mib_raises_anonymous_by_about_that_and_freeing_it_lowers_it() {
    const SIZE: usize = 512 << 20;
    let anonymous = || i128::from(memory().unwrap().anonymous.unwrap());
    // As for `available` above: a few tries, for what other processes do meanwhile.
    let mut tries = Vec::new();
    for _ in 0..3 {
        let before = anonymous();
        let block = own::Touched::new(SIZE);
        let during = anonymous();
        drop(block);
        let after = anonymous();
        let moved = ((during - before) >> 20, (during - after) >> 20);
        if (256..=768).contains(&moved.0) && (256..=768).contains(&moved.1) {
            return;
        }
        tries.push(moved);
    }
    panic!("anonymous rose and fell by (MiB) {tries:?}, not about 512");
}

#[cfg(target_os = "macos")]
#[test]
fn a_sysctl_that_is_missing_or_of_another_size_is_none() {
    let read = |name| sys::Named::new(name).read();
    assert_eq!(read(c"vm.no_such_count"), None, "no such name");
    assert_eq!(read(c"kern.ostype"), None, "\"Darwin\", 7 bytes");
    assert_eq!(read(c"kern.version"), None, "longer than 8 bytes");
    // A failed call leaves the length it was given: that isn't an answer of 8 zero bytes.
    assert_eq!(sys::number(&mut [libc::CTL_VM, i32::MAX]), None, "no such number");
    // The second read goes by the number the first one resolved.
    let memsize = sys::Named::new(c"hw.memsize");
    let page = sys::Named::new(c"vm.pagesize");
    for _ in 0..2 {
        assert_eq!(memsize.read(), Some(own::physical_memory()), "8 bytes");
        assert_eq!(page.read(), sys::page_size().ok(), "4 bytes; the kernel's size, under Rosetta too");
    }
}

#[test]
fn the_cpu_limit_agrees_with_std() {
    let l = cpu_limit().unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(l, CgroupLimit { limit: None, whole_path: true });
        return;
    }
    let Some(q) = l.limit else { return };
    assert!(q.cores > 0.0 && (q.cores - q.quota.as_secs_f64() / q.period.as_secs_f64()).abs() < 1e-9, "{q:?}");
    // std reads the same quota files (under /sys/fs/cgroup) and takes the whole cores of the
    // smallest, at least one, as a bound.
    let std = std::thread::available_parallelism().unwrap().get();
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a positive quota of a few cores")]
    let whole = (q.cores.floor() as usize).max(1);
    assert!(std <= whole, "std says {std}, the quota is {q:?}");
}

#[test]
fn the_cpuset_holds_the_cores_std_counts() {
    let l = cpuset().unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(l, CgroupLimit { limit: None, whole_path: true });
        return;
    }
    let Some(set) = l.limit else { return };
    let ids: Vec<u32> = cpu_times().unwrap().cores().iter().map(|c| c.id).collect();
    assert!(set.cpus.iter().all(|c| ids.contains(c)), "{set:?}, online {ids:?}");
    // std counts this process's affinity, which is within the cpuset.
    let std = std::thread::available_parallelism().unwrap().get();
    assert!(std <= set.cpus.len(), "std says {std}, the cpuset is {set:?}");
}

#[test]
fn the_soft_limit_and_the_swap_limit_are_read() {
    let high = memory_high().unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(high, CgroupLimit { limit: None, whole_path: true });
        assert_eq!(swap_limit().unwrap(), CgroupLimit { limit: None, whole_path: true });
        return;
    }
    assert!(high.limit.is_none_or(|h| h.available <= h.high));
    match swap_limit() {
        Ok(l) => assert!(l.limit.is_none_or(|s| s.available <= s.max)),
        // The memory controller is on cgroup v1: no limit on swap alone.
        Err(e) => assert!(matches!(e, Error::NoCgroupV2(_)), "{e}"),
    }
}

#[test]
fn touching_memory_lowers_what_the_memory_limit_leaves() {
    const MIB: i128 = 1 << 20;
    const SIZE: usize = 128 << 20;
    let l = memory_limit().unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(l, CgroupLimit { limit: None, whole_path: true });
        return;
    }
    // Without a limit there is nothing to lower; with too little room the block can't be touched.
    let Some(m) = l.limit else { return };
    assert!(m.available <= m.max, "{m:?}");
    if m.available < 4 * SIZE as u64 {
        return;
    }
    let available = || i128::from(memory_limit().unwrap().limit.unwrap().available);
    // Other tests in the cgroup take and give back memory meanwhile: a few tries.
    let mut tries = Vec::new();
    for _ in 0..3 {
        let before = available();
        let block = own::Touched::new(SIZE);
        let during = available();
        drop(block);
        let after = available();
        let (fell, rose) = ((before - during) / MIB, (after - during) / MIB);
        if (64..=192).contains(&fell) && (64..=192).contains(&rose) {
            return;
        }
        tries.push((fell, rose));
    }
    panic!("the cgroup's available fell and rose by {tries:?} MiB, not about 128");
}

#[test]
fn more_threads_spinning_than_cores_show_as_cpu_pressure() {
    if cfg!(target_os = "macos") {
        assert!(matches!(pressure(), Err(Error::Unsupported)) && matches!(cgroup_pressure(), Err(Error::Unsupported)));
        return;
    }
    if !std::path::Path::new("/proc/pressure/cpu").exists() {
        // PSI is off: unknown, an error, not zero.
        assert!(pressure().is_err());
        return;
    }
    let (host, cgroup) = (pressure().unwrap(), cgroup_pressure().unwrap());
    let threads = 2 * cores().unwrap() + 1;
    let cpu_before = own::cpu_time();
    let spinners = Spinners::start(threads);
    let start = Instant::now();
    // A quarter of a second of CPU per core, or 20 s on a host too busy to give it.
    while own::cpu_time().saturating_sub(cpu_before) < Duration::from_millis(250) * u32::try_from(cores().unwrap()).unwrap() {
        assert!(start.elapsed() < Duration::from_secs(20), "the spinners got no CPU");
        wait(Duration::from_millis(50));
    }
    let (host_after, cgroup_after) = (pressure().unwrap(), cgroup_pressure().unwrap());
    drop(spinners);
    // More runnable threads than cores: some were always waiting for one.
    assert!(host_after.cpu.some.total > host.cpu.some.total, "{host:?} then {host_after:?}");
    assert!(cgroup_after.cpu.some.total > cgroup.cpu.some.total, "{cgroup:?} then {cgroup_after:?}");
    for p in [host_after, cgroup_after] {
        assert!(p.memory.full.is_some() && p.io.full.is_some(), "{p:?}");
    }
}
