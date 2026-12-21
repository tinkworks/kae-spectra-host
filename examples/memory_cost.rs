//! What one reading of the memory costs: `rounds` calls of `memory` (default 20000). It prints the
//! wall time a reading and the last reading, in MiB; run it under `/usr/bin/time -p` for the CPU time
//! (README):
//!
//! ```bash
//! cargo build --release --example memory_cost && /usr/bin/time -p target/release/examples/memory_cost 20000
//! ```

use std::time::Instant;

fn main() {
    let rounds: u32 = std::env::args().nth(1).map_or(20_000, |a| a.parse().expect("rounds is a number"));
    let mut last = kae_spectra_host::memory().expect("memory");
    let start = Instant::now();
    for _ in 0..rounds {
        last = std::hint::black_box(kae_spectra_host::memory().expect("memory"));
    }
    let wall = start.elapsed();
    let mib = |b: u64| b >> 20;
    let part = |p: Option<u64>| p.map_or_else(|| "none".to_owned(), |b| mib(b).to_string());
    println!(
        "rounds={rounds} wall_us_per_reading={:.2} total={} available={} free={} inactive={} wired={} compressed={} swap_used={} (MiB)",
        wall.as_secs_f64() * 1e6 / f64::from(rounds.max(1)),
        mib(last.total),
        mib(last.available),
        mib(last.free),
        part(last.inactive),
        part(last.wired),
        part(last.compressed),
        part(last.swap_used),
    );
}
