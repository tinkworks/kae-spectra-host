//! The host's CPU load and memory for macOS and Linux: every core's user, nice, system and idle time
//! (and Linux's iowait, irq, softirq and steal), the busy cores between two readings, the online
//! cores, the load average, the memory available and, on macOS, how much is compressed and the
//! kernel's pressure level. From `host_processor_info`, `getloadavg` and live sysctls on macOS,
//! `/proc/stat`, `/proc/loadavg` and `/proc/meminfo` on Linux. On Linux also the cgroup limits on
//! this process ([`cpu_limit`], [`cpuset`], [`memory_limit`], [`memory_high`], [`swap_limit`]) and the
//! pressure stall information ([`pressure`], [`cgroup_pressure`]).
//!
//! ```
//! # fn main() -> Result<(), kae_spectra_host::Error> {
//! let before = kae_spectra_host::cpu_times()?;
//! // ... a second later, say:
//! let after = kae_spectra_host::cpu_times()?;
//! let busy = after.busy_since(&before);
//! assert!(busy.busy >= 0.0 && busy.busy <= busy.cores as f64);
//! let cores = kae_spectra_host::cores()?;
//! let load = kae_spectra_host::load_average()?;
//! let memory = kae_spectra_host::memory()?;
//! assert!(memory.available.is_none_or(|a| a <= memory.total));
//! # let _ = (cores, load);
//! # Ok(())
//! # }
//! ```

#[cfg(any(target_os = "linux", test))]
mod cgroup;
#[cfg(target_os = "macos")]
mod darwin;
mod error;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", test))]
mod meminfo;
#[cfg(any(target_os = "linux", test))]
mod procstat;
#[cfg(any(target_os = "linux", test))]
mod psi;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod sys;
mod ticks;
#[cfg(any(target_os = "macos", test))]
mod vmstat;

use std::time::{Duration, Instant};

pub use error::Error;

/// Time spent in each state, from boot: one core's, or the host's total.
///
/// `iowait`, `irq`, `softirq` and `steal` are Linux's (since 2.6.11); macOS keeps only the first four,
/// and they are `None` there. Linux's `guest` and `guest_nice` are already in `user` and `nice`.
///
/// macOS counts each state of each core in 32 bits, which wrap at 2^32 ticks: 497 days of one state at
/// 100 Hz. A core's `Times` then starts again from zero, and the host's total, their sum, drops.
/// [`CpuTimes::busy_since`] reads a counter that went back as one that wrapped once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Times {
    /// Running user code at normal priority.
    pub user: Duration,
    /// Running user code at lowered priority (`nice`).
    pub nice: Duration,
    /// Running the kernel.
    pub system: Duration,
    /// Doing nothing.
    pub idle: Duration,
    /// Idle while I/O was outstanding (Linux).
    pub iowait: Option<Duration>,
    /// Serving interrupts (Linux).
    pub irq: Option<Duration>,
    /// Serving softirqs (Linux).
    pub softirq: Option<Duration>,
    /// Taken by the hypervisor for other guests (Linux in a VM).
    pub steal: Option<Duration>,
}

impl Times {
    /// `idle` plus `iowait`: time the core could have run something.
    pub fn idle_all(&self) -> Duration {
        self.idle.saturating_add(self.iowait.unwrap_or_default())
    }

    /// Every other state: user, nice, system, irq, softirq and steal. Steal counts as busy: the core
    /// was not this host's to use.
    pub fn busy(&self) -> Duration {
        [self.irq, self.softirq, self.steal]
            .into_iter()
            .flatten()
            .fold(self.user.saturating_add(self.nice).saturating_add(self.system), Duration::saturating_add)
    }
}

/// One core's times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Core {
    /// The core's number: the processor index on macOS, `N` of `/proc/stat`'s `cpuN` on Linux, where
    /// an offline core has no line and leaves a gap.
    pub id: u32,
    /// Its time in each state.
    pub times: Times,
}

/// Every online core's times at one moment, from [`cpu_times`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuTimes {
    total: Times,
    cores: Vec<Core>,
    counters: ticks::Counters,
    taken: Instant,
}

