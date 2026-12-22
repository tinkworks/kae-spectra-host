//! Every system call this crate makes that Rust's standard library doesn't: the only module with
//! `unsafe`. Each wrapper is safe to call and returns plain values.
#![expect(unsafe_code, reason = "the FFI boundary: Mach, sysctl and getloadavg on macOS, sysconf on both")]

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_os = "macos")]
pub(crate) use darwin::*;
#[cfg(target_os = "linux")]
pub(crate) use linux::*;

/// Logical cores online (`_SC_NPROCESSORS_ONLN`), or `None` if sysconf gives none.
pub(crate) fn online_cores() -> Option<u64> {
    // SAFETY: sysconf takes any name and returns -1 for one it doesn't know.
    let v = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    u64::try_from(v).ok().filter(|&v| v > 0)
}

#[cfg(target_os = "macos")]
mod darwin {
    use std::ffi::{CStr, c_int, c_void};
    use std::mem::size_of;
    use std::sync::OnceLock;

    use super::{AtomicU64, cached};
    use crate::vmstat::Swap;

    unsafe extern "C" {
        /// libc deprecates its own copies of these for the `mach2` crate.
        fn mach_host_self() -> libc::mach_port_t;
        static mach_task_self_: libc::mach_port_t;
        /// libc has no copy.
        fn host_page_size(host: libc::host_t, out: *mut libc::vm_size_t) -> libc::kern_return_t;
    }

    /// The host port, asked once: each `mach_host_self` call adds a reference to the send right.
    fn host() -> libc::host_t {
        static HOST: OnceLock<libc::host_t> = OnceLock::new();
        // SAFETY: mach_host_self has no preconditions and returns this task's host port.
        *HOST.get_or_init(|| unsafe { mach_host_self() })
    }

    /// Frees the array `host_processor_info` maps into this task, however the read ends.
    struct Mapped {
        addr: libc::vm_address_t,
        size: libc::vm_size_t,
    }

    impl Drop for Mapped {
        fn drop(&mut self) {
            // SAFETY: `addr` and `size` are the region host_processor_info mapped into this task, freed
            // once, here; mach_task_self_ is set before main and never changes.
            let _ = unsafe { libc::vm_deallocate(mach_task_self_, self.addr, self.size) };
        }
    }

    /// Each processor's `cpu_ticks` (`PROCESSOR_CPU_LOAD_INFO`): user, system, idle and nice ticks of
    /// `kern.clockrate`'s `hz`, in processor order. `Err` holds the failed call's `kern_return_t`, or
    /// -1 for an answer of the wrong shape.
    pub(crate) fn cpu_load() -> Result<Vec<[u32; 4]>, c_int> {
        let mut processors: libc::natural_t = 0;
        let mut info: libc::processor_info_array_t = std::ptr::null_mut();
        let mut ints: libc::mach_msg_type_number_t = 0;
        // SAFETY: the three out-pointers are valid and writable; on success the kernel maps an array of
        // `ints` integer_t into this task at `info`, which `Mapped` frees.
        let kr =
            unsafe { libc::host_processor_info(host(), libc::PROCESSOR_CPU_LOAD_INFO, &raw mut processors, &raw mut info, &raw mut ints) };
        if kr != libc::KERN_SUCCESS {
            return Err(kr);
        }
        let len = usize::try_from(ints).map_err(|_| -1)?;
        if info.is_null() {
            return Err(-1);
        }
        let _mapped = Mapped { addr: info as libc::vm_address_t, size: len.checked_mul(size_of::<libc::integer_t>()).ok_or(-1)? };
        // SAFETY: on success `info` points to `ints` initialized integer_t, mapped until `_mapped` drops
        // at the end of this function, after the copy below.
        let all = unsafe { std::slice::from_raw_parts(info.cast_const(), len) };
        let states = usize::try_from(libc::CPU_STATE_MAX).map_err(|_| -1)?;
        if states != 4 || Some(len) != usize::try_from(processors).ok().and_then(|p| p.checked_mul(states)) {
            return Err(-1);
        }
        Ok(all.as_chunks::<4>().0.iter().map(|c| c.map(libc::integer_t::cast_unsigned)).collect())
    }

    /// `struct clockinfo` of `kern.clockrate`; libc has no copy.
    #[repr(C)]
    struct ClockInfo {
        hz: c_int,
        tick: c_int,
        tickadj: c_int,
        stathz: c_int,
        profhz: c_int,
    }

    /// The scheduler's ticks a second (`kern.clockrate`'s `hz`, 100 on Apple Silicon and Intel), the
    /// unit of `cpu_ticks`. Read once it succeeds; `None` if the sysctl fails or gives no positive
    /// rate, and asked again on the next call.
    pub(crate) fn hz() -> Option<u64> {
        static HZ: AtomicU64 = AtomicU64::new(0);
        cached(&HZ, || {
            let mut info = ClockInfo { hz: 0, tick: 0, tickadj: 0, stathz: 0, profhz: 0 };
            sysctl(&mut [libc::CTL_KERN, libc::KERN_CLOCKRATE], &mut info).then(|| u64::try_from(info.hz).ok()).flatten()
        })
    }

