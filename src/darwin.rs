//! macOS: each processor's ticks from `host_processor_info(PROCESSOR_CPU_LOAD_INFO)`, the load from
//! `getloadavg`, the memory and its pressure from live sysctls (src/vmstat.rs).

use crate::sys::Named;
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

static FREE: Named = Named::new(c"vm.page_free_count");
static EXTERNAL: Named = Named::new(c"vm.page_pageable_external_count");
static PURGEABLE: Named = Named::new(c"vm.page_purgeable_count");
static INTERNAL: Named = Named::new(c"vm.page_pageable_internal_count");
static SPECULATIVE: Named = Named::new(c"vm.page_speculative_count");
static COMPRESSED_BYTES: Named = Named::new(c"vm.compressor_bytes_used");
static STORED: Named = Named::new(c"vm.compressor_segment_pages_compressed");
static PRESSURE_LEVEL: Named = Named::new(c"kern.memorystatus_vm_pressure_level");
static FREE_PERCENT: Named = Named::new(c"kern.memorystatus_level");

pub(crate) fn memory() -> Result<Memory, Error> {
    let page = sys::page_size().map_err(|code| Error::Mach { call: "host_page_size", code })?;
    let counts = vmstat::Counts {
        free: FREE.read(),
        external: EXTERNAL.read(),
        purgeable: PURGEABLE.read(),
        internal: INTERNAL.read(),
        speculative: SPECULATIVE.read(),
        compressed_bytes: COMPRESSED_BYTES.read(),
        stored: STORED.read(),
        swap: sys::swap(),
        pressure_level: PRESSURE_LEVEL.read(),
        free_percent: FREE_PERCENT.read(),
    };
    let total = sys::memsize().ok_or(Error::System("sysctl hw.memsize"))?;
    vmstat::memory(&counts, page, total).map_err(|reason| Error::Parse { file: "the vm.page_* sysctls", reason })
}