impl CpuTimes {
    /// The host's total: the sum over cores on macOS, `/proc/stat`'s `cpu` line on Linux.
    pub fn total(&self) -> &Times {
        &self.total
    }

    /// Each core, in id order.
    pub fn cores(&self) -> &[Core] {
        &self.cores
    }

    /// When it was read.
    pub fn taken(&self) -> Instant {
        self.taken
    }

    /// The busy cores from `earlier` to this reading: busy core-seconds per wall second.
    ///
    /// Each core's share is its busy ticks ([`Times::busy`]) over all its ticks, so the sum is in
    /// `[0, cores]` whatever the tick rate. The cores compared are those in both readings whose
    /// counters moved forward by no more than the interval allows and by at least one tick; the others
    /// are counted in [`BusyCores::left_out`]. Readings closer than a tick (10 ms at 100 Hz) compare no
    /// core. On macOS a counter is 32 bits ([`Times`]) and is compared modulo 2^32: one that went back
    /// wrapped once, which the interval bound tells from a reset.
    pub fn busy_since(&self, earlier: &CpuTimes) -> BusyCores {
        ticks::busy(&earlier.counters, &self.counters, self.taken.saturating_duration_since(earlier.taken))
    }
}

/// How many cores were busy between two readings, from [`CpuTimes::busy_since`].
///
/// With cores left out, `busy` counts only the cores compared, an undercount of the host's; with
/// none compared (`cores == 0`) it is 0. Treat `cores == 0` as no sample, not as an idle host.
#[derive(Debug, Clone, PartialEq)]
pub struct BusyCores {
    /// Busy core-seconds per wall second, in `[0, cores]`.
    pub busy: f64,
    /// The cores compared, the bound of `busy`.
    pub cores: usize,
    /// Each core compared, in id order.
    pub per_core: Vec<CoreBusy>,
    /// Wall time between the readings.
    pub interval: Duration,
    /// Cores in either reading that were not compared: only in one (a core came or went online), a
    /// counter that reset, or no tick between the readings.
    pub left_out: usize,
}

/// One core's busy share between two readings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoreBusy {
    /// [`Core::id`].
    pub id: u32,
    /// In `[0, 1]`.
    pub busy: f64,
}

/// The run queue averaged over 1, 5 and 15 minutes: runnable threads on macOS, runnable and
/// uninterruptible ones on Linux.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoadAverage {
    /// Over 1 minute.
    pub one: f64,
    /// Over 5 minutes.
    pub five: f64,
    /// Over 15 minutes.
    pub fifteen: f64,
}

