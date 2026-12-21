//! The host's CPU load for macOS and Linux: busy and idle time per core, from `host_processor_info` and `/proc/stat`.

use std::process::ExitCode;

use clap::Parser;

#[derive(Parser)]
#[command(name = "kae-spectra-host", version, about)]
struct Cli {}

fn main() -> ExitCode {
    let Cli {} = Cli::parse();
    ExitCode::SUCCESS
}
