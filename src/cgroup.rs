//! This process's cgroup v2 limits: where its cgroup is (`/proc/self/cgroup` and
//! `/proc/self/mountinfo`), the smallest `cpu.max` and `memory.max` from it up to the root, and what
//! the memory limits leave (`memory.current`, `memory.stat`). Pure: the files are read through the
//! function the caller passes, so this is tested on every platform.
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

use crate::{CgroupLimit, CpuQuota, Error, MemoryLimit};

/// How the cgroup files are read: `std::fs::read` on Linux, a map in the tests.
pub(crate) type Reader<'a> = &'a dyn Fn(&Path) -> io::Result<Vec<u8>>;

/// The controllers this crate reads limits from. [`place`] takes `None` for the pressure files, which
/// every cgroup has.
#[derive(Clone, Copy)]
pub(crate) enum Controller {
    Cpu,
    Memory,
}

/// Where this process's cgroup v2 directory is.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Place {
    /// The cgroup2 mount point (`/sys/fs/cgroup`).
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

/// Finds this process's cgroup v2 directory from `/proc/self/cgroup` and `/proc/self/mountinfo`.
///
/// `controller` is the one the caller reads: when `/proc/self/cgroup` puts it on a cgroup v1
/// hierarchy (a v1 or hybrid host), its v2 files say nothing and this is an error.
pub(crate) fn place(proc_cgroup: &[u8], mountinfo: &[u8], controller: Option<Controller>) -> Result<Place, Error> {
    let path = v2_path(proc_cgroup, controller)?;
    let parts = components(&path)?;
    let mounts = cgroup2_mounts(mountinfo).map_err(|reason| Error::Parse { file: "/proc/self/mountinfo", reason })?;
    // The mount whose root holds this cgroup; of several (bind mounts), the one that shows the most
    // cgroups above it, so that no limit visible in one of them is missed.
    let mut found: Option<(Vec<String>, PathBuf, String)> = None;
    for (root, mount) in mounts {
        let Ok(root_parts) = components(&root) else { continue };
        if parts.starts_with(&root_parts) && found.as_ref().is_none_or(|(r, _, _)| root_parts.len() < r.len()) {
            found = Some((root_parts, mount, root));
        }
    }
    let (root_parts, mount, root) =
        found.ok_or(Error::NoCgroupV2("no cgroup2 mount in /proc/self/mountinfo holds this process's cgroup"))?;
    let below = parts.get(root_parts.len()..).unwrap_or_default().to_vec();
    Ok(Place { mount, root, below })
}

/// The path of the `0::<path>` line.
fn v2_path(raw: &[u8], controller: Option<Controller>) -> Result<String, Error> {
    let parse = |reason| Error::Parse { file: "/proc/self/cgroup", reason };
    let text = std::str::from_utf8(raw).map_err(|_| parse("not UTF-8"))?;
    let mut v2 = None;
    for line in text.lines().filter(|l| !l.is_empty()) {
        let mut fields = line.splitn(3, ':');
        let (Some(id), Some(controllers), Some(path)) = (fields.next(), fields.next(), fields.next()) else {
            return Err(parse("a line is not id:controllers:path"));
        };
        if id == "0" && controllers.is_empty() {
            if v2.replace(path).is_some() {
                return Err(parse("two cgroup v2 lines"));
            }
        } else if let Some(c) = controller {
            let name = match c {
                Controller::Cpu => "cpu",
                Controller::Memory => "memory",
            };
            if controllers.split(',').any(|n| n == name) {
                return Err(Error::NoCgroupV2(match c {
                    Controller::Cpu => "the cpu controller is on a cgroup v1 hierarchy, which this crate doesn't read",
                    Controller::Memory => "the memory controller is on a cgroup v1 hierarchy, which this crate doesn't read",
                }));
            }
        }
    }
    let path = v2.ok_or(Error::NoCgroupV2("no 0:: line in /proc/self/cgroup: a cgroup v1 host"))?;
    if path.ends_with(" (deleted)") {
        return Err(Error::NoCgroupV2("this process's cgroup was removed"));
    }
    Ok(path.to_owned())
}

