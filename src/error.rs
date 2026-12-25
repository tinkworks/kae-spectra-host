use std::path::PathBuf;
use std::{fmt, io};

/// Why the CPU times, the core count, the load average, the memory, the cgroup limits or the pressure
/// could not be read.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// A file under `/proc` could not be read.
    Read {
        /// `/proc/stat`, `/proc/loadavg`, `/proc/meminfo`, `/proc/self/cgroup`, `/proc/self/mountinfo`
        /// or a file of `/proc/pressure`.
        file: &'static str,
        /// What the read returned.
        source: io::Error,
    },
    /// A file under `/proc`, or the counts of a Mach call, did not have the expected shape.
    Parse {
        /// `/proc/stat`, `/proc/loadavg`, `/proc/meminfo`, `/proc/self/cgroup`, `/proc/self/mountinfo`, a
        /// file of `/proc/pressure`, or the macOS source (the `vm.page_*` sysctls).
        file: &'static str,
        /// What was wrong.
        reason: &'static str,
    },
    /// A Mach call returned an error (`host_processor_info`, `host_page_size`), or
    /// a shape this crate doesn't read.
    Mach {
        /// The call.
        call: &'static str,
        /// Its `kern_return_t`, or -1 for an answer of the wrong shape.
        code: i32,
    },
    /// A file of this process's cgroup, or of one above it, could not be read. A missing limit file
    /// is not this: it means no limit is set there.
    CgroupRead {
        /// The file, under the cgroup mount.
        file: PathBuf,
        /// What the read returned.
        source: io::Error,
    },
    /// A file of this process's cgroup, or of one above it, did not have the expected shape.
    CgroupParse {
        /// The file, under the cgroup mount.
        file: PathBuf,
        /// What was wrong.
        reason: &'static str,
    },
    /// This process's cgroup v2 directory could not be found, or the limit asked about is only cgroup v2's
    /// and its controller is on v1 (`swap_limit` on a v1 or hybrid host).
    NoCgroupV2(&'static str),
    /// The controller asked about is on a cgroup v1 hierarchy (a v1 or hybrid host), and this process's
    /// directory there could not be found.
    NoCgroupV1(&'static str),
    /// A system value could not be read: the named `sysconf`, `sysctl` or `getloadavg`.
    System(&'static str),
    /// Neither macOS nor Linux; or, for the pressure, not Linux.
    Unsupported,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { file, source } => write!(f, "reading {file}: {source}"),
            Self::Parse { file, reason } => write!(f, "parsing {file}: {reason}"),
            Self::Mach { call, code } => write!(f, "{call} failed: kern_return_t {code}"),
            Self::CgroupRead { file, source } => write!(f, "reading {}: {source}", file.display()),
            Self::CgroupParse { file, reason } => write!(f, "parsing {}: {reason}", file.display()),
            Self::NoCgroupV2(reason) => write!(f, "no cgroup v2 to read: {reason}"),
            Self::NoCgroupV1(reason) => write!(f, "no cgroup v1 to read: {reason}"),
            Self::System(name) => write!(f, "{name} gave no usable value"),
            Self::Unsupported => {
                f.write_str("not read on this platform: the CPU load, memory and cgroup limits on macOS and Linux, pressure on Linux")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read { source, .. } | Self::CgroupRead { source, .. } => Some(source),
            Self::Parse { .. }
            | Self::CgroupParse { .. }
            | Self::NoCgroupV2(_)
            | Self::NoCgroupV1(_)
            | Self::Mach { .. }
            | Self::System(_)
            | Self::Unsupported => None,
        }
    }
}
