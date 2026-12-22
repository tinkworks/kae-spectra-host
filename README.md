# kae-spectra-host

The host's CPU load and memory for macOS and Linux: busy and idle time per core, from `host_processor_info` and
`/proc/stat`, and the memory available, from live sysctls and `/proc/meminfo`; on macOS also the
compressed memory and the kernel's pressure level.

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

`memory()` gives `total` and `available` in bytes, and the parts in the table, `None` where a platform
has no such count or it could not be read, never 0 for unknown. `available` is what can be handed out
without swapping or compressing anything, the number to admit work on. It is `None` when a count it is
made of could not be read, and a caller that admits work on it then admits on CPU alone.

| | macOS | Linux |
|---|---|---|
| `total` | `hw.memsize` | `MemTotal` |
| `available` | `vm.page_free_count + vm.page_pageable_external_count + vm.page_purgeable_count`, in pages | `MemAvailable` (before 3.14: `MemFree + Buffers + Cached + SReclaimable - Shmem`) |
| `free` | `vm.page_free_count` | `MemFree` |
| `inactive` | `None`: no sysctl has it | `Inactive` |
| `wired` | `None`: no sysctl has it | `None` |
| `compressed` | `vm.compressor_bytes_used`, in bytes | `Zswap` (5.19 and later, with zswap) |
| `swap_used` | `vm.swapusage`'s used | `SwapTotal - SwapFree` |
| `compressed_stored` | `vm.compressor_segment_pages_compressed`, in pages (macOS 15 and later) | `None` |
| `anonymous` | `vm.page_pageable_internal_count`, in pages | `None` |
| `file_backed` | `vm.page_pageable_external_count`, in pages | `None` |
| `speculative` | `vm.page_speculative_count`, in pages | `None` |
| `purgeable` | `vm.page_purgeable_count`, in pages | `None` |
| `swap_total`, `swap_encrypted` | `vm.swapusage` | `None` |
| `pressure_level` | `kern.memorystatus_vm_pressure_level`: 1 `Normal`, 2 `Warning`, 4 `Critical` | `None` |
| `free_percent` | `kern.memorystatus_level`, 0 to 100 | `None` |

`Memory` is `#[non_exhaustive]`: more fields may come. Reading fields is unaffected; code outside this
crate can't build one with a struct literal (change a `Memory::default()` instead) and needs `..` in a
pattern.

On macOS, a sysctl that is missing, fails or answers with a size other than 4 or 8 bytes gives `None`.
So does a part above `total` (`compressed_stored` may be: it counts what was swapped out too), more swap
used than there is, and a percentage above 100. `free` or `available` above `total` is an `Error`: work
is admitted on it. A pressure level other than 1, 2 and 4 is `PressureLevel::Other` with its number:
unknown, not normal.

