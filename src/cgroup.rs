//! This process's cgroup limits: where its cgroup is (`/proc/self/cgroup` and `/proc/self/mountinfo`),
//! the smallest `cpu.max`, `memory.max`, `memory.high` and `memory.swap.max` from it up to the root, what
//! the memory limits leave (`memory.current`, `memory.stat`), and the cores its cpuset has. Pure: the
//! files are read through the function the caller passes, so this is tested on every platform.
//!
//! A controller is on cgroup v2 or, on a v1 or hybrid host, on a v1 hierarchy of its own with other file
//! names (Documentation/admin-guide/cgroup-v1): `/proc/self/cgroup` says which.
//!
//! A limit holds for the cgroup that sets it and every cgroup below it, so each cgroup from this
//! process's up to the highest one visible is read. A file a controller would have that is missing
//! means the controller is not enabled there (the kernel makes a controller's files in a cgroup only
//! when its parent enables it, Documentation/admin-guide/cgroup-v2.rst), so no limit is set there. Any
//! other failure is an [`Error`]: unknown, not "no limit".
#![deny(clippy::arithmetic_side_effects)]

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{CgroupLimit, CpuQuota, Cpuset, Error, MemoryHigh, MemoryLimit, SwapLimit};

/// How the cgroup files are read: `std::fs::read` on Linux, a map in the tests.
pub(crate) type Reader<'a> = &'a dyn Fn(&Path) -> io::Result<Vec<u8>>;

/// The controllers this crate reads limits from. [`place`] takes `None` for the pressure files, which
/// every cgroup has.
#[derive(Clone, Copy)]
pub(crate) enum Controller {
    Cpu,
    Cpuset,
    Memory,
}

impl Controller {
    /// As `/proc/self/cgroup` and a v1 mount's options name it.
    fn name(self) -> &'static str {
        match self {
            Controller::Cpu => "cpu",
            Controller::Cpuset => "cpuset",
            Controller::Memory => "memory",
        }
    }
}

/// The cgroup version of a hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Version {
    V1,
    V2,
}

impl Version {
    /// The error for a cgroup that can't be found on it.
    fn missing(self, reason: &'static str) -> Error {
        match self {
            Version::V1 => Error::NoCgroupV1(reason),
            Version::V2 => Error::NoCgroupV2(reason),
        }
    }
}

/// Where this process's cgroup directory is, on the hierarchy of the controller asked about.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Place {
    version: Version,
    /// The mount point: `/sys/fs/cgroup`, or v1's `/sys/fs/cgroup/memory`.
    mount: PathBuf,
    /// The cgroup at the mount point, as `/proc/self/cgroup` names cgroups: `/` unless only a subtree
    /// is mounted.
    root: String,
    /// This process's cgroup below `root`, one name a level.
    below: Vec<String>,
}

impl Place {
    /// The directory `depth` levels below the mount point.
    fn dir(&self, depth: usize) -> PathBuf {
        let mut dir = self.mount.clone();
        dir.extend(self.below.iter().take(depth));
        dir
    }

    /// The cgroup `depth` levels below the mount point, as `/proc/self/cgroup` names it.
    fn name(&self, depth: usize) -> String {
        let mut name = self.root.trim_end_matches('/').to_owned();
        for part in self.below.iter().take(depth) {
            name.push('/');
            name.push_str(part);
        }
        if name.is_empty() { "/".to_owned() } else { name }
    }

    /// This process's cgroup directory.
    pub(crate) fn leaf(&self) -> PathBuf {
        self.dir(self.below.len())
    }

    /// The depths from this process's cgroup up to the mount point.
    fn upward(&self) -> impl Iterator<Item = usize> {
        (0..=self.below.len()).rev()
    }
}

/// Finds this process's cgroup directory from `/proc/self/cgroup` and `/proc/self/mountinfo`.
///
/// `controller` is the one the caller reads: on a v1 or hybrid host `/proc/self/cgroup` puts it on a
/// cgroup v1 hierarchy, and the directory is the one there. `None` is cgroup v2, whatever is on v1.
pub(crate) fn place(proc_cgroup: &[u8], mountinfo: &[u8], controller: Option<Controller>) -> Result<Place, Error> {
    let (version, path) = own_path(proc_cgroup, controller)?;
    let parts = components(&path, version)?;
    let v1 = controller.filter(|_| version == Version::V1);
    let mounts = cgroup_mounts(mountinfo, v1).map_err(|reason| Error::Parse { file: "/proc/self/mountinfo", reason })?;
    // The mount whose root holds this cgroup; of several (bind mounts), the one that shows the most
    // cgroups above it, so that no limit visible in one of them is missed.
    let mut found: Option<(Vec<String>, PathBuf, String)> = None;
    for (root, mount) in mounts {
        let Ok(root_parts) = components(&root, version) else { continue };
        if parts.starts_with(&root_parts) && found.as_ref().is_none_or(|(r, _, _)| root_parts.len() < r.len()) {
            found = Some((root_parts, mount, root));
        }
    }
    let (root_parts, mount, root) = found.ok_or_else(|| {
        version.missing(match version {
            Version::V1 => "no mount of the controller's hierarchy in /proc/self/mountinfo holds this process's cgroup",
            Version::V2 => "no cgroup2 mount in /proc/self/mountinfo holds this process's cgroup",
        })
    })?;
    let below = parts.get(root_parts.len()..).unwrap_or_default().to_vec();
    Ok(Place { version, mount, root, below })
}

/// The path of the `<id>:<controllers>:<path>` line that names `controller` (cgroup v1), or else of the
/// `0::<path>` line (v2).
fn own_path(raw: &[u8], controller: Option<Controller>) -> Result<(Version, String), Error> {
    let parse = |reason| Error::Parse { file: "/proc/self/cgroup", reason };
    let text = std::str::from_utf8(raw).map_err(|_| parse("not UTF-8"))?;
    let (mut v1, mut v2) = (None, None);
    for line in text.lines().filter(|l| !l.is_empty()) {
        let mut fields = line.splitn(3, ':');
        let (Some(id), Some(controllers), Some(path)) = (fields.next(), fields.next(), fields.next()) else {
            return Err(parse("a line is not id:controllers:path"));
        };
        if id == "0" && controllers.is_empty() {
            if v2.replace(path).is_some() {
                return Err(parse("two cgroup v2 lines"));
            }
        } else if controller.is_some_and(|c| controllers.split(',').any(|n| n == c.name())) && v1.replace(path).is_some() {
            return Err(parse("a controller on two hierarchies"));
        }
    }
    if let Some(path) = v1 {
        return Ok((Version::V1, path.to_owned()));
    }
    let path = v2.ok_or(Error::NoCgroupV2("no 0:: line in /proc/self/cgroup, and the controller is on no cgroup v1 hierarchy"))?;
    if path.ends_with(" (deleted)") {
        return Err(Error::NoCgroupV2("this process's cgroup was removed"));
    }
    Ok((Version::V2, path.to_owned()))
}

/// `/a/b` as `["a", "b"]`; `/` as none.
fn components(path: &str, version: Version) -> Result<Vec<String>, Error> {
    let rest = path.strip_prefix('/').ok_or(Error::Parse { file: "/proc/self/cgroup", reason: "a cgroup path is not absolute" })?;
    let mut parts = Vec::new();
    for part in rest.split('/').filter(|p| !p.is_empty()) {
        match part {
            // A cgroup above the reader's cgroup namespace root shows as `/..` (cgroup_namespaces(7)).
            ".." => return Err(version.missing("this process's cgroup is outside its cgroup namespace")),
            "." => return Err(Error::Parse { file: "/proc/self/cgroup", reason: "a cgroup path has a `.`" }),
            _ => parts.push(part.to_owned()),
        }
    }
    Ok(parts)
}

/// Each cgroup2 mount's, or each mount's of the v1 hierarchy with the controller `v1`, root (field 4) and mount point (field 5), in the order of mountinfo (proc(5)):
/// `<id> <parent> <major:minor> <root> <mount point> <options> [<optional>...] - <type> <source> <super options>`.
/// A v1 hierarchy's super options name its controllers (`rw,cpu,cpuacct`).
/// Of several mounts on one mount point only the last is visible, so only that one is given.
fn cgroup_mounts(raw: &[u8], v1: Option<Controller>) -> Result<Vec<(String, PathBuf)>, &'static str> {
    let text = std::str::from_utf8(raw).map_err(|_| "not UTF-8")?;
    let mut mounts = Vec::new();
    for line in text.lines().filter(|l| !l.is_empty()) {
        let fields: Vec<&str> = line.split(' ').collect();
        let (Some(root), Some(mount)) = (fields.get(3), fields.get(4)) else { return Err("a line has too few fields") };
        let mut after_options = fields.iter().skip(6).skip_while(|f| **f != "-");
        after_options.next().ok_or("a line has no ` - `")?;
        let kind = *after_options.next().ok_or("a line has no filesystem type")?;
        let wanted = match v1 {
            None => kind == "cgroup2",
            Some(c) if kind == "cgroup" => {
                after_options.nth(1).ok_or("a cgroup mount has no options")?.split(',').any(|option| option == c.name())
            }
            Some(_) => false,
        };
        if wanted {
            let mount = PathBuf::from(unescape(mount)?);
            mounts.retain(|(_, earlier)| *earlier != mount);
            mounts.push((unescape(root)?, mount));
        }
    }
    Ok(mounts)
}