/// `/a/b` as `["a", "b"]`; `/` as none.
fn components(path: &str) -> Result<Vec<String>, Error> {
    let rest = path.strip_prefix('/').ok_or(Error::Parse { file: "/proc/self/cgroup", reason: "a cgroup path is not absolute" })?;
    let mut parts = Vec::new();
    for part in rest.split('/').filter(|p| !p.is_empty()) {
        match part {
            // A cgroup above the reader's cgroup namespace root shows as `/..` (cgroup_namespaces(7)).
            ".." => return Err(Error::NoCgroupV2("this process's cgroup is outside its cgroup namespace")),
            "." => return Err(Error::Parse { file: "/proc/self/cgroup", reason: "a cgroup path has a `.`" }),
            _ => parts.push(part.to_owned()),
        }
    }
    Ok(parts)
}

/// Each cgroup2 mount's root (field 4) and mount point (field 5), in the order of mountinfo
/// (proc(5)): `<id> <parent> <major:minor> <root> <mount point> <options> [<optional>...] - <type> ...`.
/// Of several mounts on one mount point only the last is visible, so only that one is given.
fn cgroup2_mounts(raw: &[u8]) -> Result<Vec<(String, PathBuf)>, &'static str> {
    let text = std::str::from_utf8(raw).map_err(|_| "not UTF-8")?;
    let mut mounts = Vec::new();
    for line in text.lines().filter(|l| !l.is_empty()) {
        let fields: Vec<&str> = line.split(' ').collect();
        let (Some(root), Some(mount)) = (fields.get(3), fields.get(4)) else { return Err("a line has too few fields") };
        let mut after_options = fields.iter().skip(6).skip_while(|f| **f != "-");
        after_options.next().ok_or("a line has no ` - `")?;
        if *after_options.next().ok_or("a line has no filesystem type")? == "cgroup2" {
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
    required(read, &place.leaf().join("cgroup.controllers")).map(drop)
}

/// Whether the highest cgroup visible is the root. The root has no `cgroup.events`; every other
/// cgroup has one (cgroup-v2.rst), the root of a cgroup namespace or of a subtree's mount too.
fn whole_path(place: &Place, read: Reader<'_>) -> Result<bool, Error> {
    Ok(optional(read, &place.dir(0).join("cgroup.events"))?.is_none())
}

/// The smallest `cpu.max` quota from this process's cgroup up; of two the same, the one nearer it.
pub(crate) fn cpu_limit(place: &Place, read: Reader<'_>) -> Result<CgroupLimit<CpuQuota>, Error> {
    let mut tightest: Option<(u64, u64, usize)> = None;
    for depth in place.upward() {
        let file = place.dir(depth).join("cpu.max");
        let Some(raw) = optional(read, &file)? else { continue };
        let Some((quota, period)) = cpu_max(&raw).map_err(|reason| Error::CgroupParse { file, reason })? else { continue };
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

/// The smallest `memory.max` from this process's cgroup up, and the least any limit on the way leaves.
pub(crate) fn memory_limit(place: &Place, read: Reader<'_>) -> Result<CgroupLimit<MemoryLimit>, Error> {
    let mut tightest: Option<MemoryLimit> = None;
    let mut available = u64::MAX;
    for depth in place.upward() {
        let dir = place.dir(depth);
        let file = dir.join("memory.max");
        let Some(raw) = optional(read, &file)? else { continue };
        let Some(max) = limit(&raw).map_err(|reason| Error::CgroupParse { file, reason })? else { continue };
        // A cgroup with a memory.max has these too: not finding them is an error.
        let file = dir.join("memory.current");
        let raw = required(read, &file)?;
        let current = number(&raw).map_err(|reason| Error::CgroupParse { file, reason })?;
        let file = dir.join("memory.stat");
        let raw = required(read, &file)?;
        let (file_bytes, inactive_file) = memory_stat(&raw).map_err(|reason| Error::CgroupParse { file, reason })?;
        // The inactive file cache is the kernel's first to reclaim before the limit bites.
        let left = max.saturating_sub(current.saturating_sub(inactive_file));
        available = available.min(left);
        if tightest.as_ref().is_none_or(|t| max < t.max) {
            tightest = Some(MemoryLimit { max, current, file: file_bytes, inactive_file, available: 0, cgroup: place.name(depth) });
        }
    }
    let limit = tightest.map(|t| MemoryLimit { available: available.min(t.max), ..t });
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

/// `memory.max`: bytes, or `max` for no limit (`None`).
fn limit(raw: &[u8]) -> Result<Option<u64>, &'static str> {
    if raw.trim_ascii() == b"max" { Ok(None) } else { number(raw).map(Some) }
}

/// One whole number, with the newline the kernel ends it with.
fn number(raw: &[u8]) -> Result<u64, &'static str> {
    let digits = raw.trim_ascii();
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Err("not a number");
    }
    std::str::from_utf8(digits).ok().and_then(|d| d.parse().ok()).ok_or("a number out of range")
}

/// `memory.stat`'s `file` (all the page cache) and `inactive_file`, in bytes.
fn memory_stat(raw: &[u8]) -> Result<(u64, u64), &'static str> {
    let (mut file, mut inactive) = (None, None);
    for line in raw.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let space = line.iter().position(|&b| b == b' ').ok_or("a line is not `<key> <value>`")?;
        let (key, value) = line.split_at(space);
        let slot = match key {
            b"file" => &mut file,
            b"inactive_file" => &mut inactive,
            _ => continue,
        };
        if slot.replace(number(value)?).is_some() {
            return Err("a key twice");
        }
    }
    Ok((file.ok_or("no file")?, inactive.ok_or("no inactive_file")?))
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

    #[test]
    fn v1_and_hybrid_hosts_are_not_read() {
        let v1 = b"12:pids:/user.slice/user-1000.slice\n4:cpu,cpuacct:/user.slice\n3:memory:/user.slice/user-1000.slice\n1:name=systemd:/user.slice/user-1000.slice/session-2.scope\n";
        for c in [Controller::Cpu, Controller::Memory] {
            assert!(matches!(place(v1, MOUNTINFO, Some(c)), Err(Error::NoCgroupV2(r)) if r.contains("cgroup v1")));
        }
        // Hybrid: the unified hierarchy holds no controllers; they are on v1.
        let hybrid = [&v1[..], b"0::/user.slice/user-1000.slice/session-2.scope\n"].concat();
        assert!(matches!(place(&hybrid, MOUNTINFO, Some(Controller::Cpu)), Err(Error::NoCgroupV2(r)) if r.contains("cpu controller")));
        assert!(
            matches!(place(&hybrid, MOUNTINFO, Some(Controller::Memory)), Err(Error::NoCgroupV2(r)) if r.contains("memory controller"))
        );
        // Only `cpuset` on v1, which is not `cpu`.
        assert!(place(b"5:cpuset:/\n0::/init.scope\n", MOUNTINFO, Some(Controller::Cpu)).is_ok());
        // Only the systemd hierarchy on v1: the controllers are on v2.
        let systemd_v1 = b"1:name=systemd:/init.scope\n0::/init.scope\n";
        assert_eq!(place(systemd_v1, MOUNTINFO, Some(Controller::Cpu)).unwrap().leaf(), Path::new("/sys/fs/cgroup/init.scope"));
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
        assert_eq!(memory_stat(MEMORY_STAT), Ok((24_576, 24_576)));
        assert_eq!(memory_stat(b"file 1\nfile 2\ninactive_file 1\n"), Err("a key twice"));
        assert_eq!(memory_stat(b"file\n"), Err("a line is not `<key> <value>`"));
        assert_eq!(memory_stat(b"inactive_file 1\n"), Err("no file"));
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
            if let Ok((file, inactive)) = memory_stat(&MEMORY_STAT[..at]) {
                assert!(file <= 24_576 && inactive <= 24_576);
            }
        }
    }
}