/// The host's memory, in bytes, from [`memory`].
///
/// `available` is what can be handed out without swapping or compressing anything: on Linux the
/// kernel's `MemAvailable`; on macOS free pages plus the file cache plus purgeable memory, which is
/// the physical memory less Activity Monitor's "Memory Used" (app memory, wired and compressed) less
/// the few pages the VM doesn't manage (README).
///
/// A part is `None` when the platform has no such count or it could not be read, never 0 for unknown.
/// On macOS a part that reads as more than `total` is `None` too, but `free` or `available` above
/// `total` fails the reading.
///
/// More fields may come, so outside this crate a `Memory` can't be built with a struct literal:
/// for a test's fixture, change a `Memory::default()` (total 0, everything else unknown).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Memory {
    /// Physical memory: `hw.memsize` on macOS, `MemTotal` on Linux (less what the kernel reserved).
    pub total: u64,
    /// What can be handed out without swapping or compressing, in `[0, total]`. `None` when a count
    /// it is made of could not be read (on macOS one of `vm.page_free_count`,
    /// `vm.page_pageable_external_count` and `vm.page_purgeable_count`): unknown, not zero. A caller
    /// that admits work on it then admits on CPU alone.
    pub available: Option<u64>,
    /// Pages nothing uses: `vm.page_free_count` on macOS (speculative pages left out), `MemFree` on
    /// Linux.
    pub free: Option<u64>,
    /// Pages not used lately, the first to reclaim: Linux's `Inactive` (`None` on macOS, whose
    /// `inactive_count` no sysctl gives, only the rate-limited `host_statistics64`).
    pub inactive: Option<u64>,
    /// Pages that can't be paged out (`None` on both: Linux has no such count, and macOS's
    /// `wire_count` comes only from the rate-limited `host_statistics64`).
    pub wired: Option<u64>,
    /// RAM the compressed data takes: `vm.compressor_bytes_used` on macOS, Linux's `Zswap` (5.19 and
    /// later, with zswap built in). macOS's leaves out the gaps in the compressor's own pages, so it
    /// is lower than `vm_stat`'s "Pages occupied by compressor" (README).
    pub compressed: Option<u64>,
    /// Swap in use: `vm.swapusage`'s used on macOS, `SwapTotal - SwapFree` on Linux.
    pub swap_used: Option<u64>,
    /// What the compressed data was before compression, in RAM or swapped out, so it can be more than
    /// `total`: `vm.compressor_segment_pages_compressed` (macOS 15 and later; `None` on Linux).
    pub compressed_stored: Option<u64>,
    /// Anonymous pages that can be compressed or swapped, `purgeable` ones included:
    /// `vm.page_pageable_internal_count` (`None` on Linux).
    pub anonymous: Option<u64>,
    /// File-backed pages, the file cache, `speculative` ones included:
    /// `vm.page_pageable_external_count` (`None` on Linux).
    pub file_backed: Option<u64>,
    /// File pages read ahead and not used yet: `vm.page_speculative_count` (`None` on Linux).
    pub speculative: Option<u64>,
    /// Anonymous pages their owner lets the kernel drop: `vm.page_purgeable_count` (`None` on Linux).
    pub purgeable: Option<u64>,
    /// The size of the swap files, which macOS grows as it needs them: `vm.swapusage`'s total
    /// (`None` on Linux).
    pub swap_total: Option<u64>,
    /// Whether the swap files are encrypted: `vm.swapusage` (`None` on Linux).
    pub swap_encrypted: Option<bool>,
    /// The kernel's own view of memory pressure: `kern.memorystatus_vm_pressure_level` (`None` on
    /// Linux, which has no such level).
    pub pressure_level: Option<PressureLevel>,
    /// The kernel's percentage of memory still free or reclaimable, compressible memory included, 0 to
    /// 100: `kern.memorystatus_level`, `memory_pressure`'s "free percentage" (`None` on Linux).
    pub free_percent: Option<u8>,
}

/// macOS's memory pressure level (`kern.memorystatus_vm_pressure_level`), the one apps are told of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PressureLevel {
    /// 1: no pressure.
    Normal,
    /// 2: the kernel asks processes to give memory back.
    Warning,
    /// 4: the kernel is short of memory.
    Critical,
    /// A number this crate doesn't know, as the kernel gave it. Neither normal nor critical: unknown.
    Other(u32),
}

/// A cgroup limit on this process, from [`cpu_limit`], [`cpuset`], [`memory_limit`], [`memory_high`] or
/// [`swap_limit`].
///
/// A limit set on a cgroup holds for every cgroup below it, so the cgroups from this process's up to
/// the highest one visible are read, and `limit` is the smallest. A cgroup whose controller is not
/// enabled (no `cpu.max` or `memory.max` file) sets none. A file that can't be read is an
/// [`Error`], never `None`. `None` is "no limit on the cgroups visible": only with `whole_path` is it
/// "no limit". Each call reads one kind of limit: a cgroup with only a `memory.high` has none for
/// [`memory_limit`].
#[derive(Debug, Clone, PartialEq)]
pub struct CgroupLimit<T> {
    /// The smallest limit on this process's cgroup or a visible one above it; `None` when none of them
    /// sets one. Always `None` on macOS, which has no cgroups.
    pub limit: Option<T>,
    /// Whether the cgroups read go up to the root. `false` when the highest cgroup visible is not the
    /// root: in a cgroup namespace (a container's `/sys/fs/cgroup`, where this process's cgroup shows
    /// as `/`) or when only a subtree of the hierarchy is mounted. A limit set above it is then not
    /// seen, and `limit` is the smallest of those visible. `true` on macOS.
    pub whole_path: bool,
}

