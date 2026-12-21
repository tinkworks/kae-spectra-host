# kae-spectra-host

The host's CPU load and memory for macOS and Linux: busy and idle time per core, from `host_processor_info` and
`/proc/stat`, and the memory available, from `host_statistics64` and `/proc/meminfo`.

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
let memory = kae_spectra_host::memory()?;        // memory.total, memory.available, in bytes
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
handed out without swapping or compressing anything, the number to admit work on.

| | macOS | Linux |
|---|---|---|
| `total` | `hw.memsize` | `MemTotal` |
| `available` | `free - speculative + external + purgeable`, in pages | `MemAvailable` (before 3.14: `MemFree + Buffers + Cached + SReclaimable - Shmem`) |
| `free` | `free_count - speculative_count` | `MemFree` |
| `inactive` | `inactive_count` | `Inactive` |
| `wired` | `wire_count` | `None` |
| `compressed` | `compressor_page_count` | `Zswap` (5.19 and later, with zswap) |
| `swap_used` | `vm.swapusage`'s used | `SwapTotal - SwapFree` |

macOS's counts are pages of `host_page_size` (16 KiB on Apple Silicon) from
`host_statistics64(HOST_VM_INFO64)`. Its `free_count` includes the speculative pages (file pages read
ahead), which are also file-backed (`external`); `vm_stat` prints "Pages free" without them, and so
does `free` here. Activity Monitor's "Memory Used" is app memory (`internal - purgeable`) plus wired
plus compressed; what it leaves is its "Cached Files" (`external + purgeable`), the free pages and a
few pages the VM doesn't manage. `available` is the first two: pages the kernel hands out by taking
a free one, dropping a clean file page or dropping a purgeable one, with no write. Inactive anonymous
pages are left out: to reclaim one the kernel compresses or swaps it. `memory_pressure`'s "free
percentage" (`kern.memorystatus_level`) counts all anonymous pages in, as compressible, and is higher.

On 2026-12-21 at 05:05 UTC, on the machine below, `memory()` and `vm_stat` read a second apart agreed
to the MiB on every part: available 108,200 MiB of 131,072 (82.6%), free 86,651, inactive 9,416,
wired 7,208, compressed 657, swap used 190 (`vm.swapusage`). Activity Monitor's formula left
109,128 MiB, 928 (0.7%) more than `available`: the pages no queue holds. `memory_pressure` said 93%.

```bash
cargo build --release --example memory_cost && target/release/examples/memory_cost 1 && vm_stat && memory_pressure
```

## Cost

One sample (`cpu_times` and `busy_since`) on macOS costs **4.1 µs of CPU** on 16 cores, 85% of it in
the kernel. Measured on 2026-12-21 at 03:55 UTC on an Apple M3 Max, macOS 26.6.2, 1-minute load about
5, three runs of 200,000 samples (0.81 to 0.84 s user plus system, 4.0 to 4.2 µs a sample):

```bash
cargo build --release --example sample_cost && /usr/bin/time -p target/release/examples/sample_cost 200000
```

At 1 Hz that is about 4 ppm of one core.

One `memory()` on macOS costs **0.95 µs of CPU**, 84% of it in the kernel (`host_statistics64` and
two sysctls). Measured on 2026-12-21 at 05:03 UTC on the same M3 Max, macOS 26.6.2, 1-minute load
about 5, three runs of 200,000 readings (0.19 s user plus system each, 1.0 µs of wall time a reading):

```bash
cargo build --release --example memory_cost && /usr/bin/time -p target/release/examples/memory_cost 200000
```

Linux has not been measured yet.
