use std::{fmt, io};

/// Why the CPU times, the core count, the load average or the memory could not be read.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// A file under `/proc` could not be read.
    Read {
        /// `/proc/stat`, `/proc/loadavg` or `/proc/meminfo`.
        file: &'static str,
        /// What the read returned.
        source: io::Error,
    },
    /// A file under `/proc`, or the counts of a Mach call, did not have the expected shape.
    Parse {
        /// `/proc/stat`, `/proc/loadavg`, `/proc/meminfo`, or the call (`host_statistics64`).
        file: &'static str,
        /// What was wrong.
        reason: &'static str,
    },
    /// A Mach call returned an error (`host_processor_info`, `host_statistics64`, `host_page_size`), or
    /// a shape this crate doesn't read.
    Mach {
        /// The call.
        call: &'static str,
        /// Its `kern_return_t`, or -1 for an answer of the wrong shape.
        code: i32,
    },
    /// A system value could not be read: the named `sysconf`, `sysctl` or `getloadavg`.
    System(&'static str),
    /// Neither macOS nor Linux.
    Unsupported,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { file, source } => write!(f, "reading {file}: {source}"),
            Self::Parse { file, reason } => write!(f, "parsing {file}: {reason}"),
            Self::Mach { call, code } => write!(f, "{call} failed: kern_return_t {code}"),
            Self::System(name) => write!(f, "{name} gave no usable value"),
            Self::Unsupported => f.write_str("the CPU load and memory are read on macOS and Linux only"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Parse { .. } | Self::Mach { .. } | Self::System(_) | Self::Unsupported => None,
        }
    }
}