/// A CPU bandwidth limit: `cpu.max`, `quota` of CPU time in every `period` of wall time. On cgroup v1
/// `cpu.cfs_quota_us` and `cpu.cfs_period_us`.
#[derive(Debug, Clone, PartialEq)]
pub struct CpuQuota {
    /// `quota / period`: the cores' worth of time the cgroup may use, a fraction when the quota is
    /// less than one period (`0.5`) or not a whole number of them (`1.5`). It is time, not cores:
    /// 1.5 can run on all the cores at once, a third of the time each.
    pub cores: f64,
    /// CPU time the cgroup and those below it may use in a period.
    pub quota: Duration,
    /// The period.
    pub period: Duration,
    /// The cgroup that sets it, as `/proc/self/cgroup` names cgroups (relative to this process's
    /// cgroup namespace).
    pub cgroup: String,
}

/// A memory limit: `memory.max`, and what the limits from this process's cgroup up leave.
///
/// `memory.max` limits memory, not swap: past it the kernel reclaims, then swaps anonymous memory out
/// if it can (`memory.swap.max` limits that), then kills. `available` is, like [`Memory::available`],
/// what can be taken without swapping or killing. Take the smaller of the two to admit work.
///
/// On cgroup v1 the files are `memory.limit_in_bytes` and `memory.usage_in_bytes`, and `memory.stat`'s
/// `total_cache` and `total_inactive_file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryLimit {
    /// The smallest `memory.max` from this process's cgroup up, in bytes.
    pub max: u64,
    /// `memory.current` of the cgroup that sets `max`: what it and every cgroup below it use, page
    /// cache included.
    pub current: u64,
    /// The page cache in `current`, tmpfs and shared memory included: `memory.stat`'s `file`.
    pub file: u64,
    /// The file pages not used lately, `memory.stat`'s `inactive_file`: the kernel reclaims them first
    /// when the cgroup reaches its limit. Pages given back with `MADV_FREE` count here and not in `file`.
    pub inactive_file: u64,
    /// What can still be charged before a limit is reached, in `[0, max]`: the least, over every
    /// cgroup from this process's up that sets a `memory.max`, of `memory.max - (memory.current -
    /// inactive_file)`. A larger limit above can leave less than `max`, when other cgroups under it use
    /// it. The active page cache counts as used, unlike in `MemAvailable`. Don't add `file -
    /// inactive_file` for it: that has tmpfs and shared memory in it, which can't be dropped.
    pub available: u64,
    /// The cgroup that sets `max`, as `/proc/self/cgroup` names cgroups.
    pub cgroup: String,
}

/// A soft memory limit, from [`memory_high`]: above `memory.high` the kernel throttles the cgroup's
/// processes and reclaims hard, but kills nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MemoryHigh {
    /// The smallest `memory.high` from this process's cgroup up, in bytes.
    pub high: u64,
    /// `memory.current` of the cgroup that sets `high`, as [`MemoryLimit::current`].
    pub current: u64,
    /// What can still be charged before a cgroup is throttled, in `[0, high]`: the least any
    /// `memory.high` on the way up leaves, counted as [`MemoryLimit::available`] is.
    pub available: u64,
    /// The cgroup that sets `high`, as `/proc/self/cgroup` names cgroups.
    pub cgroup: String,
}

/// A limit on swap, from [`swap_limit`]: `memory.swap.max`. At 0 the cgroup can't swap, so its anonymous
/// memory can't be reclaimed at `memory.max`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SwapLimit {
    /// The smallest `memory.swap.max` from this process's cgroup up, in bytes.
    pub max: u64,
    /// `memory.swap.current` of the cgroup that sets `max`: the swap it and every cgroup below it use.
    pub current: u64,
    /// What can still be swapped out before a limit is reached, in `[0, max]`: the least any
    /// `memory.swap.max` on the way up leaves. The host may have less swap free.
    pub available: u64,
    /// The cgroup that sets `max`, as `/proc/self/cgroup` names cgroups.
    pub cgroup: String,
}

