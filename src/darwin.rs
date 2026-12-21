//! macOS: each processor's ticks from `host_processor_info(PROCESSOR_CPU_LOAD_INFO)`, the load from
//! `getloadavg`, the memory from `host_statistics64(HOST_VM_INFO64)` (src/vmstat.rs).

use crate::ticks::{Counters, IDLE, NICE, SYSTEM, Ticks, USER, Width};
use crate::{Error, LoadAverage, Memory, sys, vmstat};

/// The host's total (the sum over processors) and every processor's counters, by processor index.
pub(crate) fn counters() -> Result<(Ticks, Counters), Error> {
    let hz = sys::hz().ok_or(Error::System("sysctl kern.clockrate"))?;
    let load = sys::cpu_load().map_err(|code| Error::Mach { call: "host_processor_info", code })?;
    if load.is_empty() {
        return Err(Error::Mach { call: "host_processor_info", code: -1 });
    }
    let mut total = Ticks { v: [0; 8], n: 4 };
    let mut cores = Vec::with_capacity(load.len());
    for (id, cpu) in (0_u32..).zip(&load) {
        // Mach's order is user, system, idle, nice (CPU_STATE_*).
        let mut t = Ticks { v: [0; 8], n: 4 };
        for (state, at) in
            [(libc::CPU_STATE_USER, USER), (libc::CPU_STATE_SYSTEM, SYSTEM), (libc::CPU_STATE_IDLE, IDLE), (libc::CPU_STATE_NICE, NICE)]
        {
            let state = usize::try_from(state).map_err(|_| Error::Mach { call: "host_processor_info", code: -1 })?;
            t.v[at] = u64::from(cpu[state]);
            total.v[at] = total.v[at].saturating_add(t.v[at]);
        }
        cores.push((id, t));
    }
    Ok((total, Counters { hz, width: Width::U32, cores }))
}

pub(crate) fn load_average() -> Result<LoadAverage, Error> {
    let [one, five, fifteen] = sys::loadavg().ok_or(Error::System("getloadavg"))?;
    Ok(LoadAverage { one, five, fifteen })
}

pub(crate) fn memory() -> Result<Memory, Error> {
    let page = sys::page_size().map_err(|code| Error::Mach { call: "host_page_size", code })?;
    let pages = sys::vm_pages().map_err(|code| Error::Mach { call: "host_statistics64", code })?;
    let total = sys::memsize().ok_or(Error::System("sysctl hw.memsize"))?;
    let swap = sys::swap_used().ok_or(Error::System("sysctl vm.swapusage"))?;
    vmstat::memory(&pages, page, total, swap).map_err(|reason| Error::Parse { file: "host_statistics64", reason })
}
