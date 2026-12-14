//! Private `/tmp` of a sandbox session.
//!
//! The sandbox used to mount `--tmpfs /tmp`, which lives in RAM. A large build
//! filled it and failed with `No space left on device`. Each session now gets
//! one host directory that the sandbox sees as `/tmp`. The directory lives on
//! disk. When the host `/tmp` is a RAM filesystem, or when its type cannot be
//! read, the directory lives below the Spore state directory instead.
use crate::ExecutionError;
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// Directory below the host `/tmp` that holds the session directories.
pub const BASE_NAME: &str = "spore";
/// Prefix of a session directory name. The session id follows it.
pub const PREFIX: &str = "sandbox_";
/// Longest session id that the directory name accepts.
const MAX_ID: usize = 64;

/// Environment variable that moves the host base away from `/tmp`. Only the
/// tests set it, so a test never writes below the real `/tmp`. It names a
/// directory on the host and carries no secret.
pub const HOST_TMP_VARIABLE: &str = "SPORE_SANDBOX_HOST_TMP";

/// The host directory that holds `spore/sandbox_<id>`. It is `/tmp` unless the
/// test variable names an absolute directory.
pub fn host_tmp() -> PathBuf {
    match std::env::var_os(HOST_TMP_VARIABLE).map(PathBuf::from) {
        Some(path) if path.is_absolute() => path,
        _ => PathBuf::from("/tmp"),
    }
}

/// What the host `/tmp` is made of, as far as this code can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A filesystem on a disk.
    Disk,
    /// `tmpfs` or `ramfs`, which count against memory.
    Ram,
    /// The probe failed, so nothing is known.
    Unknown,
}

/// Read the filesystem type of `path` with `statfs`.
pub fn filesystem_kind(path: &Path) -> Kind {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return Kind::Unknown;
    };
    let mut buffer = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `c_path` is a valid NUL-terminated string and `buffer` is a valid
    // out pointer. The value is read only when the call reports success.
    let status = unsafe { libc::statfs(c_path.as_ptr(), buffer.as_mut_ptr()) };
    if status != 0 {
        return Kind::Unknown;
    }
    // SAFETY: `statfs` returned 0, so it filled the buffer.
    let found = unsafe { buffer.assume_init() };
    // libc varies the width and signedness of `f_type` across targets.
    // Linux filesystem magic numbers use 32 bits. Preserve those bits even
    // when a signed field sign-extends RAMFS_MAGIC.
    kind_from_magic(found.f_type as u32)
}

fn kind_from_magic(magic: u32) -> Kind {
    const TMPFS_MAGIC: u32 = 0x0102_1994;
    const RAMFS_MAGIC: u32 = 0x8584_58f6;
    match magic {
        TMPFS_MAGIC | RAMFS_MAGIC => Kind::Ram,
        _ => Kind::Disk,
    }
}

/// A chosen directory and the reason when it is not the plain `/tmp/spore`.
#[derive(Debug, PartialEq, Eq)]
pub struct Placement {
    /// The session directory on the host.
    pub path: PathBuf,
    /// A line for the user when the placement is a fallback.
    pub notice: Option<String>,
}

/// A session id is part of a path, so only a plain name is accepted.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Choose the directory for one session. No directory is created here.
///
/// - Host `/tmp` on a disk gives `<host_tmp>/spore/sandbox_<id>`.
/// - A RAM type, or an unknown type, gives `<state_tmp>/sandbox_<id>` and a
///   notice. An unknown type never falls back to `/tmp` on a guess.
pub fn place(
    host_tmp: &Path,
    state_tmp: &Path,
    id: &str,
    probe: &dyn Fn(&Path) -> Kind,
) -> Result<Placement, ExecutionError> {
    if !valid_id(id) {
        return Err(ExecutionError::Denied(
            "session id is not valid for a private /tmp directory".into(),
        ));
    }
    let name = format!("{PREFIX}{id}");
    Ok(match probe(host_tmp) {
        Kind::Disk => Placement {
            path: host_tmp.join(BASE_NAME).join(name),
            notice: None,
        },
        Kind::Ram => Placement {
            path: state_tmp.join(name),
            notice: Some(format!(
                "The host {} is in memory, so the sandbox /tmp lives in {}.",
                host_tmp.display(),
                state_tmp.display()
            )),
        },
        Kind::Unknown => Placement {
            path: state_tmp.join(name),
            notice: Some(format!(
                "The type of {} could not be read, so the sandbox /tmp lives in {}.",
                host_tmp.display(),
                state_tmp.display()
            )),
        },
    })
}

