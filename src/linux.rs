//! Linux: the cpu lines of `/proc/stat` and `/proc/loadavg` (src/procstat.rs), `/proc/meminfo`
//! (src/meminfo.rs), this process's cgroup v2 (src/cgroup.rs) and the pressure files (src/psi.rs).

use std::fs;

use crate::cgroup::{self, Controller, Place};
use crate::ticks::{Counters, Ticks, Width};
use crate::{CgroupLimit, CpuQuota, Error, LoadAverage, Memory, MemoryLimit, Pressure, Psi, meminfo, procstat, psi, sys};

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

pub(crate) fn cpu_limit() -> Result<CgroupLimit<CpuQuota>, Error> {
    cgroup::cpu_limit(&place(Some(Controller::Cpu))?, &|p| fs::read(p))
}

pub(crate) fn memory_limit() -> Result<CgroupLimit<MemoryLimit>, Error> {
    cgroup::memory_limit(&place(Some(Controller::Memory))?, &|p| fs::read(p))
}

pub(crate) fn pressure() -> Result<Psi, Error> {
    let host = |file: &'static str| psi::parse(&read(file)?).map_err(|reason| Error::Parse { file, reason });
    Ok(Psi { cpu: host("/proc/pressure/cpu")?, memory: host("/proc/pressure/memory")?, io: host("/proc/pressure/io")? })
}

pub(crate) fn cgroup_pressure() -> Result<Psi, Error> {
    let dir = place(None)?.leaf();
    let file = |name: &str| -> Result<Pressure, Error> {
        let file = dir.join(name);
        let raw = fs::read(&file).map_err(|source| Error::CgroupRead { file: file.clone(), source })?;
        psi::parse(&raw).map_err(|reason| Error::CgroupParse { file, reason })
    };
    Ok(Psi { cpu: file("cpu.pressure")?, memory: file("memory.pressure")?, io: file("io.pressure")? })
}

/// This process's cgroup v2 directory.
fn place(controller: Option<Controller>) -> Result<Place, Error> {
    cgroup::place(&read("/proc/self/cgroup")?, &read("/proc/self/mountinfo")?, controller)
}

fn read(file: &'static str) -> Result<Vec<u8>, Error> {
    fs::read(file).map_err(|source| Error::Read { file, source })
}