/// mountinfo writes a space, tab, newline and backslash in a path as `\040`, `\011`, `\012`, `\134`.
fn unescape(field: &str) -> Result<String, &'static str> {
    let mut out = Vec::with_capacity(field.len());
    let mut bytes = field.bytes();
    while let Some(b) = bytes.next() {
        if b == b'\\' {
            let digits = [bytes.next(), bytes.next(), bytes.next()];
            let octal: String = digits.iter().flatten().map(|&d| char::from(d)).collect();
            let value = (octal.len() == 3).then(|| u8::from_str_radix(&octal, 8).ok()).flatten().ok_or("a bad escape in a path")?;
            out.push(value);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).map_err(|_| "a path is not UTF-8")
}

/// The file, or `None` when it doesn't exist.
fn optional(read: Reader<'_>, file: &Path) -> Result<Option<Vec<u8>>, Error> {
    match read(file) {
        Ok(raw) => Ok(Some(raw)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::CgroupRead { file: file.to_owned(), source }),
    }
}

fn required(read: Reader<'_>, file: &Path) -> Result<Vec<u8>, Error> {
    read(file).map_err(|source| Error::CgroupRead { file: file.to_owned(), source })
}

/// This process's cgroup must be there: a path the mount doesn't show is not read as "no limit". Asked
/// after the limits, so a cgroup removed while they were read (this process was moved out of it) is an
/// error too, not a cgroup without limit files.
fn check_leaf(place: &Place, read: Reader<'_>) -> Result<(), Error> {
    let every_cgroup_has = match place.version {
        Version::V1 => "cgroup.procs",
        Version::V2 => "cgroup.controllers",
    };
    required(read, &place.leaf().join(every_cgroup_has)).map(drop)
}

/// Whether the highest cgroup visible is the root. On v2 the root has no `cgroup.events`; every other
/// cgroup has one (cgroup-v2.rst), the root of a cgroup namespace or of a subtree's mount too. On v1
/// only the root has a `cgroup.sane_behavior`.
fn whole_path(place: &Place, read: Reader<'_>) -> Result<bool, Error> {
    let top = place.dir(0);
    Ok(match place.version {
        Version::V1 => optional(read, &top.join("cgroup.sane_behavior"))?.is_some(),
        Version::V2 => optional(read, &top.join("cgroup.events"))?.is_none(),
    })
}

/// The smallest quota from this process's cgroup up; of two the same, the one nearer it.
pub(crate) fn cpu_limit(place: &Place, read: Reader<'_>) -> Result<CgroupLimit<CpuQuota>, Error> {
    let mut tightest: Option<(u64, u64, usize)> = None;
    for depth in place.upward() {
        let Some((quota, period)) = quota(&place.dir(depth), place.version, read)? else { continue };
        if tightest.is_none_or(|(q, p, _)| u128::from(quota).checked_mul(u128::from(p)) < u128::from(q).checked_mul(u128::from(period))) {
            tightest = Some((quota, period, depth));
        }
    }
    let limit = tightest.map(|(quota, period, depth)| {
        #[expect(clippy::cast_precision_loss, reason = "a quota and period in microseconds are far below 2^52")]
        let cores = quota as f64 / period as f64;
        CpuQuota { cores, quota: Duration::from_micros(quota), period: Duration::from_micros(period), cgroup: place.name(depth) }
    });
    check_leaf(place, read)?;
    Ok(CgroupLimit { limit, whole_path: whole_path(place, read)? })
}

/// The quota and period the cgroup at `dir` sets, in microseconds: `cpu.max`, or v1's
/// `cpu.cfs_quota_us` and `cpu.cfs_period_us`.
fn quota(dir: &Path, version: Version, read: Reader<'_>) -> Result<Option<(u64, u64)>, Error> {
    let file = dir.join(match version {
        Version::V1 => "cpu.cfs_quota_us",
        Version::V2 => "cpu.max",
    });
    let Some(raw) = optional(read, &file)? else { return Ok(None) };
    if version == Version::V2 {
        return cpu_max(&raw).map_err(|reason| Error::CgroupParse { file, reason });
    }
    let Some(quota) = cfs_quota(&raw).map_err(|reason| Error::CgroupParse { file, reason })? else { return Ok(None) };
    // A cgroup with a quota has a period too: not finding it is an error.
    let file = dir.join("cpu.cfs_period_us");
    let raw = required(read, &file)?;
    match number(&raw) {
        Ok(0) => Err(Error::CgroupParse { file, reason: "a zero period" }),
        Ok(period) => Ok(Some((quota, period))),
        Err(reason) => Err(Error::CgroupParse { file, reason }),
    }
}

