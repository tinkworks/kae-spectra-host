//! What one reading of the memory costs, and the last reading, in MiB (README).
//!
//! `memory_cost <rounds>` (default 20000) calls `memory` back to back and prints the wall time a
//! reading; run it under `/usr/bin/time -p` for the CPU time. The CPU caches stay warm between calls,
//! so this is the cheapest a reading gets.
//!
//! `memory_cost <rounds> <gap_ms>` times every call alone, the first one included, with `gap_ms`
//! between calls, as a daemon reading once a second does, and prints the first call's wall time and
//! the median and largest of the rest. With `1 0` it times the one call of a fresh process.
//!
//! ```bash
//! cargo build --release --example memory_cost && /usr/bin/time -p target/release/examples/memory_cost 20000
//! target/release/examples/memory_cost 30 1000
//! ```

use std::time::{Duration, Instant};

fn main() {
    let mut args = std::env::args().skip(1);
    let rounds: u32 = args.next().map_or(20_000, |a| a.parse().expect("rounds is a number"));
    let gap: Option<u64> = args.next().map(|a| a.parse().expect("gap_ms is a number"));
    let (last, timing) = match gap {
        None => back_to_back(rounds),
        Some(ms) => spaced(rounds.max(1), Duration::from_millis(ms)),
    };
    let mib = |b: u64| b >> 20;
    let part = |p: Option<u64>| p.map_or_else(|| "none".to_owned(), |b| mib(b).to_string());
    println!(
        "rounds={rounds} {timing} total={} available={} free={} inactive={} wired={} compressed={} swap_used={} \
         compressed_stored={} anonymous={} file_backed={} speculative={} purgeable={} swap_total={} (MiB) \
         swap_encrypted={:?} pressure_level={:?} free_percent={:?}",
        mib(last.total),
        part(last.available),
        part(last.free),
        part(last.inactive),
        part(last.wired),
        part(last.compressed),
        part(last.swap_used),
        part(last.compressed_stored),
        part(last.anonymous),
        part(last.file_backed),
        part(last.speculative),
        part(last.purgeable),
        part(last.swap_total),
        last.swap_encrypted,
        last.pressure_level,
        last.free_percent,
    );
}

fn back_to_back(rounds: u32) -> (kae_spectra_host::Memory, String) {
    let mut last = kae_spectra_host::memory().expect("memory");
    let start = Instant::now();
    for _ in 0..rounds {
        last = std::hint::black_box(kae_spectra_host::memory().expect("memory"));
    }
    let us = start.elapsed().as_secs_f64() * 1e6 / f64::from(rounds.max(1));
    (last, format!("wall_us_per_reading={us:.2}"))
}

fn spaced(rounds: u32, gap: Duration) -> (kae_spectra_host::Memory, String) {
    let mut times = Vec::new();
    let mut last = None;
    for i in 0..rounds {
        if i > 0 {
            #[expect(clippy::disallowed_methods, reason = "the time between readings is what this measures, not an event")]
            std::thread::sleep(gap);
        }
        let start = Instant::now();
        last = Some(std::hint::black_box(kae_spectra_host::memory().expect("memory")));
        times.push(start.elapsed().as_secs_f64() * 1e6);
    }
    let first = times[0];
    let mut rest = times.split_off(1);
    rest.sort_by(f64::total_cmp);
    let timing = match (rest.get(rest.len() / 2), rest.last()) {
        (Some(median), Some(max)) => format!("first_us={first:.2} rest_median_us={median:.2} rest_max_us={max:.2}"),
        _ => format!("first_us={first:.2}"),
    };
    (last.expect("one round at least"), timing)
}