    /// Reads the sysctl `mib` into `out`; `true` if it succeeded and wrote exactly `size_of::<T>()`
    /// bytes.
    fn sysctl<T>(mib: &mut [c_int], out: &mut T) -> bool {
        sysctl_into(mib, out) == Some(size_of::<T>())
    }

    /// Reads the sysctl `mib` into `out` and gives the number of bytes written, `None` if it failed (an
    /// answer longer than `T` fails). `T` is made only of integers, so any bytes are a value of it.
    fn sysctl_into<T>(mib: &mut [c_int], out: &mut T) -> Option<usize> {
        let depth = libc::c_uint::try_from(mib.len()).ok()?;
        let mut len: libc::size_t = size_of::<T>();
        // SAFETY: `mib` holds `depth` valid ints; `out` is a writable `T` of `len` bytes and the kernel
        // writes at most that, of a type made only of integers; nothing is set (null new value, size 0).
        let rc = unsafe {
            libc::sysctl(mib.as_mut_ptr(), depth, std::ptr::from_mut(out).cast::<c_void>(), &raw mut len, std::ptr::null_mut(), 0)
        };
        (rc == 0).then_some(len)
    }

    /// Physical memory in bytes (`hw.memsize`).
    pub(crate) fn memsize() -> Option<u64> {
        let mut v = 0_u64;
        sysctl(&mut [libc::CTL_HW, libc::HW_MEMSIZE], &mut v).then_some(v).filter(|&v| v > 0)
    }

    /// The swap files (`vm.swapusage`): total and used bytes, 0 when nothing is swapped out.
    pub(crate) fn swap() -> Option<Swap> {
        let mut v = libc::xsw_usage { xsu_total: 0, xsu_avail: 0, xsu_used: 0, xsu_pagesize: 0, xsu_encrypted: 0 };
        sysctl(&mut [libc::CTL_VM, libc::VM_SWAPUSAGE], &mut v).then_some(Swap {
            total: v.xsu_total,
            used: v.xsu_used,
            encrypted: v.xsu_encrypted != 0,
        })
    }

    /// The size of the pages the `vm.page_*` sysctls count (`host_page_size`, the kernel's: 16 KiB on
    /// Apple Silicon, under Rosetta too, where `vm_page_size` says 4 KiB).
    /// Read once it succeeds; `Err` holds the `kern_return_t`, or -1 for a size of 0.
    pub(crate) fn page_size() -> Result<u64, c_int> {
        static PAGE: AtomicU64 = AtomicU64::new(0);
        let mut code = -1;
        cached(&PAGE, || {
            let mut size: libc::vm_size_t = 0;
            // SAFETY: `size` is a valid, writable vm_size_t, the one out-parameter.
            code = unsafe { host_page_size(host(), &raw mut size) };
            (code == libc::KERN_SUCCESS).then(|| u64::try_from(size).ok()).flatten()
        })
        .ok_or(if code == libc::KERN_SUCCESS { -1 } else { code })
    }

    /// A count or level the kernel keeps live, by its sysctl name: fresh on every [`Named::read`],
    /// unlike `host_statistics64`, which answers a third-party process's rapid calls with counts it
    /// gave before. The name is resolved to its number once, as a read by number costs less than half
    /// of one by name; the kernel's own sysctls keep their number until it restarts.
    pub(crate) struct Named {
        name: &'static CStr,
        /// The number's ints and how many there are, once resolved.
        mib: OnceLock<([c_int; 4], usize)>,
    }

    impl Named {
        pub(crate) const fn new(name: &'static CStr) -> Self {
            Self { name, mib: OnceLock::new() }
        }

        /// `None` if the name is missing (asked again on the next call) or the number has more than 4
        /// ints.
        fn mib(&self) -> Option<([c_int; 4], usize)> {
            if let Some(&mib) = self.mib.get() {
                return Some(mib);
            }
            let mut mib = [0; 4];
            let mut depth: libc::size_t = mib.len();
            // SAFETY: `name` is NUL-terminated; `mib` is writable for `depth` ints and at most that many
            // are written.
            let rc = unsafe { libc::sysctlnametomib(self.name.as_ptr(), mib.as_mut_ptr(), &raw mut depth) };
            (rc == 0 && (1..=mib.len()).contains(&depth)).then(|| *self.mib.get_or_init(|| (mib, depth)))
        }

        /// The value now; `None` if the name is missing, the call fails, or the answer is not 4 or 8
        /// bytes long.
        pub(crate) fn read(&self) -> Option<u64> {
            let (mut mib, depth) = self.mib()?;
            number(mib.get_mut(..depth)?)
        }
    }

