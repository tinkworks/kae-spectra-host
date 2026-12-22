//! This process's cgroup limits and the pressure, and what one call of each costs (README).
//!
//! `limits` prints `cpu_limit`, `memory_limit`, `pressure` and `cgroup_pressure`, an error in place of
//! what can't be read. `limits <rounds>` then calls each `rounds` times back to back and prints the wall
//! time a call; the CPU caches stay warm between calls, so this is the cheapest a call gets.
//!
//! ```bash
//! cargo build --release --example limits
//! systemd-run --scope -p CPUQuota=200% -p MemoryMax=1G target/release/examples/limits
//! ```

use std::fmt::Debug;
use std::time::Instant;

fn main() {
    let rounds: Option<u32> = std::env::args().nth(1).map(|a| a.parse().expect("rounds is a number"));
    let mib = |b: u64| b >> 20;
    match kae_spectra_host::cpu_limit() {
        Ok(l) => match l.limit {
            Some(q) => {
                println!("cpu_limit: {} cores ({:?} of {:?}) set by {}, whole_path={}", q.cores, q.quota, q.period, q.cgroup, l.whole_path);
            }
            None => println!("cpu_limit: none, whole_path={}", l.whole_path),
        },
        Err(e) => println!("cpu_limit: unknown: {e}"),
    }
    match kae_spectra_host::memory_limit() {
        Ok(l) => match l.limit {
            Some(m) => println!(
                "memory_limit: max={} current={} file={} inactive_file={} available={} (MiB) set by {}, whole_path={}",
                mib(m.max),
                mib(m.current),
                mib(m.file),
                mib(m.inactive_file),
                mib(m.available),
                m.cgroup,
                l.whole_path
            ),
            None => println!("memory_limit: none, whole_path={}", l.whole_path),
        },
        Err(e) => println!("memory_limit: unknown: {e}"),
    }
    for (name, psi) in [("pressure", kae_spectra_host::pressure()), ("cgroup_pressure", kae_spectra_host::cgroup_pressure())] {
        match psi {
            Ok(p) => println!(
                "{name}: some avg10 cpu={:.2}% memory={:.2}% io={:.2}%, totals cpu={:?} memory={:?} io={:?}",
                p.cpu.some.avg10, p.memory.some.avg10, p.io.some.avg10, p.cpu.some.total, p.memory.some.total, p.io.some.total
            ),
            Err(e) => println!("{name}: unknown: {e}"),
        }
    }
    if let Some(rounds) = rounds {
        time("cpu_limit", rounds, kae_spectra_host::cpu_limit);
        time("memory_limit", rounds, kae_spectra_host::memory_limit);
        time("pressure", rounds, kae_spectra_host::pressure);
        time("cgroup_pressure", rounds, kae_spectra_host::cgroup_pressure);
        time("memory", rounds, kae_spectra_host::memory);
        time("cpu_times", rounds, kae_spectra_host::cpu_times);
    }
}

fn time<T: Debug, E: Debug>(name: &str, rounds: u32, call: fn() -> Result<T, E>) {
    let start = Instant::now();
    for _ in 0..rounds {
        // An error costs a call too; what it was is printed above.
        let _ = std::hint::black_box(call());
    }
    let us = start.elapsed().as_secs_f64() * 1e6 / f64::from(rounds.max(1));
    println!("{name}: wall_us_per_call={us:.2} rounds={rounds}");
}
