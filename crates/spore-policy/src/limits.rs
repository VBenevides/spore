//! Per-operation CPU and memory limits.
//!
//! Two simple knobs: a maximum number of CPU cores and a maximum amount of
//! memory. The core limit is a CPU affinity mask, so a command cannot run on
//! more cores than the limit. The memory limit is a cgroup v2 `memory.max`, so
//! the kernel stops the work instead of the host running out of memory.
//!
//! A limit that this host cannot enforce is refused before the command starts.
//! No limit is ignored silently.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::Command;

/// Smallest memory limit, in bytes. Below this, a shell cannot start.
pub const MIN_MEMORY_BYTES: u64 = 64 * 1024 * 1024;
/// Largest memory limit, in bytes.
pub const MAX_MEMORY_BYTES: u64 = 1024 * 1024 * 1024 * 1024;
/// Largest core count. A limit above the host count simply uses every core.
pub const MAX_CORES: u16 = 256;
/// cgroup v2 mount point.
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// The two limits a session can set. `None` means no limit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_cores: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
}

impl Limits {
    /// Build from the stored settings, where 0 means no limit.
    pub fn from_settings(cores: u16, memory_mb: u64) -> Self {
        Self {
            cpu_cores: (cores > 0).then_some(cores),
            memory_bytes: (memory_mb > 0).then_some(memory_mb.saturating_mul(1024 * 1024)),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.cpu_cores.is_none() && self.memory_bytes.is_none()
    }

    /// Check the stored values before any command runs.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(cores) = self.cpu_cores
            && !(1..=MAX_CORES).contains(&cores)
        {
            return Err(format!("core limit must be 1..{MAX_CORES}"));
        }
        if let Some(bytes) = self.memory_bytes
            && !(MIN_MEMORY_BYTES..=MAX_MEMORY_BYTES).contains(&bytes)
        {
            return Err(format!(
                "memory limit must be {MIN_MEMORY_BYTES}..{MAX_MEMORY_BYTES} bytes"
            ));
        }
        Ok(())
    }

    /// Create the cgroup for one operation. `None` means the limits do not
    /// need a cgroup, or that this host keeps no writable cgroup for the user.
    pub fn prepare(&self) -> Result<Option<Cgroup>, crate::ExecutionError> {
        self.validate()
            .map_err(crate::ExecutionError::Denied)?;
        let Some(bytes) = self.memory_bytes else {
            return Ok(None);
        };
        match cgroup::create(bytes) {
            Ok(Some(cgroup)) => Ok(Some(cgroup)),
            // A limit that this host cannot enforce stops the command. No
            // limit is ignored silently.
            Ok(None) => Err(crate::ExecutionError::Denied(
                "memory limit cannot be enforced here: no writable cgroup".into(),
            )),
            Err(error) => Err(crate::ExecutionError::Failed(format!(
                "memory limit cannot be enforced here: {error}"
            ))),
        }
    }

    /// Apply the limits to a command that is about to start. The affinity mask
    /// is fixed here, and the cgroup entry is written after the fork, so the
    /// child enters the cgroup before it runs any code of its own.
    pub fn apply(
        &self,
        command: &mut Command,
        cgroup: Option<&Cgroup>,
    ) -> Result<(), crate::ExecutionError> {
        use std::os::unix::process::CommandExt;
        let mask = match self.cpu_cores {
            Some(cores) => Some(affinity::for_cores(cores).map_err(|error| {
                crate::ExecutionError::Failed(format!("core limit cannot be applied: {error}"))
            })?),
            None => None,
        };
        let procs = cgroup.map(|cgroup| cgroup.procs());
        if mask.is_none() && procs.is_none() {
            return Ok(());
        }
        // The closure runs between fork and exec, so it only touches preallocated
        // data and async-signal-safe calls.
        unsafe {
            command.pre_exec(move || {
                if let Some(mask) = &mask {
                    mask.apply()?;
                }
                if let Some(path) = &procs {
                    restrict::enter(path)?;
                }
                Ok(())
            });
        }
        Ok(())
    }
}

/// A cgroup that holds one operation. Removing it kills any process that stayed
/// behind, so a cancelled command cannot keep burning memory.
#[derive(Debug)]
pub struct Cgroup {
    path: PathBuf,
}

impl Cgroup {
    fn procs(&self) -> PathBuf {
        self.path.join("cgroup.procs")
    }
}

impl Drop for Cgroup {
    fn drop(&mut self) {
        // Best effort: a leftover process keeps the directory alive until it
        // exits. `cgroup.kill` asks the kernel to stop it now.
        let _ = std::fs::write(self.path.join("cgroup.kill"), b"1");
        let _ = std::fs::remove_dir(&self.path);
    }
}

mod restrict {
    use std::io;
    use std::path::Path;

    /// Move this process into the cgroup. Called between fork and exec.
    pub fn enter(path: &Path) -> io::Result<()> {
        std::fs::write(path, b"0")
    }
}

mod affinity {
    use std::io;

    /// A fixed CPU set built from the cores this process may already use.
    #[derive(Debug)]
    pub struct Mask {
        pub(crate) set: libc::cpu_set_t,
    }

