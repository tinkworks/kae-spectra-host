//! The host's CPU load for macOS and Linux: every core's user, nice, system and idle time (and Linux's
//! iowait, irq, softirq and steal), the busy cores between two readings, the online cores and the
//! load average. From `host_processor_info` and `getloadavg` on macOS, `/proc/stat` and
//! `/proc/loadavg` on Linux.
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
mod procstat;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod sys;
mod ticks;

use std::time::{Duration, Instant};

pub use error::Error;

/// Time spent in each state, from boot: one core's, or the host's total.
///
/// `iowait`, `irq`, `softirq` and `steal` are Linux's (since 2.6.11); macOS keeps only the first four,
/// and they are `None` there. Linux's `guest` and `guest_nice` are already in `user` and `nice`.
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
    /// counters moved forward (across a wrap of macOS's 32-bit counters too) by no more than the
    /// interval allows and by at least one tick; the others are counted in
    /// [`BusyCores::left_out`]. Readings closer than a tick (10 ms at 100 Hz) compare no core.
    pub fn busy_since(&self, earlier: &CpuTimes) -> BusyCores {
        ticks::busy(&earlier.counters, &self.counters, self.taken.saturating_duration_since(earlier.taken))
    }
}

/// How many cores were busy between two readings, from [`CpuTimes::busy_since`].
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

/// Logical cores online now (`sysconf(_SC_NPROCESSORS_ONLN)`). Unlike
/// [`std::thread::available_parallelism`], not narrowed by this process's affinity or cgroup.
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

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[expect(clippy::cast_precision_loss, reason = "core counts in floats")]
mod live;