/// The cores a cpuset leaves this process, from [`cpuset`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Cpuset {
    /// The cores' numbers ([`Core::id`]), ascending and never empty: every online core when no cpuset
    /// narrows them.
    pub cpus: Vec<u32>,
    /// The cgroup it was read from, as `/proc/self/cgroup` names cgroups: this process's, or on cgroup v2
    /// the nearest above it with the `cpuset` controller. The one that narrowed it may be higher.
    pub cgroup: String,
}

/// Pressure stall information (PSI) for the CPU, memory and I/O, from [`pressure`] or
/// [`cgroup_pressure`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Psi {
    /// Time runnable tasks waited for a CPU.
    pub cpu: Pressure,
    /// Time tasks waited for memory: reclaim, swap-in, refaulting the page cache.
    pub memory: Pressure,
    /// Time tasks waited for I/O.
    pub io: Pressure,
}

/// The stalls on one resource.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pressure {
    /// Time at least one task was stalled.
    pub some: Stalls,
    /// Time every non-idle task was stalled at once. `None` for the CPU before Linux 5.13; for the
    /// host's CPU (`/proc/pressure/cpu`) the kernel reports it as zero, being undefined.
    pub full: Option<Stalls>,
}

/// A stall line of a pressure file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stalls {
    /// The share of the last 10 seconds stalled, in percent, `[0, 100]`.
    pub avg10: f64,
    /// Over the last 60 seconds.
    pub avg60: f64,
    /// Over the last 300 seconds.
    pub avg300: f64,
    /// The time stalled since boot (since the cgroup was made, for a cgroup's).
    pub total: Duration,
}

/// Every online core's times now.
pub fn cpu_times() -> Result<CpuTimes, Error> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let taken = Instant::now();
        #[cfg(target_os = "macos")]
        let (total, counters) = darwin::counters()?;
        #[cfg(target_os = "linux")]
        let (total, counters) = linux::counters()?;
        let hz = counters.hz;
        let times = |t: &ticks::Ticks| ticks::times(t, hz).ok_or(Error::System("the tick rate"));
        let cores = counters.cores.iter().map(|(id, t)| Ok(Core { id: *id, times: times(t)? })).collect::<Result<_, Error>>()?;
        Ok(CpuTimes { total: times(&total)?, cores, counters, taken })
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err(Error::Unsupported)
}

/// Logical cores online now (`sysconf(_SC_NPROCESSORS_ONLN)`). On macOS and glibc, unlike
/// [`std::thread::available_parallelism`], not narrowed by this process's affinity or cgroup. musl's
/// `sysconf` counts the affinity mask (`sched_getaffinity`), so there it is narrowed by affinity,
/// though still not by a cgroup's quota: [`cpu_limit`] gives that.
pub fn cores() -> Result<usize, Error> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return sys::online_cores().and_then(|n| usize::try_from(n).ok()).ok_or(Error::System("sysconf(_SC_NPROCESSORS_ONLN)"));
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err(Error::Unsupported)
}

/// The 1, 5 and 15-minute load averages.
pub fn load_average() -> Result<LoadAverage, Error> {
    #[cfg(target_os = "macos")]
    return darwin::load_average();
    #[cfg(target_os = "linux")]
    return linux::load_average();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err(Error::Unsupported)
}

/// The host's memory now, in a container too: [`memory_limit`] gives a cgroup's limit.
pub fn memory() -> Result<Memory, Error> {
    #[cfg(target_os = "macos")]
    return darwin::memory();
    #[cfg(target_os = "linux")]
    return linux::memory();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err(Error::Unsupported)
}

/// The CPU bandwidth limit on this process: the smallest `cpu.max` of its cgroup and those above it
/// ([`CgroupLimit`]), or cgroup v1's quota where the `cpu` controller is on v1. It doesn't change [`cores`], which stays the cores online. On macOS there are
/// no cgroups: `limit` is `None` and `whole_path` is `true`.
///
/// An error when the limit is unknown: a cgroup that can't be found under a mount of its hierarchy, or a
/// file that can't be read or parsed.
pub fn cpu_limit() -> Result<CgroupLimit<CpuQuota>, Error> {
    #[cfg(target_os = "linux")]
    return linux::cpu_limit();
    #[cfg(target_os = "macos")]
    return Ok(CgroupLimit { limit: None, whole_path: true });
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err(Error::Unsupported)
}

