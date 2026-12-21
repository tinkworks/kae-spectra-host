//! What one sample costs: `rounds` calls of `cpu_times` (default 20000), each compared with the one
//! before by `busy_since`. It prints the wall time a sample; run it under `/usr/bin/time -p` for the
//! CPU time (README):
//!
//! ```bash
//! cargo build --release --example sample_cost && /usr/bin/time -p target/release/examples/sample_cost 20000
//! ```

use std::time::Instant;

fn main() {
    let rounds: u32 = std::env::args().nth(1).map_or(20_000, |a| a.parse().expect("rounds is a number"));
    let mut last = kae_spectra_host::cpu_times().expect("cpu_times");
    let mut busy = 0.0;
    let start = Instant::now();
    for _ in 0..rounds {
        let now = kae_spectra_host::cpu_times().expect("cpu_times");
        busy = now.busy_since(&last).busy;
        last = now;
    }
    let wall = start.elapsed();
    println!(
        "cores={} rounds={rounds} wall_us_per_sample={:.2} last_busy={busy:.2}",
        last.cores().len(),
        wall.as_secs_f64() * 1e6 / f64::from(rounds.max(1))
    );
}
