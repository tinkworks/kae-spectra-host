//! The parser of Linux's pressure stall information (PSI): `/proc/pressure/{cpu,memory,io}` and a
//! cgroup v2's `cpu.pressure`, `memory.pressure` and `io.pressure`, which share one format
//! (Documentation/accounting/psi.rst). Pure, so tested on every platform.
#![deny(clippy::arithmetic_side_effects)]

use std::time::Duration;

use crate::{Pressure, Stalls};

/// One pressure file: a `some` line and, where the kernel gives one, a `full` line, each
/// `avg10=<pct> avg60=<pct> avg300=<pct> total=<us>`.
///
/// A key this crate doesn't know is skipped, so a kernel that adds one is still read; a line other
/// than `some` and `full` is refused, as is a known key twice or missing, a percentage that is not a
/// finite number in `[0, 100]`, and a `total` that is not a whole number of microseconds.
pub(crate) fn parse(raw: &[u8]) -> Result<Pressure, &'static str> {
    let text = std::str::from_utf8(raw).map_err(|_| "not UTF-8")?;
    let (mut some, mut full) = (None, None);
    for line in text.lines().filter(|l| !l.is_empty()) {
        let (kind, rest) = line.split_once(' ').ok_or("a line has no values")?;
        let slot = match kind {
            "some" => &mut some,
            "full" => &mut full,
            _ => return Err("a line is neither some nor full"),
        };
        if slot.replace(stalls(rest)?).is_some() {
            return Err("a line twice");
        }
    }
    Ok(Pressure { some: some.ok_or("no some line")?, full })
}

fn stalls(rest: &str) -> Result<Stalls, &'static str> {
    let (mut avg10, mut avg60, mut avg300, mut total) = (None, None, None, None);
    for pair in rest.split(' ').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').ok_or("a value has no name")?;
        let twice = match key {
            "avg10" => avg10.replace(percent(value)?).is_some(),
            "avg60" => avg60.replace(percent(value)?).is_some(),
            "avg300" => avg300.replace(percent(value)?).is_some(),
            "total" => total.replace(micros(value)?).is_some(),
            _ => continue,
        };
        if twice {
            return Err("a value twice");
        }
    }
    Ok(Stalls {
        avg10: avg10.ok_or("no avg10")?,
        avg60: avg60.ok_or("no avg60")?,
        avg300: avg300.ok_or("no avg300")?,
        total: total.ok_or("no total")?,
    })
}

/// `12.34`: a share of the time, in percent.
fn percent(v: &str) -> Result<f64, &'static str> {
    // `f64::from_str` takes `inf`, `NaN` and `1e2` too: the kernel prints digits and one point.
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return Err("an average is not a number");
    }
    let pct: f64 = v.parse().map_err(|_| "an average is not a number")?;
    if (0.0..=100.0).contains(&pct) { Ok(pct) } else { Err("an average is outside [0, 100]") }
}

fn micros(v: &str) -> Result<Duration, &'static str> {
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
        return Err("a total is not a number");
    }
    v.parse().map(Duration::from_micros).map_err(|_| "a total is not a number")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cgroup's `cpu.pressure`, from a `systemd-run --scope` on a 4-core Linux 6.1 VM.
    const CGROUP_CPU: &[u8] = b"some avg10=0.00 avg60=0.00 avg300=0.00 total=295\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=295\n";
    /// `/proc/pressure/cpu` of the same VM, while it built this crate.
    const HOST_CPU: &[u8] = b"some avg10=0.76 avg60=0.94 avg300=0.36 total=1656320\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
    /// `/proc/pressure/io` of the same VM.
    const HOST_IO: &[u8] = b"some avg10=0.05 avg60=0.67 avg300=0.29 total=1247329\nfull avg10=0.03 avg60=0.58 avg300=0.26 total=1179093\n";

    #[test]
    fn reads_some_and_full() {
        let p = parse(HOST_CPU).unwrap();
        assert_eq!(p.some, Stalls { avg10: 0.76, avg60: 0.94, avg300: 0.36, total: Duration::from_micros(1_656_320) });
        assert_eq!(p.full, Some(Stalls { avg10: 0.0, avg60: 0.0, avg300: 0.0, total: Duration::ZERO }));
        let io = parse(HOST_IO).unwrap();
        assert_eq!((io.some.avg60, io.full.map(|f| f.total)), (0.67, Some(Duration::from_micros(1_179_093))));
        assert_eq!(parse(CGROUP_CPU).unwrap().some.total, Duration::from_micros(295));
    }

    #[test]
    fn a_kernel_before_5_13_has_no_full_line_for_cpu() {
        let p = parse(b"some avg10=1.50 avg60=2.00 avg300=100.00 total=7\n").unwrap();
        assert_eq!((p.some.avg10, p.some.avg300, p.full), (1.5, 100.0, None));
    }

    #[test]
    fn an_unknown_key_is_skipped() {
        let p = parse(b"some avg10=0.10 avg60=0.20 avg300=0.30 avg900=0.40 total=9\n").unwrap();
        assert_eq!(p.some, Stalls { avg10: 0.1, avg60: 0.2, avg300: 0.3, total: Duration::from_micros(9) });
    }

    #[test]
    fn refuses_what_is_not_a_pressure_file() {
        assert_eq!(parse(b""), Err("no some line"));
        assert_eq!(parse(b"full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"), Err("no some line"));
        assert_eq!(parse(b"some\n"), Err("a line has no values"));
        assert_eq!(parse(b"half avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"), Err("a line is neither some nor full"));
        let some = "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(parse(format!("{some}{some}").as_bytes()), Err("a line twice"));
        assert_eq!(parse(b"some avg10=0.00 avg60=0.00 total=0\n"), Err("no avg300"));
        assert_eq!(parse(b"some avg10=0.00 avg60=0.00 avg300=0.00\n"), Err("no total"));
        assert_eq!(parse(b"some avg10=0.00 avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"), Err("a value twice"));
        assert_eq!(parse(b"some avg10=0.00 avg60=0.00 avg300=0.00 total=0 total=1\n"), Err("a value twice"));
        assert_eq!(parse(b"some avg10 avg60=0.00 avg300=0.00 total=0\n"), Err("a value has no name"));
        for bad in ["inf", "NaN", "-1.00", "1e2", ""] {
            let line = format!("some avg10={bad} avg60=0.00 avg300=0.00 total=0\n");
            assert_eq!(parse(line.as_bytes()), Err("an average is not a number"), "{bad}");
        }
        assert_eq!(parse(b"some avg10=100.01 avg60=0.00 avg300=0.00 total=0\n"), Err("an average is outside [0, 100]"));
        assert_eq!(parse(b"some avg10=0.00 avg60=0.00 avg300=0.00 total=-1\n"), Err("a total is not a number"));
        assert_eq!(parse(b"some avg10=0.00 avg60=0.00 avg300=0.00 total=18446744073709551616\n"), Err("a total is not a number"));
        assert_eq!(parse(&[0xff, b'\n']), Err("not UTF-8"));
    }

    #[test]
    fn every_truncation_of_a_real_file_is_read_without_a_panic() {
        for at in 0..=HOST_IO.len() {
            if let Ok(p) = parse(&HOST_IO[..at]) {
                assert!(p.some.avg10 <= 100.0);
            }
        }
    }
}