/// The memory limit on this process: the smallest `memory.max` of its cgroup and those above it,
/// or `memory.limit_in_bytes` where the `memory` controller is on cgroup v1, and what they leave ([`MemoryLimit`]). It doesn't change [`memory`], which stays the host's. On
/// macOS there are no cgroups: `limit` is `None` and `whole_path` is `true`.
///
/// An error when the limit is unknown, as for [`cpu_limit`].
pub fn memory_limit() -> Result<CgroupLimit<MemoryLimit>, Error> {
    #[cfg(target_os = "linux")]
    return linux::memory_limit();
    #[cfg(target_os = "macos")]
    return Ok(CgroupLimit { limit: None, whole_path: true });
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err(Error::Unsupported)
}

/// The soft memory limit on this process: the smallest `memory.high` of its cgroup and those above it, and
/// what they leave ([`MemoryHigh`]). A cgroup may have it without a `memory.max`, so it is a call beside
/// [`memory_limit`]. Cgroup v1 has no such limit: `limit` is `None` there, as on macOS.
///
/// An error when the limit is unknown, as for [`cpu_limit`].
pub fn memory_high() -> Result<CgroupLimit<MemoryHigh>, Error> {
    #[cfg(target_os = "linux")]
    return linux::memory_high();
    #[cfg(target_os = "macos")]
    return Ok(CgroupLimit { limit: None, whole_path: true });
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err(Error::Unsupported)
}

/// The limit on the swap this process's cgroup uses: the smallest `memory.swap.max` of it and those above
/// it, and what they leave ([`SwapLimit`]). On macOS there are no cgroups: `limit` is `None` and
/// `whole_path` is `true`.
///
/// An error when the limit is unknown, as for [`cpu_limit`], and where the `memory` controller is on
/// cgroup v1, which limits only memory and swap together.
pub fn swap_limit() -> Result<CgroupLimit<SwapLimit>, Error> {
    #[cfg(target_os = "linux")]
    return linux::swap_limit();
    #[cfg(target_os = "macos")]
    return Ok(CgroupLimit { limit: None, whole_path: true });
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err(Error::Unsupported)
}

/// The cores this process's cpuset leaves it ([`Cpuset`]): `cpuset.cpus.effective`, or
/// `cpuset.effective_cpus` where the `cpuset` controller is on cgroup v1. The cpusets above are counted in
/// it, those not visible too. `limit` is `None` when no visible cgroup has the controller, and on macOS.
/// A process's affinity can narrow it further: [`std::thread::available_parallelism`] counts both.
///
/// An error when the cpuset is unknown, as for [`cpu_limit`].
pub fn cpuset() -> Result<CgroupLimit<Cpuset>, Error> {
    #[cfg(target_os = "linux")]
    return linux::cpuset();
    #[cfg(target_os = "macos")]
    return Ok(CgroupLimit { limit: None, whole_path: true });
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err(Error::Unsupported)
}

/// The host's pressure: `/proc/pressure/cpu`, `memory` and `io` (Linux 4.20 and later, with PSI on).
/// An error when PSI is off (`psi=0`, or a kernel built without it) or a file can't be read: unknown,
/// not zero. [`Error::Unsupported`] on macOS, which has no such measure.
pub fn pressure() -> Result<Psi, Error> {
    #[cfg(target_os = "linux")]
    return linux::pressure();
    #[cfg(not(target_os = "linux"))]
    Err(Error::Unsupported)
}

/// The pressure of this process's cgroup v2 and those below it: its `cpu.pressure`, `memory.pressure`
/// and `io.pressure`. An error as for [`pressure`], or when the cgroup can't be found, or its
/// pressure files are off (`cgroup.pressure` set to 0). [`Error::Unsupported`] on macOS.
pub fn cgroup_pressure() -> Result<Psi, Error> {
    #[cfg(target_os = "linux")]
    return linux::cgroup_pressure();
    #[cfg(not(target_os = "linux"))]
    Err(Error::Unsupported)
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[expect(clippy::cast_precision_loss, reason = "core counts in floats")]
mod live;