fn denied(text: String) -> ExecutionError {
    ExecutionError::Denied(text)
}

/// Create one directory with mode `0700`, or accept an existing one that is
/// private and owned by this user. Two sessions can start at once, so an
/// `AlreadyExists` error is not a failure.
fn private_directory(path: &Path) -> Result<(), ExecutionError> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(denied(format!(
                "private /tmp directory {} cannot be created: {error}",
                path.display()
            )));
        }
    }
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(denied(format!(
            "private /tmp directory {} is a symbolic link",
            path.display()
        )));
    }
    if !metadata.is_dir() {
        return Err(denied(format!(
            "private /tmp path {} is not a directory",
            path.display()
        )));
    }
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Err(denied(format!(
            "private /tmp directory {} belongs to another user",
            path.display()
        )));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(denied(format!(
            "private /tmp directory {} is open to other users",
            path.display()
        )));
    }
    Ok(())
}

/// Make the session directory ready. Each missing level is created private and
/// each existing level must be private, so no other user can place a link or a
/// file there. The marker tells the cleanup that this process owns the data.
pub fn ensure(path: &Path) -> Result<(), ExecutionError> {
    let parent = path
        .parent()
        .ok_or_else(|| denied("private /tmp directory has no parent".into()))?;
    let grand = parent
        .parent()
        .ok_or_else(|| denied("private /tmp directory has no base".into()))?;
    // The grandparent is `/tmp` itself or the state directory. It must exist and
    // accept a write. Its own mode is the host's choice (`/tmp` is mode 1777).
    let base = fs::metadata(grand).map_err(|error| {
        denied(format!(
            "private /tmp base {} is not usable: {error}",
            grand.display()
        ))
    })?;
    if !base.is_dir() {
        return Err(denied(format!(
            "private /tmp base {} is not a directory",
            grand.display()
        )));
    }
    private_directory(parent)?;
    private_directory(path)?;
    crate::scratch_owner::claim(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(_: &Path) -> Kind {
        Kind::Disk
    }
    fn ram(_: &Path) -> Kind {
        Kind::Ram
    }
    fn unknown(_: &Path) -> Kind {
        Kind::Unknown
    }

    #[test]
    fn a_disk_tmp_gives_the_spore_directory_with_no_notice() {
        let placed = place(
            Path::new("/tmp"),
            Path::new("/state/shell/tmp"),
            "Abc12345",
            &disk,
        )
        .unwrap();
        assert_eq!(placed.path, Path::new("/tmp/spore/sandbox_Abc12345"));
        assert_eq!(placed.notice, None);
    }

    #[test]
    fn a_ram_tmp_moves_the_directory_below_the_state_directory() {
        let placed = place(
            Path::new("/tmp"),
            Path::new("/state/shell/tmp"),
            "Abc12345",
            &ram,
        )
        .unwrap();
        assert_eq!(placed.path, Path::new("/state/shell/tmp/sandbox_Abc12345"));
        assert!(placed.notice.unwrap().contains("in memory"));
    }

    #[test]
    fn an_unknown_type_uses_the_state_directory_and_never_guesses_tmp() {
        let placed = place(
            Path::new("/tmp"),
            Path::new("/state/shell/tmp"),
            "Abc12345",
            &unknown,
        )
        .unwrap();
        assert!(placed.path.starts_with("/state/shell/tmp"));
        assert!(placed.notice.unwrap().contains("could not be read"));
    }

    #[test]
    fn an_id_that_could_climb_out_of_the_directory_is_refused() {
        for id in [
            "",
            "..",
            "a/b",
            "a\\b",
            "x\0y",
            "id with space",
            &"a".repeat(65),
        ] {
            assert!(
                place(Path::new("/tmp"), Path::new("/s"), id, &disk).is_err(),
                "{id:?}"
            );
        }
        assert!(valid_id("Abc12345") && valid_id("a-b_c"));
    }

    #[test]
    fn a_real_directory_is_created_private_and_claimed() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(BASE_NAME).join("sandbox_Abc12345");
        ensure(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let base_mode = fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(base_mode, 0o700);
        assert_eq!(
            crate::scratch_owner::state(&path),
            crate::scratch_owner::State::Live
        );
        // A second start finds the directory and keeps it.
        fs::write(path.join("file"), "x").unwrap();
        ensure(&path).unwrap();
        assert!(path.join("file").is_file());
    }

    #[test]
    fn a_base_that_is_open_to_other_users_fails_with_a_named_error() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join(BASE_NAME);
        fs::create_dir(&base).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
        let error = ensure(&base.join("sandbox_Abc12345")).unwrap_err();
        assert!(error.to_string().contains("open to other users"), "{error}");
    }

    #[test]
    fn a_link_in_place_of_the_base_or_the_session_directory_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let base = root.path().join(BASE_NAME);
        std::os::unix::fs::symlink(elsewhere.path(), &base).unwrap();
        let error = ensure(&base.join("sandbox_Abc12345")).unwrap_err();
        assert!(error.to_string().contains("symbolic link"), "{error}");
        fs::remove_file(&base).unwrap();
        // A link at the session level.
        fs::create_dir(&base).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        let session = base.join("sandbox_Abc12345");
        std::os::unix::fs::symlink(elsewhere.path(), &session).unwrap();
        let error = ensure(&session).unwrap_err();
        assert!(error.to_string().contains("symbolic link"), "{error}");
        assert!(fs::read_dir(elsewhere.path()).unwrap().next().is_none());
    }

    #[test]
    fn a_missing_or_unusable_host_tmp_fails_with_a_named_error() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("absent").join(BASE_NAME).join("sandbox_A");
        let error = ensure(&path).unwrap_err();
        assert!(error.to_string().contains("not usable"), "{error}");
        let file = root.path().join("file");
        fs::write(&file, "x").unwrap();
        let error = ensure(&file.join(BASE_NAME).join("sandbox_A")).unwrap_err();
        assert!(
            error.to_string().contains("not usable")
                || error.to_string().contains("not a directory"),
            "{error}"
        );
    }

    #[test]
    fn two_sessions_that_start_together_both_succeed() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_path_buf();
        let handles: Vec<_> = (0..8)
            .map(|index| {
                let path = base.join(BASE_NAME).join(format!("sandbox_S{index}"));
                std::thread::spawn(move || ensure(&path))
            })
            .collect();
        for handle in handles {
            handle.join().unwrap().unwrap();
        }
        let names = fs::read_dir(base.join(BASE_NAME)).unwrap().count();
        assert_eq!(names, 8);
    }

    #[test]
    fn filesystem_magic_preserves_signed_and_unsigned_values() {
        for (magic, expected) in [
            (0x0102_1994_u32, Kind::Ram),
            (0x8584_58f6_u32, Kind::Ram),
            (0xef53_u32, Kind::Disk),
            (0_u32, Kind::Disk),
        ] {
            assert_eq!(kind_from_magic(magic), expected);
            assert_eq!(kind_from_magic(u64::from(magic) as u32), expected);
            assert_eq!(kind_from_magic(i64::from(magic as i32) as u32), expected);
        }
    }

    #[test]
    fn the_real_probe_reads_this_host() {
        let kind = filesystem_kind(Path::new("/"));
        assert_ne!(kind, Kind::Unknown, "statfs works on the root");
        assert_eq!(
            filesystem_kind(Path::new("/definitely/not/here")),
            Kind::Unknown
        );
        // `/dev/shm` is a RAM filesystem on Linux hosts that have it.
        if Path::new("/dev/shm").is_dir() {
            assert_eq!(filesystem_kind(Path::new("/dev/shm")), Kind::Ram);
        }
    }
}