macOS's counts are pages of `host_page_size` (16 KiB on Apple Silicon), read with `sysctlbyname` on
every call. They are live, and need no root. `host_statistics64(HOST_VM_INFO64)`, which `vm_stat` uses,
is rate-limited for every process that isn't one of Apple's own (a "platform binary", as `vm_stat` is):
the kernel answers 2 to 10 calls a second, a number it draws anew each time, counted over all those
processes together, and gives the rest the last answer until the second is over (`rate_limit_host_statistics`
in [xnu](https://github.com/apple-oss-distributions/xnu)'s `osfmk/kern/host.c`, in macOS 11's source
and in 26's). On 2026-12-22 on the machine below, 60 calls about 28 ms apart, with 16 MiB touched before each,
got 10 fresh answers, then the same one for 0.75 s, then 6 fresh ones, then the same one again;
`vm.page_free_count` moved every time. A process started right after got the old answer too. That is
why `memory()` doesn't use it, and why `inactive` and `wired`, which no sysctl gives, are `None` on macOS.
The counts are read one after another, not as one snapshot, so a page that moved between two reads can be
counted twice or not at all: a few pages against millions, accepted.

`vm.page_free_count` is the free pages without the speculative ones (file pages read ahead), the
same as `vm_stat`'s "Pages free"; the speculative pages are file-backed and in
`vm.page_pageable_external_count`, so they count once. `available` is pages the kernel hands out by
taking a free one, dropping a file page or dropping a purgeable one. Activity Monitor's "Memory Used"
is app memory (`internal - purgeable`) plus wired plus compressed; what it leaves is its "Cached
Files" (`external + purgeable`), the free pages and a few pages the VM doesn't manage, so
`available` is the first two. Inactive anonymous pages are left out: to reclaim one the kernel
compresses or swaps it. `memory_pressure`'s "free percentage" (`kern.memorystatus_level`) counts all
anonymous pages in, as compressible, and is higher.

`compressed` is the compressed data itself, the segments in RAM only. The pages the compressor holds
(`vm_stat`'s "Pages occupied by compressor", Activity Monitor's "Compressed") also have gaps between the
data, and no sysctl counts them: on 2026-12-22 `compressed` was 515,883,008 bytes and the pages
575,012,864, 11% more. `compressed_stored` is what that data was before, `vm_stat`'s "Pages stored in
compressor", so `compressed_stored / compressed` is how well it compresses, as long as nothing is
swapped out. `anonymous`, `file_backed` and `speculative` are `vm_stat`'s "Anonymous pages",
"File-backed pages" and "Pages speculative", the first two less the pages on per-CPU queues.
The sysctls, `vm_stat` and `memory_pressure -Q`, one right after the other on 2026-12-22 at 19:30 UTC
on the machine below:

| | sysctl | tool |
|---|---|---|
| `compressed_stored` | 95,234 pages | 95,234 |
| `anonymous` | 905,524 pages | 907,280 |
| `file_backed` | 537,179 pages | 537,207 |
| `speculative` | 88,125 pages | 88,149 |
| `purgeable` | 8,390 pages | 8,390 |
| `free_percent` | 96 | 96% |

`footprint` shows single processes' memory and has no count of the compressor's.

Since when, from xnu's source: `vm.compressor_bytes_used` and `kern.memorystatus_vm_pressure_level` are in
OS X 10.9's and in 26's; `vm.page_pageable_internal_count` and `vm.page_speculative_count` are in macOS
10.13's; `vm.compressor_segment_pages_compressed` is in 15.0's and
not in 14.6's. None is compiled for one processor only. On Intel a page is 4 KiB. This was run on Apple
Silicon only, not on an Intel Mac or an older macOS.

**No test makes the compressed counts move.** A process can't have its own memory compressed on a release
kernel: `madvise(MADV_PAGEOUT)` and `vm_behavior_set(VM_BEHAVIOR_PAGEOUT)` are compiled into Apple's
internal kernels only (tried on 2026-12-22: "Operation not supported", and `KERN_INVALID_ARGUMENT`), and
`msync(MS_DEACTIVATE)` on 64 MiB compressed nothing. The way left that is known here is to fill the RAM,
which a test must not do. The live test compares the counts with `vm_stat`'s instead, `compressed_stored`
to the page. They are the kernel's own counters, not a cached answer: over some minutes of that day,
while no test ran, `compressed_stored` went from 95,259 pages to 95,234, as `vm_stat`'s did, and
`compressed` from 515,997,696 bytes to 515,883,008. `pressure_level` was 1 and `free_percent` 95 or 96
all along, so a change of level has not been seen here.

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

## Cost

One sample (`cpu_times` and `busy_since`) on macOS costs **4.1 µs of CPU** on 16 cores, 85% of it in
the kernel. Measured on 2026-12-21 at 03:55 UTC on an Apple M3 Max, macOS 26.6.2, 1-minute load about
5, three runs of 200,000 samples (0.81 to 0.84 s user plus system, 4.0 to 4.2 µs a sample):

```bash
cargo build --release --example sample_cost && /usr/bin/time -p target/release/examples/sample_cost 200000
```

At 1 Hz that is about 4 ppm of one core.

One `memory()` on macOS takes **about 15 to 19 µs** when read once a second, as a daemon does, and 18 µs
as the one call of a fresh process. Measured on 2026-12-22 between 19:41 and 19:49 UTC on the same
M3 Max, macOS 26.6.2, 1-minute load 11 to 14, wall time around each call, beside the version before
`compressed`, `pressure_level` and the other new parts, which read three sysctls by name instead of nine:

| | before | now |
|---|---|---|
| One process, 30 readings 1 s apart, two runs: the median after the first | 11.4 and 9.0 µs | 19.0 and 15.4 µs |
| The first of those | 7.0 and 7.1 µs | 17.7 and 19.5 µs |
| 30 fresh processes 1.1 s apart, one reading each: the median | 7.5 µs | 18.2 µs |
| Back to back, 200,000 readings, three runs: CPU a reading, the warm floor | 2.6 to 2.8 µs | 4.3 to 4.6 µs |

A reading after a second asleep finds the caches cold. The first reading also asks for each sysctl's number;
later ones use it, which is why nine cost less than twice three. (Read by name each time, the warm floor was
9.2 µs.) `cpu_times`, `cores` and `load_average` read none of this, so a caller that needs only the CPU
doesn't pay for it: `sample_cost` took the same before and after in the same minute (0.96 to 1.00 s and
0.94 to 1.00 s of CPU for 200,000 samples).

```bash
cargo build --release --example memory_cost
target/release/examples/memory_cost 30 1000
for i in $(seq 30); do target/release/examples/memory_cost 1 0; sleep 1.1; done
/usr/bin/time -p target/release/examples/memory_cost 200000
```

At 1 Hz that is under 20 ppm of one core.

Linux has not been measured yet.
