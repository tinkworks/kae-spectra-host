# kae-spectra-host

The host's CPU load and memory for macOS and Linux: busy and idle time per core, from `host_processor_info` and
`/proc/stat`, and the memory available, from the `vm.page_*` sysctls and `/proc/meminfo`. On Linux, also the
cgroup v2 limits on this process (`cpu.max`, `memory.max`) and the pressure stall information (PSI).

A library, `kae_spectra_host`, with one dependency (`libc`). It is not on crates.io: depend on a git revision.

```toml
kae-spectra-host = { git = "https://github.com/tinkworks/kae-spectra-host", rev = "<sha>" }
```

```rust
let before = kae_spectra_host::cpu_times()?;     // every online core's times, and the total
// ... a second later:
let after = kae_spectra_host::cpu_times()?;
let busy = after.busy_since(&before);            // busy.busy: busy cores, in [0, busy.cores]
let cores = kae_spectra_host::cores()?;          // logical cores online
let load = kae_spectra_host::load_average()?;    // load.one, load.five, load.fifteen
let memory = kae_spectra_host::memory()?;        // memory.total, memory.available (an Option), in bytes
let cpu = kae_spectra_host::cpu_limit()?;        // cpu.limit: the smallest cpu.max quota, None for none
let mem = kae_spectra_host::memory_limit()?;     // mem.limit: the smallest memory.max and what is left
let psi = kae_spectra_host::pressure()?;         // psi.cpu.some.avg10, ...: /proc/pressure; cgroup_pressure(): the cgroup's
```

`Times` has `user`, `nice`, `system` and `idle` as `Duration`s, and on Linux `iowait`, `irq`, `softirq`
and `steal`. `idle_all()` is idle plus iowait; `busy()` is the rest, steal included.

`busy_since` gives each core's busy ticks over all its ticks, so `busy` is busy core-seconds per wall
second and never leaves `[0, cores]`. A core is compared only when it is in both readings and its
counters moved forward by at least one tick and by no more than the interval allows; the others are
counted in `left_out`. That covers a core that came or went online, a counter that reset, and
readings closer than a tick.

| | macOS | Linux |
|---|---|---|
| Per core | `host_processor_info(PROCESSOR_CPU_LOAD_INFO)` | the `cpuN` lines of `/proc/stat` |
| Total | the sum over cores | the `cpu` line |
| Tick | `kern.clockrate`'s `hz` (100) | `sysconf(_SC_CLK_TCK)` (100) |
| Counters | 32 bits: a wrap is read across | 64 bits; one that goes back (`iowait`) is read as unchanged |
| `cores()` | `sysconf(_SC_NPROCESSORS_ONLN)` | the same, not narrowed by affinity or cgroups (on musl, narrowed by affinity) |
| Load average | `getloadavg` | `/proc/loadavg` |

## Memory

`memory()` gives `total` and `available` in bytes, and the parts: `free`, `inactive`, `wired`,
`compressed` and `swap_used`, `None` where a platform has no such count. `available` is what can be
handed out without swapping or compressing anything, the number to admit work on. It is `None` when
a count it is made of could not be read: unknown, not zero, and a caller that admits work on it then
admits on CPU alone.

| | macOS | Linux |
|---|---|---|
| `total` | `hw.memsize` | `MemTotal` |
| `available` | `vm.page_free_count + vm.page_pageable_external_count + vm.page_purgeable_count`, in pages | `MemAvailable` (before 3.14: `MemFree + Buffers + Cached + SReclaimable - Shmem`) |
| `free` | `vm.page_free_count` | `MemFree` |
| `inactive` | `None` | `Inactive` |
| `wired` | `None` | `None` |
| `compressed` | `None` | `Zswap` (5.19 and later, with zswap) |
| `swap_used` | `vm.swapusage`'s used | `SwapTotal - SwapFree` |

macOS's counts are pages of `host_page_size` (16 KiB on Apple Silicon), read with `sysctlbyname` on
every call. They are live. `host_statistics64(HOST_VM_INFO64)`, which `vm_stat` uses, is
rate-limited for an unentitled process: after a few rapid calls it returns the counts it gave
before, for about a second, and a process started meanwhile gets them too. That is why `memory()`
doesn't use it, and why `inactive`, `wired` and `compressed`, which only it gives, are `None` on
macOS. The three counts are read one after another, not as one snapshot, so a page that moved
between two reads can be counted twice or not at all: a few pages against millions, accepted.