    /// The sysctl `mib` as a number of 4 or 8 bytes; `None` if it fails or has another length.
    pub(crate) fn number(mib: &mut [c_int]) -> Option<u64> {
        let mut buf = [0_u8; 8];
        match sysctl_into(mib, &mut buf)? {
            4 => Some(u64::from(u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]))),
            8 => Some(u64::from_ne_bytes(buf)),
            _ => None,
        }
    }

    /// The 1, 5 and 15-minute load averages (`getloadavg`), or `None` if it gives fewer than three.
    pub(crate) fn loadavg() -> Option<[f64; 3]> {
        let mut avg = [0.0_f64; 3];
        // SAFETY: `avg` has room for the 3 doubles asked for.
        let n = unsafe { libc::getloadavg(avg.as_mut_ptr(), 3) };
        (n == 3).then_some(avg)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{AtomicU64, cached};

    /// Clock ticks a second (`_SC_CLK_TCK`, `USER_HZ`), the unit of `/proc/stat`'s counters. Read once
    /// it succeeds, asked again after a failure.
    pub(crate) fn clock_ticks_per_second() -> Option<u64> {
        static HZ: AtomicU64 = AtomicU64::new(0);
        cached(&HZ, || {
            // SAFETY: sysconf takes any name and returns -1 for one it doesn't know.
            let v = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
            u64::try_from(v).ok().filter(|&v| v > 0)
        })
    }
}

/// `cache`'s value once `read` gave one: a positive number. A `None` (or 0) is not kept, so the next
/// call asks again; two threads may both ask the first time, and they get the same answer.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn cached(cache: &AtomicU64, read: impl FnOnce() -> Option<u64>) -> Option<u64> {
    match cache.load(Ordering::Relaxed) {
        0 => {
            let v = read().filter(|&v| v > 0)?;
            cache.store(v, Ordering::Relaxed);
            Some(v)
        }
        v => Some(v),
    }
}

/// The calling process as libc sees it, for the live tests to compare with.
#[cfg(test)]
pub(crate) mod own {
    use std::time::Duration;

    /// Anonymous memory this process maps and writes, unmapped on drop: mmap and munmap directly, so
    /// that the pages go back to the kernel at once and no allocator keeps them for the next request
    /// (macOS's malloc does).
    pub(crate) struct Touched {
        addr: *mut libc::c_void,
        len: usize,
    }

    impl Touched {
        /// Maps `len` bytes and writes one byte in every 4 KiB, so each page (4 or 16 KiB) is resident.
        pub(crate) fn new(len: usize) -> Self {
            // SAFETY: a new private anonymous mapping at an address the kernel picks; no file, no fixed
            // address, so nothing else in this process is touched.
            let addr = unsafe {
                libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0)
            };
            assert_ne!(addr, libc::MAP_FAILED, "mmap of {len} bytes");
            // SAFETY: the mapping is `len` bytes, readable and writable, and this struct owns it until drop.
            let bytes = unsafe { std::slice::from_raw_parts_mut(addr.cast::<u8>(), len) };
            for (i, b) in bytes.iter_mut().enumerate().step_by(4096) {
                *b = u8::try_from(i >> 12 & 0x7f).expect("7 bits") | 1;
            }
            std::hint::black_box(bytes);
            Self { addr, len }
        }
    }

    impl Drop for Touched {
        fn drop(&mut self) {
            // SAFETY: `addr` and `len` are the mapping `new` made, unmapped once, here.
            let rc = unsafe { libc::munmap(self.addr, self.len) };
            assert_eq!(rc, 0, "munmap");
        }
    }

    /// Physical memory in bytes: `sysconf`'s physical pages times its page size.
    pub(crate) fn physical_memory() -> u64 {
        // SAFETY: sysconf takes any name and returns -1 for one it doesn't know.
        let pages = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) };
        u64::try_from(pages).unwrap() * page_size()
    }

    /// The page size in bytes (`sysconf(_SC_PAGESIZE)`), the unit of `/proc/zoneinfo`'s counts.
    pub(crate) fn page_size() -> u64 {
        // SAFETY: sysconf takes any name and returns -1 for one it doesn't know.
        let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        u64::try_from(size).unwrap()
    }

    /// User plus system CPU time of this process, every thread (`getrusage(RUSAGE_SELF)`).
    pub(crate) fn cpu_time() -> Duration {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        // SAFETY: `usage` is a zeroed, writable rusage, the struct getrusage fills.
        let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
        assert_eq!(rc, 0, "getrusage");
        // SAFETY: getrusage succeeded and filled the struct, which holds only integers.
        let usage = unsafe { usage.assume_init() };
        let tv = |t: libc::timeval| {
            Duration::from_secs(u64::try_from(t.tv_sec).unwrap()) + Duration::from_micros(u64::try_from(t.tv_usec).unwrap())
        };
        tv(usage.ru_utime) + tv(usage.ru_stime)
    }
}