    impl Mask {
        /// Apply the mask to the calling process. Called between fork and exec.
        pub fn apply(&self) -> io::Result<()> {
            // SAFETY: the set is built by for_cores and lives as long as the call.
            let result = unsafe {
                libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &self.set)
            };
            if result == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }
    }

    /// Keep the first `cores` cores of the current affinity set. A count above
    /// the host count keeps every allowed core.
    pub fn for_cores(cores: u16) -> io::Result<Mask> {
        let mut current = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
        // SAFETY: the set is zeroed and the size matches the type.
        let result = unsafe {
            libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut current)
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut set = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
        let mut kept = 0u16;
        for cpu in 0..libc::CPU_SETSIZE as usize {
            if kept == cores {
                break;
            }
            // SAFETY: cpu is below CPU_SETSIZE.
            if unsafe { libc::CPU_ISSET(cpu, &current) } {
                // SAFETY: cpu is below CPU_SETSIZE.
                unsafe { libc::CPU_SET(cpu, &mut set) };
                kept += 1;
            }
        }
        if kept == 0 {
            return Err(io::Error::other("the process has no allowed core"));
        }
        Ok(Mask { set })
    }
}

mod cgroup {
    use super::{CGROUP_ROOT, Cgroup};
    use std::io;
    use std::path::{Path, PathBuf};

    /// Create `spore-<pid>-<n>` under the closest writable cgroup and set
    /// `memory.max`. A host without a delegated cgroup gives Ok(None), and the
    /// caller decides how to report that.
    pub fn create(memory_bytes: u64) -> io::Result<Option<Cgroup>> {
        let base = Path::new(CGROUP_ROOT);
        let relative = match own_cgroup() {
            Some(relative) => relative,
            None => return Ok(None),
        };
        let relative = relative.to_string_lossy();
        let start = base.join(relative.trim_start_matches('/'));
        let mut directory = Some(start.as_path());
        let mut attempts = 0;
        while let Some(parent) = directory {
            if attempts > 8 || !parent.starts_with(base) || parent == base {
                break;
            }
            attempts += 1;
            if let Some(cgroup) = try_create(parent, memory_bytes)? {
                return Ok(Some(cgroup));
            }
            directory = parent.parent();
        }
        Ok(None)
    }

    /// A counter that keeps two operations of the same process apart.
    fn unique() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    fn try_create(parent: &Path, memory_bytes: u64) -> io::Result<Option<Cgroup>> {
        // The memory controller must be delegated to the child cgroup.
        enable_controller(parent, "memory");
        let name = format!("spore-{}-{}", std::process::id(), unique());
        let path = parent.join(name);
        match std::fs::create_dir(&path) {
            Ok(()) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        }
        let limit = path.join("memory.max");
        let written = std::fs::write(&limit, memory_bytes.to_string().as_bytes());
        if let Err(error) = written {
            let _ = std::fs::remove_dir(&path);
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
            ) {
                return Ok(None);
            }
            return Err(error);
        }
        // Swap would let the operation exceed the limit, so it stays off when
        // the host exposes the file.
        let _ = std::fs::write(path.join("memory.swap.max"), b"0");
        Ok(Some(Cgroup { path }))
    }

    fn enable_controller(parent: &Path, name: &str) {
        let control = parent.join("cgroup.subtree_control");
        let current = std::fs::read_to_string(&control).unwrap_or_default();
        if current.split_whitespace().any(|item| item == name) {
            return;
        }
        let _ = std::fs::write(&control, format!("+{name}"));
    }

    /// The cgroup v2 path of this process, from `/proc/self/cgroup`.
    pub(super) fn own_cgroup() -> Option<PathBuf> {
        let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
        text.lines()
            .find_map(|line| line.strip_prefix("0::"))
            .map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_means_no_limit() {
        let limits = Limits::from_settings(0, 0);
        assert!(limits.is_empty());
        assert!(limits.prepare().unwrap().is_none());
        assert_eq!(limits.cpu_cores, None);
        assert_eq!(limits.memory_bytes, None);
    }

    #[test]
    fn megabytes_are_stored_as_bytes() {
        let limits = Limits::from_settings(2, 512);
        assert_eq!(limits.cpu_cores, Some(2));
        assert_eq!(limits.memory_bytes, Some(512 * 1024 * 1024));
        limits.validate().unwrap();
    }

    #[test]
    fn out_of_range_values_are_refused() {
        let small = Limits {
            cpu_cores: None,
            memory_bytes: Some(MIN_MEMORY_BYTES - 1),
        };
        assert!(small.validate().is_err());
        let large = Limits {
            cpu_cores: Some(MAX_CORES + 1),
            memory_bytes: None,
        };
        assert!(large.validate().is_err());
        let zero_cores = Limits {
            cpu_cores: Some(0),
            memory_bytes: None,
        };
        assert!(zero_cores.validate().is_err());
    }

    #[test]
    fn the_core_mask_keeps_at_most_the_requested_cores() {
        let mask = affinity::for_cores(1).unwrap();
        // One core of the host is allowed, so the count is exact.
        let mut count = 0;
        for cpu in 0..libc::CPU_SETSIZE as usize {
            if unsafe { libc::CPU_ISSET(cpu, &mask.set) } {
                count += 1;
            }
        }
        assert_eq!(count, 1);
        // A request above the host count keeps every allowed core.
        let all = affinity::for_cores(u16::MAX).unwrap();
        let mut total = 0;
        for cpu in 0..libc::CPU_SETSIZE as usize {
            if unsafe { libc::CPU_ISSET(cpu, &all.set) } {
                total += 1;
            }
        }
        assert!(total >= 1);
    }

    #[test]
    fn the_own_cgroup_path_is_read_from_proc() {
        let path = cgroup::own_cgroup();
        // The path is always present on a cgroup v2 host.
        if let Some(path) = path {
            assert!(path.starts_with("/"), "{}", path.display());
        }
    }
}