`vm.page_free_count` is the free pages without the speculative ones (file pages read ahead), the
same as `vm_stat`'s "Pages free"; the speculative pages are file-backed and in
`vm.page_pageable_external_count`, so they count once. `available` is pages the kernel hands out by
taking a free one, dropping a file page or dropping a purgeable one. Activity Monitor's "Memory Used"
is app memory (`internal - purgeable`) plus wired plus compressed; what it leaves is its "Cached
Files" (`external + purgeable`), the free pages and a few pages the VM doesn't manage, so
`available` is the first two. Inactive anonymous pages are left out: to reclaim one the kernel
compresses or swaps it. `memory_pressure`'s "free percentage" (`kern.memorystatus_level`) counts all
anonymous pages in, as compressible, and is higher.

On 2026-12-21 at 05:20 UTC, on the machine below, the sysctls and then `vm_stat` read the same file
cache and purgeable pages to the page (1,225,419 and 1,225,420; 56,498) and free pages 145 apart
(5,567,563 and 5,567,418, 2.3 MiB), what moved between the two commands.

```bash
sysctl vm.page_free_count vm.page_pageable_external_count vm.page_purgeable_count && vm_stat
```

On Linux, `MemFree` and `MemAvailable` count the buddy allocator's free pages, not the ones on the
per-CPU free lists. Since Linux 6.7 the kernel lets a CPU's list grow while it frees many pages, so
right after a process frees memory (a build that exits), `available` can stay lower than what was
freed for a few seconds, until the lists drain. `/proc/zoneinfo` shows each list's `count`. This was
reasoned from the kernel and a CI log (the live test's numbers on ubuntu-26.04), not reproduced on a
Linux machine.

## Cgroup limits and pressure

`cores()` and `memory()` give the host, in a container too. A cgroup's limits are separate calls, so
callers see both:

- `cpu_limit()`: the smallest `cpu.max` quota, as `cores` (quota over period, `1.5` or `0.5`: time, not
  whole cores), `quota`, `period` and the cgroup that sets it.
- `memory_limit()`: the smallest `memory.max` (`max`), the `memory.current` of the cgroup that sets it,
  its page cache (`file`, tmpfs and shared memory included, and `inactive_file`), and `available`: the least any `memory.max` on the way up
  leaves, counting `inactive_file` as free, the kernel's first to reclaim.
- `pressure()`: `/proc/pressure/cpu`, `memory` and `io`; `cgroup_pressure()`: the cgroup's
  `cpu.pressure`, `memory.pressure` and `io.pressure`. Each has `some` and `full` (`None` for the CPU
  before 5.13) with `avg10`, `avg60`, `avg300` in percent and `total`.

To admit work, take the smaller of `cores()` and `cpu_limit`'s cores, and of `memory().available` and
`memory_limit`'s `available`. None of these sees a CPU affinity or a cpuset (`docker run --cpuset-cpus`):
take `std::thread::available_parallelism` into account too.

A limit holds for its cgroup and every cgroup below it, so every cgroup from this process's up to the
highest one visible is read and the smallest limit wins. `available` is the least any of them leaves:
a larger limit above can leave less when other cgroups under it use it.

| Case | Answer |
|---|---|
| `max` in `cpu.max` or `memory.max` | No limit there |
| A cgroup without the file (its parent doesn't enable the controller) | No limit there |
| The process in the root cgroup (the root has no limit files) | `limit: None`, `whole_path: true` |
| A cgroup namespace with its own cgroup2 mount (the path shows as `/`) | The limits from `/` down, `whole_path: false` |
| A cgroup namespace on the host's mount (mountinfo's root is `/../..`) | An error: the cgroup can't be found |
| The `cpu` or `memory` controller on cgroup v1 (a v1 or hybrid host) | An error: v1 is not read |
| A file that is there but can't be read or parsed | An error |
| PSI off (`psi=0`, or `0` written to the cgroup's `cgroup.pressure`) | An error from the pressure call |
| `memory.current` above `memory.max` (a limit just lowered) | `available: 0` |
| `memory.high`, `cpuset.cpus` | Not read: a cgroup with only a `memory.high` has `limit: None`, though the kernel throttles it above that |
| Swap | Not in `available`. Past `memory.max` the kernel reclaims, swaps anonymous memory out as far as `memory.swap.max` allows, then kills |
| macOS | `cpu_limit` and `memory_limit`: `limit: None`, `whole_path: true` (no cgroups); the pressure calls: `Error::Unsupported` |

`limit: None` means no limit on the cgroups visible; with `whole_path: false` there may be one above
them. What can't be read is an `Error`, never `None` and never zero. The cgroup and the mount come from
`/proc/self/cgroup` and `/proc/self/mountinfo`, not from a fixed `/sys/fs/cgroup`; of several mounts that
hold the cgroup, the one that shows the most cgroups above it. `whole_path` is `false` when the highest cgroup visible has a `cgroup.events` file,
which only the root lacks: a limit set above it is not seen. That is a container in its own cgroup
namespace, whose limit is usually set on its root.

On 2026-12-22 between 19:00 and 19:40 UTC, on the machine of the Linux costs below, in a scope made
with the command below, `limits` printed `2 cores (200ms of 100ms)` and `max=1024` MiB, each set by
the scope, with `whole_path=true`; with `CPUQuota=50%`, `0.5 cores`. Outside a scope it found the
3,555 MiB `memory.max` of the slice above this process's cgroup. Moved into the root cgroup (`echo $$
> /sys/fs/cgroup/cgroup.procs`), it printed no limit, `whole_path=true`, and the same pressure for the
cgroup as for the host. Run with `unshare --cgroup --mount` in the scope, with cgroup2 mounted again
inside, it printed the scope's limits as set by `/`, with `whole_path=false`; without the new mount,
an error. With `0` written to the scope's `cgroup.pressure`, `cgroup_pressure` was an error (its
`cpu.pressure` gone) and `pressure` read. The tests pass in the scope too.

```bash
cargo build --release --example limits
systemd-run --scope -p CPUQuota=200% -p MemoryMax=1G target/release/examples/limits
systemd-run --scope -p CPUQuota=150% -p MemoryMax=1G cargo nextest run
```

## Cost

One sample (`cpu_times` and `busy_since`) on macOS costs **4.1 µs of CPU** on 16 cores, 85% of it in
the kernel. Measured on 2026-12-21 at 03:55 UTC on an Apple M3 Max, macOS 26.6.2, 1-minute load about
5, three runs of 200,000 samples (0.81 to 0.84 s user plus system, 4.0 to 4.2 µs a sample):

```bash
cargo build --release --example sample_cost && /usr/bin/time -p target/release/examples/sample_cost 200000
```

At 1 Hz that is about 4 ppm of one core.

One `memory()` on macOS takes **about 15 µs** when read once a second, as a daemon does, and 7.6 µs
as the one call of a fresh process. Measured on 2026-12-21 between 05:18 and 05:20 UTC on the same
M3 Max, macOS 26.6.2, 1-minute load about 6, wall time around each call:

- One process, 30 readings 1 s apart: the first 6.9 µs, the other 29 a median of 15.0 µs and at
  most 62.3 µs. A reading after a second asleep finds the caches cold.
- 30 fresh processes 1.1 s apart, one reading each: a median of 7.6 µs, 6.1 to 20.4 µs.
- Back to back, 200,000 readings, three runs: 2.6 µs of wall time and 0.51 to 0.52 s of user plus
  system time (2.6 µs of CPU a reading, 84% in the kernel). That is the warm floor.

```bash
cargo build --release --example memory_cost
target/release/examples/memory_cost 30 1000
for i in $(seq 30); do target/release/examples/memory_cost 1 0; sleep 1.1; done
/usr/bin/time -p target/release/examples/memory_cost 200000
```

At 1 Hz that is about 15 ppm of one core.

On Linux, each call reads files. One sample costs **46 to 51 µs of CPU**, one `memory()` **42 to 57
µs**, 70 to 75% of it in the kernel. Measured on 2026-12-22 between 19:31 and 19:34 UTC on a KVM
virtual machine with 4 vCPUs of an Intel Xeon at 2.40 GHz, Linux 6.1, Ubuntu 22.04, 1-minute load
1 to 1.5, three runs of 200,000 back to back (bash's `time -p`, user plus system: 9.19 to 10.27 s and
8.34 to 11.39 s).

The new calls, in a scope three cgroups deep (`systemd-run`, below), three runs of 20,000 back to back,
wall time a call: `cpu_limit` **259 to 416 µs**, `memory_limit` **378 to 388 µs**, `pressure` **73 to
86 µs**, `cgroup_pressure` **288 to 353 µs**. CPU time was the wall time (23.1 to 25.1 s of user plus
system over 23.5 to 25.4 s), about 80% in the kernel. `cgroup_pressure` reads the files `pressure`
reads, and also `/proc/self/cgroup` and `/proc/self/mountinfo` to find the cgroup, as every cgroup
call does on every call. Those two are the 200 to 280 µs between them. `memory_limit` reads `memory.max` at each level, and
`memory.current` and `memory.stat` where one is set.

```bash
cargo build --release --example sample_cost --example memory_cost --example limits
time -p target/release/examples/sample_cost 200000
time -p target/release/examples/memory_cost 200000
time -p systemd-run --scope -q -p CPUQuota=200% -p MemoryMax=1G target/release/examples/limits 20000
```

At 1 Hz the four new calls take about 1 ms, 0.1% of one core, on that machine.
