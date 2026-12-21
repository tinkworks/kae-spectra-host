//! Linux: the cpu lines of `/proc/stat` and `/proc/loadavg` (src/procstat.rs), `/proc/meminfo`
//! (src/meminfo.rs).

use std::fs;

use crate::ticks::{Counters, Ticks, Width};
use crate::{Error, LoadAverage, Memory, meminfo, procstat, sys};

/// The host's total (the `cpu` line) and every online core's counters (`cpuN`), by core id.
pub(crate) fn counters() -> Result<(Ticks, Counters), Error> {
    let hz = sys::clock_ticks_per_second().ok_or(Error::System("sysconf(_SC_CLK_TCK)"))?;
    let raw = read("/proc/stat")?;
    let (total, cores) = procstat::parse_stat(&raw).map_err(|reason| Error::Parse { file: "/proc/stat", reason })?;
    Ok((total, Counters { hz, width: Width::U64, cores }))
}

pub(crate) fn load_average() -> Result<LoadAverage, Error> {
    let raw = read("/proc/loadavg")?;
    procstat::parse_loadavg(&raw).map_err(|reason| Error::Parse { file: "/proc/loadavg", reason })
}

pub(crate) fn memory() -> Result<Memory, Error> {
    let raw = read("/proc/meminfo")?;
    meminfo::parse(&raw).map_err(|reason| Error::Parse { file: "/proc/meminfo", reason })
}

fn read(file: &'static str) -> Result<Vec<u8>, Error> {
    fs::read(file).map_err(|source| Error::Read { file, source })
}