/// The files of one kind of memory limit.
struct MemoryFiles {
    limit: &'static str,
    current: &'static str,
    /// `memory.stat`'s keys for the page cache and the inactive part of it; `None` for swap, which has
    /// no cache to drop.
    cache: Option<[&'static str; 2]>,
}

/// The smallest `memory.max` from this process's cgroup up, and the least any limit on the way leaves.
pub(crate) fn memory_limit(place: &Place, read: Reader<'_>) -> Result<CgroupLimit<MemoryLimit>, Error> {
    let files = match place.version {
        // `memory.usage_in_bytes` counts the cgroups below too, and so do the `total_` keys.
        Version::V1 => MemoryFiles {
            limit: "memory.limit_in_bytes",
            current: "memory.usage_in_bytes",
            cache: Some(["total_cache", "total_inactive_file"]),
        },
        Version::V2 => MemoryFiles { limit: "memory.max", current: "memory.current", cache: Some(["file", "inactive_file"]) },
    };
    smallest(place, read, &files)
}

/// The smallest `memory.high`, as [`memory_limit`] does `memory.max`. Cgroup v1 has no such limit (its
/// `memory.soft_limit_in_bytes` throttles nothing), so none is set there.
pub(crate) fn memory_high(place: &Place, read: Reader<'_>) -> Result<CgroupLimit<MemoryHigh>, Error> {
    if place.version == Version::V1 {
        check_leaf(place, read)?;
        return Ok(CgroupLimit { limit: None, whole_path: whole_path(place, read)? });
    }
    let files = MemoryFiles { limit: "memory.high", current: "memory.current", cache: Some(["file", "inactive_file"]) };
    let CgroupLimit { limit, whole_path } = smallest(place, read, &files)?;
    let limit = limit.map(|l| MemoryHigh { high: l.max, current: l.current, available: l.available, cgroup: l.cgroup });
    Ok(CgroupLimit { limit, whole_path })
}

/// The smallest `memory.swap.max`, and the least any on the way leaves. Cgroup v1 limits memory and swap
/// together (`memory.memsw.limit_in_bytes`), from which no limit on swap alone follows: an error.
pub(crate) fn swap_limit(place: &Place, read: Reader<'_>) -> Result<CgroupLimit<SwapLimit>, Error> {
    if place.version == Version::V1 {
        return Err(Error::NoCgroupV2("the memory controller is on cgroup v1, which has no limit on swap alone"));
    }
    let files = MemoryFiles { limit: "memory.swap.max", current: "memory.swap.current", cache: None };
    let CgroupLimit { limit, whole_path } = smallest(place, read, &files)?;
    let limit = limit.map(|l| SwapLimit { max: l.max, current: l.current, available: l.available, cgroup: l.cgroup });
    Ok(CgroupLimit { limit, whole_path })
}

/// The smallest limit of one kind from this process's cgroup up, and the least any on the way leaves.
fn smallest(place: &Place, read: Reader<'_>, files: &MemoryFiles) -> Result<CgroupLimit<MemoryLimit>, Error> {
    let mut tightest: Option<MemoryLimit> = None;
    let mut available = u64::MAX;
    let mut cut_off = false;
    for depth in place.upward() {
        let dir = place.dir(depth);
        if place.version == Version::V1 && depth < place.below.len() && !hierarchical(&dir, read)? {
            cut_off = true;
            break;
        }
        let file = dir.join(files.limit);
        let Some(raw) = optional(read, &file)? else { continue };
        let max = match place.version {
            Version::V1 => limit_in_bytes(&raw),
            Version::V2 => limit(&raw),
        };
        let Some(max) = max.map_err(|reason| Error::CgroupParse { file, reason })? else { continue };
        // A cgroup with the limit has these too: not finding them is an error.
        let file = dir.join(files.current);
        let raw = required(read, &file)?;
        let current = number(&raw).map_err(|reason| Error::CgroupParse { file, reason })?;
        let (file_bytes, inactive_file) = match files.cache {
            Some(keys) => {
                let file = dir.join("memory.stat");
                let raw = required(read, &file)?;
                memory_stat(&raw, keys).map_err(|reason| Error::CgroupParse { file, reason })?
            }
            None => (0, 0),
        };
        // The inactive file cache is the kernel's first to reclaim before the limit bites.
        let left = max.saturating_sub(current.saturating_sub(inactive_file));
        available = available.min(left);
        if tightest.as_ref().is_none_or(|t| max < t.max) {
            tightest = Some(MemoryLimit { max, current, file: file_bytes, inactive_file, available: 0, cgroup: place.name(depth) });
        }
    }
    let limit = tightest.map(|t| MemoryLimit { available: available.min(t.max), ..t });
    check_leaf(place, read)?;
    // Cut off from the cgroups above, no limit there holds, seen or not.
    Ok(CgroupLimit { limit, whole_path: cut_off || whole_path(place, read)? })
}

/// Whether a v1 memory cgroup's limit holds for the cgroups below it: before Linux 5.11 not when its
/// `memory.use_hierarchy` is 0, the default then, and they are not charged to it or to those above it.
fn hierarchical(dir: &Path, read: Reader<'_>) -> Result<bool, Error> {
    let file = dir.join("memory.use_hierarchy");
    let Some(raw) = optional(read, &file)? else { return Ok(true) };
    match number(&raw) {
        Ok(n) => Ok(n != 0),
        Err(reason) => Err(Error::CgroupParse { file, reason }),
    }
}

/// The cores of this process's cpuset. The kernel has already taken out what the cpusets above don't
/// have, so the first file on the way up says it all: on v2 a cgroup without the file (the controller is
/// not enabled there) has its parent's cores. On v1 every cgroup of the hierarchy has the file.
pub(crate) fn cpuset(place: &Place, read: Reader<'_>) -> Result<CgroupLimit<Cpuset>, Error> {
    let mut limit = None;
    for depth in place.upward() {
        let (file, raw) = match place.version {
            Version::V1 => {
                let file = place.dir(depth).join("cpuset.effective_cpus");
                let raw = required(read, &file)?;
                (file, raw)
            }
            Version::V2 => {
                let file = place.dir(depth).join("cpuset.cpus.effective");
                let Some(raw) = optional(read, &file)? else { continue };
                (file, raw)
            }
        };
        let cpus = cpu_list(&raw).map_err(|reason| Error::CgroupParse { file, reason })?;
        limit = Some(Cpuset { cpus, cgroup: place.name(depth) });
        break;
    }
    check_leaf(place, read)?;
    Ok(CgroupLimit { limit, whole_path: whole_path(place, read)? })
}

/// `cpu.max`: `<quota> <period>` in microseconds, or `max <period>` for no quota (`None`).
fn cpu_max(raw: &[u8]) -> Result<Option<(u64, u64)>, &'static str> {
    let text = std::str::from_utf8(raw).map_err(|_| "not UTF-8")?;
    let fields: Vec<&str> = text.split_ascii_whitespace().collect();
    let [quota, period] = fields[..] else { return Err("not `<quota> <period>`") };
    let period = number(period.as_bytes())?;
    if period == 0 {
        return Err("a zero period");
    }
    if quota == "max" {
        return Ok(None);
    }
    match number(quota.as_bytes())? {
        0 => Err("a zero quota"),
        q => Ok(Some((q, period))),
    }
}

/// `cpu.cfs_quota_us`: microseconds, or `-1` for no quota (`None`).
fn cfs_quota(raw: &[u8]) -> Result<Option<u64>, &'static str> {
    if raw.trim_ascii() == b"-1" {
        return Ok(None);
    }
    match number(raw)? {
        0 => Err("a zero quota"),
        q => Ok(Some(q)),
    }
}

/// `memory.max`: bytes, or `max` for no limit (`None`).
fn limit(raw: &[u8]) -> Result<Option<u64>, &'static str> {
    if raw.trim_ascii() == b"max" { Ok(None) } else { number(raw).map(Some) }
}

/// `memory.limit_in_bytes`: bytes, where no limit (`None`) is 2^63 - 1 rounded down to a page, which
/// is 64 KiB at most. (A 32-bit kernel's is 8 TiB, which is given as a limit.)
fn limit_in_bytes(raw: &[u8]) -> Result<Option<u64>, &'static str> {
    const NONE_FROM: u64 = (1 << 63) - (64 << 10);
    number(raw).map(|bytes| (bytes < NONE_FROM).then_some(bytes))
}

/// A list of cores, `0-3,8`, in ascending order.
fn cpu_list(raw: &[u8]) -> Result<Vec<u32>, &'static str> {
    /// Far above any kernel's `NR_CPUS`, so a broken range can't fill the memory.
    const MOST: u64 = 1 << 16;
    let text = std::str::from_utf8(raw).map_err(|_| "not UTF-8")?.trim_ascii();
    if text.is_empty() {
        return Err("no cores");
    }
    let mut cpus: Vec<u32> = Vec::new();
    for range in text.split(',') {
        let (first, last) = range.split_once('-').unwrap_or((range, range));
        let (first, last) = (number(first.as_bytes())?, number(last.as_bytes())?);
        if first > last || last >= MOST {
            return Err("a range of cores backwards or out of range");
        }
        for cpu in first..=last {
            let cpu = u32::try_from(cpu).map_err(|_| "a number out of range")?;
            if cpus.last().is_some_and(|&before| before >= cpu) {
                return Err("cores not in ascending order");
            }
            cpus.push(cpu);
        }
    }
    Ok(cpus)
}

/// One whole number, with the newline the kernel ends it with.
fn number(raw: &[u8]) -> Result<u64, &'static str> {
    let digits = raw.trim_ascii();
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Err("not a number");
    }
    std::str::from_utf8(digits).ok().and_then(|d| d.parse().ok()).ok_or("a number out of range")
}

