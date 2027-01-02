# kae-spectra-host

The host's CPU load and memory for macOS and Linux: busy and idle time per core, from `host_processor_info` and
`/proc/stat`; the memory available, from live sysctls and `/proc/meminfo`; macOS's compressed memory and
pressure level; on Linux, the cgroup limits on the process (v2, and v1 where a controller is on it) and the pressure (PSI).

## Rules

- Work on a branch and open a pull request. Never push to `main`.
- A check answers in under a second. Work grows with the change or the named target, never with the
  size of the repository.
- Never report success for work that didn't happen: a table that can't be read or is of an unexpected
  shape is an `Error`, never fewer cores. Only `busy_since` leaves a core out, and counts it (README).
  An unusable part of `Memory` is `None`, never 0.
  A cgroup limit that can't be read is an `Error`, never "no limit"; only a missing limit file is.
- A new dependency needs a reason: `default-features = false`, only the features used, one version
  of every crate (`deny.toml`).
- `unsafe` only in `src/sys.rs`, the FFI, each block with a `SAFETY:` comment; the crate denies it
  everywhere else.
- What the kernel gives is read with checked math (`#![deny(clippy::arithmetic_side_effects)]`) by
  pure code that compiles and is tested on every platform: `src/procstat.rs`, `src/ticks.rs`,
  `src/meminfo.rs`, `src/vmstat.rs`, `src/cgroup.rs` (its files read through a function the caller passes),
  `src/psi.rs`. Only the
  glue is gated by `target_os`.
- Unit tests live in the module, and so do the property tests of the pure parsers and `busy` (proptest, a `props`
  module beside `tests`): a failing case is pinned as a named test in `tests`, never saved to a regressions file.
  `src/live.rs` reads this host's counters and checks them against wall
  time, `available_parallelism`, the CPU its own threads spin and the memory it maps. Tests write only under
  `CARGO_TARGET_TMPDIR`.
- A number in the README names the machine, the date and the command that reproduces it.

## Validate

```bash
cargo fmt --check && cargo lint && cargo t
cargo clippy --all-targets --target x86_64-unknown-linux-gnu -- -D warnings  # on a Mac: the Linux glue
```

CI runs on Linux only and lints the macOS glue with `--target aarch64-apple-darwin`. The live tests on macOS run in
mek's check (`mek/pull-request.js`) on the owner's Mac, on each pull request that isn't from a fork. That job is
advisory: when it says "No machine", no Mac ran them, and a change to `src/darwin.rs` or `src/sys.rs` is tested by
hand on one.

The library is built with the Rust in `rust-toolchain.toml` and promises an older one, `rust-version`, for apps on Rune's
version. CI compiles it with that one too (`cargo +1.99.1 check`): use nothing newer.

CI also runs `scripts/limits-in-scope.sh`: `examples/limits` in a systemd scope with cgroup v2 limits set, checked against
them (it needs a v2 host and sudo).

CI also runs `cargo deny`, repo-rules (`repo-rules.toml`), lock-rules, `cargo shear`, actionlint, zizmor,
shellcheck and typos. On a pull request it runs nagz too, on what the change adds: advisory, it never fails the job.
`ci` is the one check to require. `ci/tools.txt` and `ci/tools.sha256` pin lock-rules, nagz, release-plan and
repo-rules, released binaries that `scripts/pinned-binary.sh` downloads and checks; they are copied from the
template, so a bump is made there and copied out, never here.

## Main is red

The run summary lists the merges it covers. Run the failed test alone at a commit in that range
until you find the one that broke it, then fix forward:

```bash
gh workflow run ci.yml -f job=rust -f ref=<full sha> -f test='test(=name)'
```

## Map

- `src/lib.rs`: `cpu_times`, `CpuTimes`, `Times`, `busy_since`, `BusyCores`, `cores`, `load_average`,
  `memory`, `Memory`, `PressureLevel`, `cpu_limit`, `memory_limit`, `memory_high`, `swap_limit`, `cpuset`, `CgroupLimit`, `pressure`,
  `cgroup_pressure`, `Psi`.
- `src/darwin.rs`, `src/linux.rs`: the counters on each platform; `src/sys.rs`: the system calls.
- `src/procstat.rs`: `/proc/stat` and `/proc/loadavg`; `src/ticks.rs`: ticks to time, and busy cores.
- `src/meminfo.rs`: `/proc/meminfo`; `src/vmstat.rs`: macOS's sysctls as memory.
- `src/cgroup.rs`: this process's cgroup, v2 or v1, and its limits up to the root; `src/psi.rs`: the pressure files.
- `examples/sample_cost.rs`, `examples/memory_cost.rs`: what a sample and a memory reading cost (README);
  `examples/limits.rs`: the cgroup limits and pressure, and what each call costs.
- `mek/pull-request.js`: what [mek](https://github.com/tinkworks/mek) checks on a pull request, beside `ci.yml`.
