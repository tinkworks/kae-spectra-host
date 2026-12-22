//! The host's CPU load and memory for macOS and Linux: every core's user, nice, system and idle time
//! (and Linux's iowait, irq, softirq and steal), the busy cores between two readings, the online
//! cores, the load average, the memory available and, on macOS, how much is compressed and the
//! kernel's pressure level. From `host_processor_info`, `getloadavg` and live sysctls on macOS,
//! `/proc/stat`, `/proc/loadavg` and `/proc/meminfo` on Linux.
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

#[cfg(target_os = "macos")]
mod darwin;
mod error;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", test))]
mod meminfo;
#[cfg(any(target_os = "linux", test))]
mod procstat;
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
/// though still not by a cgroup's quota.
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

/// The host's memory now.
pub fn memory() -> Result<Memory, Error> {
    #[cfg(target_os = "macos")]
    return darwin::memory();
    #[cfg(target_os = "linux")]
    return linux::memory();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err(Error::Unsupported)
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[expect(clippy::cast_precision_loss, reason = "core counts in floats")]
mod live;