/// The values, in bytes, of `memory.stat`'s two keys: all the page cache (`file`) and the inactive part
/// (`inactive_file`), as this cgroup version names them.
fn memory_stat(raw: &[u8], [file_key, inactive_key]: [&'static str; 2]) -> Result<(u64, u64), &'static str> {
    let (mut file, mut inactive) = (None, None);
    for line in raw.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let space = line.iter().position(|&b| b == b' ').ok_or("a line is not `<key> <value>`")?;
        let (key, value) = line.split_at(space);
        let slot = if key == file_key.as_bytes() {
            &mut file
        } else if key == inactive_key.as_bytes() {
            &mut inactive
        } else {
            continue;
        };
        if slot.replace(number(value)?).is_some() {
            return Err("a key twice");
        }
    }
    Ok((file.ok_or("no page cache key (file, or total_cache on v1)")?, inactive.ok_or("no inactive_file")?))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// From a `systemd-run --scope -p CPUQuota=150% -p MemoryMax=1G` on a 4-core, 4 GiB Linux 6.1 VM
    /// (Debian's systemd 252): the scope's `/proc/self/cgroup`, and the cgroup2 line of mountinfo with
    /// the ones around it.
    const PROC_CGROUP: &[u8] = b"0::/system.slice/run-rcc3a4a1d98cc4e4cafbf990afc5d1918.scope\n";
    const MOUNTINFO: &[u8] = b"23 21 0:20 / /proc rw,nosuid,nodev,noexec,relatime shared:5 - proc proc rw
24 21 0:21 / /sys rw,nosuid,nodev,noexec,relatime shared:6 - sysfs sysfs rw
26 22 0:22 / /dev/shm rw,nosuid,nodev shared:3 - tmpfs tmpfs rw
31 24 0:26 / /sys/fs/cgroup rw,nosuid,nodev,noexec,relatime shared:9 - cgroup2 cgroup2 rw,nsdelegate,memory_recursiveprot
243 29 0:38 / /run/user/0 rw,nosuid,nodev,relatime shared:96 - tmpfs tmpfs rw,size=403380k,nr_inodes=100845,mode=700
";
    /// The scope's `memory.stat`, the first lines (the rest are counters this crate doesn't read).
    const MEMORY_STAT: &[u8] = b"anon 233472
file 24576
kernel 499712
kernel_stack 16384
pagetables 65536
sec_pagetables 0
percpu 0
sock 0
vmalloc 0
shmem 0
zswap 0
zswapped 0
file_mapped 0
file_dirty 24576
file_writeback 0
swapcached 0
anon_thp 0
file_thp 0
shmem_thp 0
inactive_anon 192512
active_anon 8192
inactive_file 24576
active_file 0
unevictable 0
slab_reclaimable 7456
slab_unreclaimable 115312
slab 122768
";
    const V2_KEYS: [&str; 2] = ["file", "inactive_file"];
    const SCOPE: &str = "/sys/fs/cgroup/system.slice/run-rcc3a4a1d98cc4e4cafbf990afc5d1918.scope";

    /// A filesystem of a few files; anything else is missing, or, under a path in `denied`, refused.
    #[derive(Default)]
    struct Files {
        files: HashMap<PathBuf, Vec<u8>>,
        denied: Vec<PathBuf>,
    }

    impl Files {
        fn with(mut self, path: &str, content: &[u8]) -> Self {
            self.files.insert(PathBuf::from(path), content.to_vec());
            self
        }

        fn without(mut self, path: &str) -> Self {
            self.files.remove(Path::new(path));
            self
        }

        fn deny(mut self, path: &str) -> Self {
            self.denied.push(PathBuf::from(path));
            self
        }

        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            if self.denied.iter().any(|d| d == path) {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            self.files.get(path).cloned().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }
    }

    /// The scope as the VM had it: limits on the scope, none on `system.slice` or the root, which has
    /// neither `cpu.max` nor `memory.max` nor `cgroup.events`.
    fn scope() -> Files {
        Files::default()
            .with(&format!("{SCOPE}/cgroup.controllers"), b"cpu memory pids\n")
            .with(&format!("{SCOPE}/cgroup.events"), b"populated 1\nfrozen 0\n")
            .with(&format!("{SCOPE}/cpu.max"), b"150000 100000\n")
            .with(&format!("{SCOPE}/memory.max"), b"1073741824\n")
            .with(&format!("{SCOPE}/memory.current"), b"1224704\n")
            .with(&format!("{SCOPE}/memory.stat"), MEMORY_STAT)
            .with("/sys/fs/cgroup/system.slice/cgroup.controllers", b"cpu memory pids\n")
            .with("/sys/fs/cgroup/system.slice/cgroup.events", b"populated 1\nfrozen 0\n")
            .with("/sys/fs/cgroup/system.slice/cpu.max", b"max 100000\n")
            .with("/sys/fs/cgroup/system.slice/memory.max", b"max\n")
            .with("/sys/fs/cgroup/system.slice/memory.current", b"2147483648\n")
            .with("/sys/fs/cgroup/system.slice/memory.stat", b"file 0\ninactive_file 0\n")
            .with("/sys/fs/cgroup/cgroup.controllers", b"cpuset cpu io memory hugetlb pids\n")
    }

    fn limits(files: &Files, proc_cgroup: &[u8], mountinfo: &[u8]) -> (CgroupLimit<CpuQuota>, CgroupLimit<MemoryLimit>) {
        let read = |p: &Path| files.read(p);
        let cpu = cpu_limit(&place(proc_cgroup, mountinfo, Some(Controller::Cpu)).unwrap(), &read).unwrap();
        let memory = memory_limit(&place(proc_cgroup, mountinfo, Some(Controller::Memory)).unwrap(), &read).unwrap();
        (cpu, memory)
    }

    #[test]
    fn reads_the_scope_of_a_real_host() {
        let (cpu, memory) = limits(&scope(), PROC_CGROUP, MOUNTINFO);
        let name = "/system.slice/run-rcc3a4a1d98cc4e4cafbf990afc5d1918.scope";
        assert_eq!(
            cpu,
            CgroupLimit {
                limit: Some(CpuQuota {
                    cores: 1.5,
                    quota: Duration::from_millis(150),
                    period: Duration::from_millis(100),
                    cgroup: name.to_owned()
                }),
                whole_path: true,
            }
        );
        let m = memory.limit.unwrap();
        assert_eq!((m.max, m.current, m.file, m.inactive_file), (1 << 30, 1_224_704, 24_576, 24_576));
        assert_eq!(m.available, (1 << 30) - (1_224_704 - 24_576));
        assert_eq!((m.cgroup.as_str(), memory.whole_path), (name, true));
    }

    #[test]
    fn the_smallest_limit_on_the_way_up_holds() {
        let files = scope()
            .with("/sys/fs/cgroup/system.slice/cpu.max", b"50000 100000\n")
            .with("/sys/fs/cgroup/system.slice/memory.max", b"536870912\n")
            .with("/sys/fs/cgroup/system.slice/memory.current", b"104857600\n");
        let (cpu, memory) = limits(&files, PROC_CGROUP, MOUNTINFO);
        let q = cpu.limit.unwrap();
        assert_eq!((q.cores, q.cgroup.as_str()), (0.5, "/system.slice"));
        let m = memory.limit.unwrap();
        assert_eq!((m.max, m.current, m.cgroup.as_str()), (512 << 20, 100 << 20, "/system.slice"));
        assert_eq!(m.available, (512 << 20) - (100 << 20));
    }

    #[test]
    fn a_larger_limit_above_can_leave_less_than_the_smallest() {
        // The scope may take 1 GiB, but its slice has 2 GiB and siblings already use 1.9 GiB of it.
        let files = scope()
            .with("/sys/fs/cgroup/system.slice/memory.max", b"2147483648\n")
            .with("/sys/fs/cgroup/system.slice/memory.current", b"2040109465\n");
        let m = limits(&files, PROC_CGROUP, MOUNTINFO).1.limit.unwrap();
        assert_eq!((m.max, m.cgroup.as_str()), (1 << 30, "/system.slice/run-rcc3a4a1d98cc4e4cafbf990afc5d1918.scope"));
        assert_eq!(m.available, 2_147_483_648 - 2_040_109_465);
    }

    #[test]
    fn a_ratio_is_compared_not_a_quota() {
        // 300 ms of 1 s (0.3 cores) is less than 50 ms of 100 ms (0.5 cores).
        let files =
            scope().with(&format!("{SCOPE}/cpu.max"), b"50000 100000\n").with("/sys/fs/cgroup/system.slice/cpu.max", b"300000 1000000\n");
        let q = limits(&files, PROC_CGROUP, MOUNTINFO).0.limit.unwrap();
        assert_eq!((q.cores, q.cgroup.as_str()), (0.3, "/system.slice"));
        // A tie goes to the cgroup nearer this process.
        let tie = scope().with("/sys/fs/cgroup/system.slice/cpu.max", b"300000 200000\n");
        assert_eq!(
            limits(&tie, PROC_CGROUP, MOUNTINFO).0.limit.unwrap().cgroup,
            "/system.slice/run-rcc3a4a1d98cc4e4cafbf990afc5d1918.scope"
        );
    }

    #[test]
    fn no_limit_anywhere_is_none() {
        let files = scope().with(&format!("{SCOPE}/cpu.max"), b"max 100000\n").with(&format!("{SCOPE}/memory.max"), b"max\n");
        let (cpu, memory) = limits(&files, PROC_CGROUP, MOUNTINFO);
        assert_eq!((cpu.limit, cpu.whole_path), (None, true));
        assert_eq!((memory.limit, memory.whole_path), (None, true));
    }

    #[test]
    fn a_controller_not_enabled_below_a_cgroup_sets_no_limit_there() {
        // No cpu or memory files in the scope: its parent doesn't enable them.
        let files = scope()
            .without(&format!("{SCOPE}/cpu.max"))
            .without(&format!("{SCOPE}/memory.max"))
            .with("/sys/fs/cgroup/system.slice/cpu.max", b"200000 100000\n")
            .with("/sys/fs/cgroup/system.slice/memory.max", b"1073741824\n");
        let (cpu, memory) = limits(&files, PROC_CGROUP, MOUNTINFO);
        assert_eq!(cpu.limit.unwrap().cores, 2.0);
        // The slice already uses 2 GiB of its 1 GiB: nothing left.
        assert_eq!(memory.limit.unwrap().available, 0);
    }

    #[test]
    fn a_process_in_the_root_cgroup_has_no_limit() {
        let (cpu, memory) = limits(&scope(), b"0::/\n", MOUNTINFO);
        assert_eq!((cpu.limit, cpu.whole_path, memory.limit, memory.whole_path), (None, true, None, true));
    }

    #[test]
    fn in_a_cgroup_namespace_the_limits_above_its_root_are_not_seen() {
        // `unshare --cgroup --mount` in the scope, and cgroup2 mounted again inside (the VM's mountinfo
        // line): the scope is `/` and is the mount's root.
        let ns = Files::default()
            .with("/sys/fs/cgroup/cgroup.controllers", b"cpu memory pids\n")
            .with("/sys/fs/cgroup/cgroup.events", b"populated 1\nfrozen 0\n")
            .with("/sys/fs/cgroup/cpu.max", b"150000 100000\n")
            .with("/sys/fs/cgroup/memory.max", b"max\n");
        let mountinfo = b"270 267 0:26 / /sys/fs/cgroup rw,relatime - cgroup2 cgroup2 rw,nsdelegate,memory_recursiveprot\n";
        let (cpu, memory) = limits(&ns, b"0::/\n", mountinfo);
        assert_eq!((cpu.limit.unwrap().cgroup.as_str(), cpu.whole_path), ("/", false));
        assert_eq!((memory.limit, memory.whole_path), (None, false));
    }

    #[test]
    fn a_mount_of_a_subtree_is_read_from_its_root() {
        let mountinfo = b"40 31 0:26 /system.slice /sys/fs/cgroup rw - cgroup2 cgroup2 rw\n";
        let files = Files::default()
            .with("/sys/fs/cgroup/run-rcc3a4a1d98cc4e4cafbf990afc5d1918.scope/cgroup.controllers", b"cpu\n")
            .with("/sys/fs/cgroup/run-rcc3a4a1d98cc4e4cafbf990afc5d1918.scope/cpu.max", b"100000 100000\n")
            .with("/sys/fs/cgroup/cgroup.events", b"populated 1\n")
            .with("/sys/fs/cgroup/cpu.max", b"50000 100000\n");
        let read = |p: &Path| files.read(p);
        let at = place(PROC_CGROUP, mountinfo, Some(Controller::Cpu)).unwrap();
        let cpu = cpu_limit(&at, &read).unwrap();
        assert_eq!((cpu.limit.unwrap().cgroup.as_str(), cpu.whole_path), ("/system.slice", false));
    }

    #[test]
    fn the_mount_showing_the_most_cgroups_above_is_used() {
        let mountinfo = b"31 24 0:26 / /sys/fs/cgroup rw - cgroup2 cgroup2 rw
40 31 0:26 /system.slice /mnt/slice rw - cgroup2 cgroup2 rw
41 31 0:26 /user.slice /mnt/user rw - cgroup2 cgroup2 rw
";
        let at = place(PROC_CGROUP, mountinfo, None).unwrap();
        assert_eq!((at.leaf(), at.name(0).as_str()), (PathBuf::from(SCOPE), "/"));
        // Whatever their order; and a mount hidden by a later one on the same mount point doesn't count.
        let hidden = b"40 31 0:26 /system.slice /mnt/slice rw - cgroup2 cgroup2 rw
31 24 0:26 / /mnt/slice rw - cgroup2 cgroup2 rw
42 31 0:26 /system.slice /mnt/slice rw - cgroup2 cgroup2 rw
";
        let at = place(PROC_CGROUP, hidden, None).unwrap();
        assert_eq!(at.leaf(), Path::new("/mnt/slice/run-rcc3a4a1d98cc4e4cafbf990afc5d1918.scope"));
        assert_eq!(
            (at.name(0).as_str(), at.name(1).as_str()),
            ("/system.slice", "/system.slice/run-rcc3a4a1d98cc4e4cafbf990afc5d1918.scope")
        );
        let spaced = b"31 24 0:26 / /sys/fs/my\\040cgroup rw shared:9 master:2 - cgroup2 cgroup2 rw\n";
        assert_eq!(place(b"0::/a\n", spaced, None).unwrap().leaf(), Path::new("/sys/fs/my cgroup/a"));
    }

    #[test]
    fn a_host_mount_beside_the_containers_own_shows_the_limits_above() {
        // A container with its own cgroup at /sys/fs/cgroup and the host's hierarchy at /host/cgroup, as
        // monitoring agents have it; the limit is on the pod above.
        let mountinfo = b"40 31 0:26 /pod/ctr /sys/fs/cgroup ro - cgroup2 cgroup2 rw
41 31 0:26 / /host/cgroup ro - cgroup2 cgroup2 rw
";
        let files = Files::default()
            .with("/sys/fs/cgroup/cgroup.controllers", b"cpu memory\n")
            .with("/sys/fs/cgroup/cgroup.events", b"populated 1\n")
            .with("/sys/fs/cgroup/cpu.max", b"max 100000\n")
            .with("/host/cgroup/pod/cpu.max", b"200000 100000\n")
            .with("/host/cgroup/pod/ctr/cgroup.controllers", b"cpu memory\n")
            .with("/host/cgroup/pod/ctr/cpu.max", b"max 100000\n");
        let cpu = limits(&files, b"0::/pod/ctr\n", mountinfo).0;
        assert_eq!((cpu.limit.unwrap().cgroup.as_str(), cpu.whole_path), ("/pod", true));
    }

    #[test]
    fn a_cgroup_removed_while_its_limits_are_read_is_an_error() {
        let files = scope();
        let reads = std::cell::Cell::new(0);
        let read = |p: &Path| {
            reads.set(reads.get() + 1);
            if reads.get() > 1 && p.starts_with(SCOPE) { Err(io::ErrorKind::NotFound.into()) } else { files.read(p) }
        };
        let at = |c| place(PROC_CGROUP, MOUNTINFO, Some(c)).unwrap();
        // The first file read is there, the ones after it are gone.
        let cpu = cpu_limit(&at(Controller::Cpu), &read);
        assert!(matches!(&cpu, Err(Error::CgroupRead { .. })), "{cpu:?}");
        reads.set(0);
        let memory = memory_limit(&at(Controller::Memory), &read);
        assert!(matches!(&memory, Err(Error::CgroupRead { .. })), "{memory:?}");
    }

    #[test]
    fn what_cannot_be_read_is_an_error_not_no_limit() {
        // Each call's error, `ok` when it read.
        let errors = |files: &Files| {
            let read = |p: &Path| files.read(p);
            let at = place(PROC_CGROUP, MOUNTINFO, Some(Controller::Cpu)).unwrap();
            let text = |e: Result<(), Error>| e.err().map_or_else(|| "ok".to_owned(), |e| e.to_string());
            (text(cpu_limit(&at, &read).map(drop)), text(memory_limit(&at, &read).map(drop)))
        };
        let denied = scope().deny("/sys/fs/cgroup/system.slice/cpu.max").deny("/sys/fs/cgroup/system.slice/memory.max");
        let (cpu, memory) = errors(&denied);
        assert!(cpu.starts_with("reading /sys/fs/cgroup/system.slice/cpu.max: "), "{cpu}");
        assert!(memory.starts_with("reading /sys/fs/cgroup/system.slice/memory.max: "), "{memory}");
        // This process's own cgroup, missing under the mount (a mount from another cgroup namespace).
        let (cpu, memory) = errors(&scope().without(&format!("{SCOPE}/cgroup.controllers")));
        assert!(cpu.contains("cgroup.controllers") && memory.contains("cgroup.controllers"), "{cpu}, {memory}");
        // Whether the top is the root, unreadable.
        let (cpu, memory) = errors(&scope().deny("/sys/fs/cgroup/cgroup.events"));
        assert!(cpu.contains("cgroup.events") && memory.contains("cgroup.events"), "{cpu}, {memory}");
        // A memory.max without the memory.current and memory.stat it comes with.
        let (cpu, memory) = errors(&scope().without(&format!("{SCOPE}/memory.current")));
        assert_eq!(cpu, "ok");
        assert!(memory.starts_with(&format!("reading {SCOPE}/memory.current: ")), "{memory}");
        let (_, memory) = errors(&scope().with(&format!("{SCOPE}/memory.stat"), b"anon 1\nfile 2\n"));
        assert_eq!(memory, format!("parsing {SCOPE}/memory.stat: no inactive_file"));
        let (cpu, memory) = errors(&scope().with(&format!("{SCOPE}/cpu.max"), b"max\n").with(&format!("{SCOPE}/memory.max"), b"1G\n"));
        assert_eq!(cpu, format!("parsing {SCOPE}/cpu.max: not `<quota> <period>`"));
        assert_eq!(memory, format!("parsing {SCOPE}/memory.max: not a number"));
    }

    #[test]
    fn page_cache_over_the_limit_is_no_room_not_an_overflow() {
        // memory.current above memory.max (a limit just lowered), and inactive file cache above current.
        let over = scope().with(&format!("{SCOPE}/memory.current"), b"2147483648\n");
        assert_eq!(limits(&over, PROC_CGROUP, MOUNTINFO).1.limit.unwrap().available, 0);
        let cache = scope().with(&format!("{SCOPE}/memory.stat"), b"file 900\ninactive_file 4000000\n");
        assert_eq!(limits(&cache, PROC_CGROUP, MOUNTINFO).1.limit.unwrap().available, 1 << 30);
    }

    /// From a hybrid host (Linux 6.18, 4 cores), a process in `/build/job` of the cpu, cpuset and memory
    /// hierarchies: `/proc/self/cgroup`, and the cgroup lines of mountinfo.
    const V1_PROC_CGROUP: &[u8] = b"9:name=systemd:/
8:pids:/
4:memory:/build/job
3:cpuset:/build/job
2:cpuacct:/
1:cpu:/build/job
0::/
";
    const V1_MOUNTINFO: &[u8] = b"41 23 0:29 / /sys/fs/cgroup rw,relatime - tmpfs tmpfs rw,mode=755
42 41 0:30 / /sys/fs/cgroup/cpu rw,relatime - cgroup cgroup rw,cpu
43 41 0:31 / /sys/fs/cgroup/cpuacct rw,relatime - cgroup cgroup rw,cpuacct
44 41 0:32 / /sys/fs/cgroup/cpuset rw,relatime - cgroup cgroup rw,cpuset
45 41 0:33 / /sys/fs/cgroup/memory rw,relatime - cgroup cgroup rw,memory
50 41 0:38 / /sys/fs/cgroup/systemd rw,relatime - cgroup cgroup rw,name=systemd
51 41 0:39 / /sys/fs/cgroup/unified rw,relatime - cgroup2 cgroup2 rw
";
    /// `memory.limit_in_bytes` without a limit, with pages of 4 KiB.
    const V1_NO_LIMIT: &[u8] = b"9223372036854771712\n";
    /// The lines of a v1 `memory.stat` this crate must tell apart: the cgroup's own, then its subtree's.
    const V1_MEMORY_STAT: &[u8] = b"cache 0
rss 462848
inactive_file 0
hierarchical_memory_limit 2147483648
total_cache 708317184
total_rss 593920
total_inactive_file 641523712
total_active_file 66793472
";

    /// That host: 1.5 of the 3 cores of `/build`, 2 GiB of its 3 GiB, cores 0 and 2 of its 0 to 2.
    fn v1_host() -> Files {
        let mut files = Files::default();
        for controller in ["cpu", "cpuset", "memory"] {
            let root = format!("/sys/fs/cgroup/{controller}");
            files = files.with(&format!("{root}/cgroup.sane_behavior"), b"0\n");
            for dir in ["", "/build", "/build/job"] {
                files = files.with(&format!("{root}{dir}/cgroup.procs"), b"");
            }
        }
        for (dir, quota, cpus, limit) in [
            ("", &b"-1\n"[..], &b"0-3\n"[..], V1_NO_LIMIT),
            ("/build", b"300000\n", b"0-2\n", b"3221225472\n"),
            ("/build/job", b"150000\n", b"0,2\n", b"2147483648\n"),
        ] {
            files = files
                .with(&format!("/sys/fs/cgroup/cpu{dir}/cpu.cfs_quota_us"), quota)
                .with(&format!("/sys/fs/cgroup/cpu{dir}/cpu.cfs_period_us"), b"100000\n")
                .with(&format!("/sys/fs/cgroup/cpuset{dir}/cpuset.effective_cpus"), cpus)
                .with(&format!("/sys/fs/cgroup/memory{dir}/memory.limit_in_bytes"), limit)
                .with(&format!("/sys/fs/cgroup/memory{dir}/memory.usage_in_bytes"), b"731398144\n")
                .with(&format!("/sys/fs/cgroup/memory{dir}/memory.use_hierarchy"), b"1\n")
                .with(&format!("/sys/fs/cgroup/memory{dir}/memory.stat"), V1_MEMORY_STAT);
        }
        files
    }

    fn v1_place(controller: Controller) -> Place {
        place(V1_PROC_CGROUP, V1_MOUNTINFO, Some(controller)).unwrap()
    }

    #[test]
    fn a_v1_host_gives_the_smallest_limits_on_its_hierarchies() {
        let (cpu, memory) = limits(&v1_host(), V1_PROC_CGROUP, V1_MOUNTINFO);
        let q = cpu.limit.unwrap();
        assert_eq!((q.cores, q.quota, q.period), (1.5, Duration::from_millis(150), Duration::from_millis(100)));
        assert_eq!((q.cgroup.as_str(), cpu.whole_path), ("/build/job", true));
        let m = memory.limit.unwrap();
        // The subtree's page cache (`total_`), as the usage is the subtree's.
        assert_eq!((m.max, m.current, m.file, m.inactive_file), (2 << 30, 731_398_144, 708_317_184, 641_523_712));
        assert_eq!(m.available, (2 << 30) - (731_398_144 - 641_523_712));
        assert_eq!((m.cgroup.as_str(), memory.whole_path), ("/build/job", true));
        // A smaller one above holds.
        let above = v1_host()
            .with("/sys/fs/cgroup/cpu/build/cpu.cfs_quota_us", b"50000\n")
            .with("/sys/fs/cgroup/memory/build/memory.limit_in_bytes", b"1073741824\n");
        let (cpu, memory) = limits(&above, V1_PROC_CGROUP, V1_MOUNTINFO);
        let (q, m) = (cpu.limit.unwrap(), memory.limit.unwrap());
        assert_eq!((q.cores, q.cgroup.as_str(), m.max, m.cgroup.as_str()), (0.5, "/build", 1 << 30, "/build"));
    }

    #[test]
    fn a_v1_host_without_limits_has_none() {
        let root = V1_PROC_CGROUP.to_vec();
        let root = String::from_utf8(root).unwrap().replace("/build/job", "/");
        let (cpu, memory) = limits(&v1_host(), root.as_bytes(), V1_MOUNTINFO);
        assert_eq!((cpu.limit, cpu.whole_path, memory.limit, memory.whole_path), (None, true, None, true));
    }

    #[test]
    fn a_v1_container_sees_the_limits_from_its_mounts_root_down() {
        // Docker's bind mounts of the container's own cgroups; cpu and cpuacct on one hierarchy.
        let proc_cgroup = b"4:memory:/docker/c1\n3:cpu,cpuacct:/docker/c1\n1:name=systemd:/docker/c1\n";
        let mountinfo = b"60 50 0:33 /docker/c1 /sys/fs/cgroup/memory ro master:16 - cgroup cgroup rw,memory
61 50 0:30 /docker/c1 /sys/fs/cgroup/cpu,cpuacct ro master:15 - cgroup cgroup rw,cpu,cpuacct
";
        let files = Files::default()
            .with("/sys/fs/cgroup/cpu,cpuacct/cgroup.procs", b"1\n")
            .with("/sys/fs/cgroup/cpu,cpuacct/cpu.cfs_quota_us", b"200000\n")
            .with("/sys/fs/cgroup/cpu,cpuacct/cpu.cfs_period_us", b"100000\n")
            .with("/sys/fs/cgroup/memory/cgroup.procs", b"1\n")
            .with("/sys/fs/cgroup/memory/memory.limit_in_bytes", V1_NO_LIMIT);
        let (cpu, memory) = limits(&files, proc_cgroup, mountinfo);
        let q = cpu.limit.unwrap();
        assert_eq!((q.cores, q.cgroup.as_str(), cpu.whole_path), (2.0, "/docker/c1", false));
        assert_eq!((memory.limit, memory.whole_path), (None, false));
    }

    #[test]
    fn a_v1_limit_above_a_cgroup_without_use_hierarchy_does_not_hold() {
        // Before Linux 5.11: /build's 1 GiB is not for its children, whose memory is not charged to it.
        let files = v1_host()
            .with("/sys/fs/cgroup/memory/build/memory.limit_in_bytes", b"1073741824\n")
            .with("/sys/fs/cgroup/memory/build/memory.use_hierarchy", b"0\n");
        let m = limits(&files, V1_PROC_CGROUP, V1_MOUNTINFO).1;
        assert_eq!((m.limit.unwrap().max, m.whole_path), (2 << 30, true));
        // This process's own cgroup's limit holds for it whatever its use_hierarchy says.
        let own = v1_host().with("/sys/fs/cgroup/memory/build/job/memory.use_hierarchy", b"0\n");
        assert_eq!(limits(&own, V1_PROC_CGROUP, V1_MOUNTINFO).1.limit.unwrap().max, 2 << 30);
    }

    #[test]
    fn what_cannot_be_read_on_v1_is_an_error_not_no_limit() {
        let cpu = |files: &Files| cpu_limit(&v1_place(Controller::Cpu), &|p| files.read(p)).unwrap_err().to_string();
        let memory = |files: &Files| memory_limit(&v1_place(Controller::Memory), &|p| files.read(p)).unwrap_err().to_string();
        let cpus = |files: &Files| cpuset(&v1_place(Controller::Cpuset), &|p| files.read(p)).unwrap_err().to_string();
        let (c, m, s) = ("/sys/fs/cgroup/cpu/build", "/sys/fs/cgroup/memory/build", "/sys/fs/cgroup/cpuset/build/job");
        let reads = |error: String, file: &str| assert!(error.starts_with(&format!("reading {file}: ")), "{error}");
        reads(cpu(&v1_host().deny(&format!("{c}/cpu.cfs_quota_us"))), &format!("{c}/cpu.cfs_quota_us"));
        reads(cpu(&v1_host().without(&format!("{c}/cpu.cfs_period_us"))), &format!("{c}/cpu.cfs_period_us"));
        reads(cpu(&v1_host().without(&format!("{c}/job/cgroup.procs"))), &format!("{c}/job/cgroup.procs"));
        reads(cpu(&v1_host().deny("/sys/fs/cgroup/cpu/cgroup.sane_behavior")), "/sys/fs/cgroup/cpu/cgroup.sane_behavior");
        reads(memory(&v1_host().deny(&format!("{m}/memory.limit_in_bytes"))), &format!("{m}/memory.limit_in_bytes"));
        reads(memory(&v1_host().without(&format!("{m}/memory.usage_in_bytes"))), &format!("{m}/memory.usage_in_bytes"));
        reads(memory(&v1_host().deny(&format!("{m}/memory.use_hierarchy"))), &format!("{m}/memory.use_hierarchy"));
        reads(cpus(&v1_host().without(&format!("{s}/cpuset.effective_cpus"))), &format!("{s}/cpuset.effective_cpus"));
        let zero = v1_host().with(&format!("{c}/cpu.cfs_period_us"), b"0\n");
        assert_eq!(cpu(&zero), format!("parsing {c}/cpu.cfs_period_us: a zero period"));
        let max = v1_host().with(&format!("{m}/memory.limit_in_bytes"), b"max\n");
        assert_eq!(memory(&max), format!("parsing {m}/memory.limit_in_bytes: not a number"));
    }

    #[test]
    fn a_controller_is_read_where_the_host_has_it() {
        // Hybrid, with only `cpuset` on v1, which is not `cpu`.
        let at = place(b"5:cpuset:/\n0::/init.scope\n", MOUNTINFO, Some(Controller::Cpu)).unwrap();
        assert_eq!((at.version, at.leaf().as_path()), (Version::V2, Path::new("/sys/fs/cgroup/init.scope")));
        // Only the systemd hierarchy on v1: the controllers are on v2.
        let systemd_v1 = b"1:name=systemd:/init.scope\n0::/init.scope\n";
        assert_eq!(place(systemd_v1, MOUNTINFO, Some(Controller::Cpu)).unwrap().leaf(), Path::new("/sys/fs/cgroup/init.scope"));
        // The pressure files are v2's, whatever is on v1.
        assert_eq!(place(V1_PROC_CGROUP, V1_MOUNTINFO, None).unwrap().leaf(), Path::new("/sys/fs/cgroup/unified"));
        // On v1 with no mount that shows it: unknown.
        let unmounted = place(V1_PROC_CGROUP, MOUNTINFO, Some(Controller::Memory));
        assert!(matches!(unmounted, Err(Error::NoCgroupV1(r)) if r.contains("no mount")));
        let outside = place(b"4:memory:/../job\n", V1_MOUNTINFO, Some(Controller::Memory));
        assert!(matches!(outside, Err(Error::NoCgroupV1(r)) if r.contains("outside its cgroup namespace")));
        // On no hierarchy at all.
        let neither = place(b"1:cpu:/\n", V1_MOUNTINFO, Some(Controller::Memory));
        assert!(matches!(neither, Err(Error::NoCgroupV2(r)) if r.contains("on no cgroup v1 hierarchy")));
        let twice = place(b"2:cpu:/a\n1:cpu:/b\n", V1_MOUNTINFO, Some(Controller::Cpu));
        assert!(matches!(twice, Err(Error::Parse { reason: "a controller on two hierarchies", .. })));
        let no_options = place(b"1:cpu:/\n", b"42 41 0:30 / /sys/fs/cgroup/cpu rw - cgroup cgroup\n", Some(Controller::Cpu));
        assert!(matches!(no_options, Err(Error::Parse { reason: "a cgroup mount has no options", .. })));
    }

    #[test]
    fn memory_high_is_a_limit_of_its_own() {
        let high =
            |files: &Files| memory_high(&place(PROC_CGROUP, MOUNTINFO, Some(Controller::Memory)).unwrap(), &|p| files.read(p)).unwrap();
        assert_eq!(high(&scope()), CgroupLimit { limit: None, whole_path: true });
        // Only a memory.high: no memory.max, and the throttle is seen.
        let files = scope().with(&format!("{SCOPE}/memory.max"), b"max\n").with(&format!("{SCOPE}/memory.high"), b"536870912\n");
        assert_eq!(limits(&files, PROC_CGROUP, MOUNTINFO).1.limit, None);
        let h = high(&files).limit.unwrap();
        assert_eq!((h.high, h.current, h.available), (512 << 20, 1_224_704, (512 << 20) - (1_224_704 - 24_576)));
        assert_eq!(h.cgroup, "/system.slice/run-rcc3a4a1d98cc4e4cafbf990afc5d1918.scope");
        // The slice's is larger, but its 2 GiB are used.
        let slice = files.with("/sys/fs/cgroup/system.slice/memory.high", b"2147483648\n");
        let h = high(&slice).limit.unwrap();
        assert_eq!((h.high, h.available), (512 << 20, 0));
        // Cgroup v1 has none.
        let v1 = memory_high(&v1_place(Controller::Memory), &|p| v1_host().read(p)).unwrap();
        assert_eq!(v1, CgroupLimit { limit: None, whole_path: true });
    }

    #[test]
    fn the_swap_limit_is_the_smallest_and_what_any_leaves() {
        let at = place(PROC_CGROUP, MOUNTINFO, Some(Controller::Memory)).unwrap();
        let swap = |files: &Files| swap_limit(&at, &|p| files.read(p));
        assert_eq!(swap(&scope()).unwrap(), CgroupLimit { limit: None, whole_path: true });
        let files = scope()
            .with(&format!("{SCOPE}/memory.swap.max"), b"1000000\n")
            .with(&format!("{SCOPE}/memory.swap.current"), b"4096\n")
            .with("/sys/fs/cgroup/system.slice/memory.swap.max", b"2000000\n")
            .with("/sys/fs/cgroup/system.slice/memory.swap.current", b"1500000\n");
        let s = swap(&files).unwrap().limit.unwrap();
        assert_eq!((s.max, s.current, s.available), (1_000_000, 4096, 500_000));
        // No swap at all is a limit of 0, not none.
        let off = files.with(&format!("{SCOPE}/memory.swap.max"), b"0\n");
        assert_eq!(swap(&off).unwrap().limit.map(|s| (s.max, s.available)), Some((0, 0)));
        let gone = off.without(&format!("{SCOPE}/memory.swap.current"));
        assert!(swap(&gone).unwrap_err().to_string().contains("memory.swap.current"));
        // V1 limits memory and swap together: no answer for swap alone.
        let v1 = swap_limit(&v1_place(Controller::Memory), &|p| v1_host().read(p));
        assert!(matches!(v1, Err(Error::NoCgroupV2(r)) if r.contains("swap alone")));
    }

    #[test]
    fn the_cpuset_is_the_nearest_cgroups_with_the_controller() {
        let at = place(PROC_CGROUP, MOUNTINFO, Some(Controller::Cpuset)).unwrap();
        let cpus = |files: &Files| cpuset(&at, &|p| files.read(p));
        assert_eq!(cpus(&scope()).unwrap(), CgroupLimit { limit: None, whole_path: true });
        let files = scope()
            .with("/sys/fs/cgroup/cpuset.cpus.effective", b"0-3\n")
            .with("/sys/fs/cgroup/system.slice/cpuset.cpus.effective", b"1-2\n");
        assert_eq!(cpus(&files).unwrap().limit, Some(Cpuset { cpus: vec![1, 2], cgroup: "/system.slice".to_owned() }));
        let own = files.with(&format!("{SCOPE}/cpuset.cpus.effective"), b"2\n");
        assert_eq!(cpus(&own).unwrap().limit.unwrap().cpus, [2]);
        assert!(cpus(&own.deny(&format!("{SCOPE}/cpuset.cpus.effective"))).is_err());
        let v1 = cpuset(&v1_place(Controller::Cpuset), &|p| v1_host().read(p)).unwrap();
        assert_eq!(v1, CgroupLimit { limit: Some(Cpuset { cpus: vec![0, 2], cgroup: "/build/job".to_owned() }), whole_path: true });
    }

    #[test]
    fn refuses_a_cgroup_it_cannot_place() {
        let no_cgroup = |proc_cgroup: &[u8], mountinfo: &[u8]| match place(proc_cgroup, mountinfo, None) {
            Err(Error::NoCgroupV2(r)) => r,
            other => panic!("{other:?}"),
        };
        assert!(no_cgroup(b"0::/../../init.scope\n", MOUNTINFO).contains("outside its cgroup namespace"));
        assert!(no_cgroup(b"0::/gone (deleted)\n", MOUNTINFO).contains("removed"));
        assert!(no_cgroup(PROC_CGROUP, b"31 24 0:26 / /sys/fs/cgroup rw - tmpfs tmpfs rw\n").contains("no cgroup2 mount"));
        assert!(no_cgroup(PROC_CGROUP, b"31 24 0:26 /user.slice /sys/fs/cgroup rw - cgroup2 cgroup2 rw\n").contains("no cgroup2 mount"));
        assert!(no_cgroup(b"0::/a\n", b"31 24 0:26 /.. /sys/fs/cgroup rw - cgroup2 cgroup2 rw\n").contains("no cgroup2 mount"));
        // `unshare --cgroup` alone (the VM's lines): the cgroup shows as `/`, but the mount is the host's,
        // whose root is two levels above the namespace's. Reading `/sys/fs/cgroup` would read the root's.
        let host_mount =
            b"270 267 0:26 /../.. /sys/fs/cgroup rw,nosuid,nodev,noexec,relatime - cgroup2 cgroup2 rw,nsdelegate,memory_recursiveprot\n";
        assert!(no_cgroup(b"0::/\n", host_mount).contains("no cgroup2 mount"));
        let parse_error = |proc_cgroup: &[u8], mountinfo: &[u8]| match place(proc_cgroup, mountinfo, None) {
            Err(Error::Parse { reason, .. }) => reason,
            other => panic!("{other:?}"),
        };
        assert_eq!(parse_error(b"0:/a\n", MOUNTINFO), "a line is not id:controllers:path");
        assert_eq!(parse_error(b"0::/a\n0::/b\n", MOUNTINFO), "two cgroup v2 lines");
        assert_eq!(parse_error(b"0::a\n", MOUNTINFO), "a cgroup path is not absolute");
        assert_eq!(parse_error(b"0::/a/./b\n", MOUNTINFO), "a cgroup path has a `.`");
        assert_eq!(parse_error(PROC_CGROUP, b"31 24 0:26 /\n"), "a line has too few fields");
        assert_eq!(parse_error(PROC_CGROUP, b"31 24 0:26 / /sys/fs/cgroup rw cgroup2 cgroup2 rw\n"), "a line has no ` - `");
        assert_eq!(parse_error(PROC_CGROUP, b"31 24 0:26 / /sys/fs/cgroup rw -\n"), "a line has no filesystem type");
        assert_eq!(parse_error(PROC_CGROUP, b"31 24 0:26 / /sys/fs/\\04 rw - cgroup2 cgroup2 rw\n"), "a bad escape in a path");
        assert_eq!(parse_error(PROC_CGROUP, b"31 24 0:26 / /sys/fs/\\777 rw - cgroup2 cgroup2 rw\n"), "a bad escape in a path");
    }

    #[test]
    fn the_cgroup_files_are_parsed_strictly() {
        assert_eq!(cpu_max(b"max 100000\n"), Ok(None));
        assert_eq!(cpu_max(b"1000 1000000\n"), Ok(Some((1000, 1_000_000))));
        assert_eq!(cpu_max(b"100000\n"), Err("not `<quota> <period>`"));
        assert_eq!(cpu_max(b"1 2 3\n"), Err("not `<quota> <period>`"));
        assert_eq!(cpu_max(b"max 0\n"), Err("a zero period"));
        assert_eq!(cpu_max(b"0 100000\n"), Err("a zero quota"));
        assert_eq!(cpu_max(b"-1 100000\n"), Err("not a number"));
        assert_eq!(cpu_max(b"max max\n"), Err("not a number"));
        assert_eq!(limit(b"max\n"), Ok(None));
        assert_eq!(limit(b"0\n"), Ok(Some(0)));
        assert_eq!(limit(b"18446744073709551615\n"), Ok(Some(u64::MAX)));
        assert_eq!(limit(b"18446744073709551616\n"), Err("a number out of range"));
        assert_eq!(limit(b"\n"), Err("not a number"));
        assert_eq!(cfs_quota(b"-1\n"), Ok(None));
        assert_eq!(cfs_quota(b"0\n"), Err("a zero quota"));
        assert_eq!(cfs_quota(b"-2\n"), Err("not a number"));
        assert_eq!(limit_in_bytes(V1_NO_LIMIT), Ok(None));
        // With pages of 64 KiB, and before Linux 3.19 (2^63 - 1).
        assert_eq!(limit_in_bytes(b"9223372036854710272\n"), Ok(None));
        assert_eq!(limit_in_bytes(b"9223372036854775807\n"), Ok(None));
        assert_eq!(limit_in_bytes(b"9223372036854706176\n"), Ok(Some(9_223_372_036_854_706_176)));
        assert_eq!(cpu_list(b"0-2,5,7-8\n"), Ok(vec![0, 1, 2, 5, 7, 8]));
        assert_eq!(cpu_list(b"\n"), Err("no cores"));
        assert_eq!(cpu_list(b"0,,2\n"), Err("not a number"));
        assert_eq!(cpu_list(b"3-1\n"), Err("a range of cores backwards or out of range"));
        assert_eq!(cpu_list(b"0-4294967295\n"), Err("a range of cores backwards or out of range"));
        assert_eq!(cpu_list(b"0-2,2\n"), Err("cores not in ascending order"));
        assert_eq!(memory_stat(MEMORY_STAT, V2_KEYS), Ok((24_576, 24_576)));
        assert_eq!(memory_stat(b"file 1\nfile 2\ninactive_file 1\n", V2_KEYS), Err("a key twice"));
        assert_eq!(memory_stat(b"file\n", V2_KEYS), Err("a line is not `<key> <value>`"));
        assert_eq!(memory_stat(b"inactive_file 1\n", V2_KEYS), Err("no page cache key (file, or total_cache on v1)"));
    }

    #[test]
    fn every_truncation_of_a_real_file_is_read_without_a_panic() {
        for at in 0..=MOUNTINFO.len() {
            let _ = place(PROC_CGROUP, &MOUNTINFO[..at], None);
        }
        for at in 0..=PROC_CGROUP.len() {
            let _ = place(&PROC_CGROUP[..at], MOUNTINFO, None);
        }
        for at in 0..=MEMORY_STAT.len() {
            if let Ok((file, inactive)) = memory_stat(&MEMORY_STAT[..at], V2_KEYS) {
                assert!(file <= 24_576 && inactive <= 24_576);
            }
        }
    }
}

#[cfg(test)]
mod props {
    use std::collections::BTreeSet;

    use proptest::prelude::*;

    use super::*;

    /// Cores as the kernel writes them, runs joined to ranges.
    fn written(cpus: &BTreeSet<u32>) -> String {
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for &cpu in cpus {
            match runs.last_mut() {
                Some((_, last)) if cpu.checked_sub(1) == Some(*last) => *last = cpu,
                _ => runs.push((cpu, cpu)),
            }
        }
        let runs: Vec<String> = runs.iter().map(|(a, b)| if a == b { a.to_string() } else { format!("{a}-{b}") }).collect();
        format!("{}\n", runs.join(","))
    }

    proptest! {
        #[test]
        fn a_cpu_list_reads_back_as_written(cpus in prop::collection::btree_set(0..300u32, 1..100)) {
            prop_assert_eq!(cpu_list(written(&cpus).as_bytes()), Ok(cpus.into_iter().collect::<Vec<_>>()));
        }

        #[test]
        fn a_cpu_list_like_text_is_never_a_panic_and_always_ascending(raw in "[0-9,-]{0,24}\n?") {
            if let Ok(cpus) = cpu_list(raw.as_bytes()) {
                prop_assert!(!cpus.is_empty() && cpus.is_sorted_by(|a, b| a < b));
            }
        }

        #[test]
        fn place_is_never_a_panic(
            cgroup in "([0-9]{1,2}:(cpu|memory|cpuset|cpu,cpuacct|):/?[a-z./]{0,8}\n){0,4}",
            mountinfo in "([0-9 ]{0,6}/[a-z./]{0,6} /[a-z\\\\0-7]{0,8} rw - cgroup2? cgroup( rw,(cpu|memory))?\n){0,4}",
        ) {
            for c in [None, Some(Controller::Cpu), Some(Controller::Cpuset), Some(Controller::Memory)] {
                let _ = place(cgroup.as_bytes(), mountinfo.as_bytes(), c);
            }
        }
    }
}
