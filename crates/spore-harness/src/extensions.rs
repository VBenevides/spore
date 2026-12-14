//! Optional, explicitly requested extension installation. No remote shell installers.
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

const SAFE_PATH: &str = "/usr/local/go/bin:/usr/bin:/bin";
const OURO_COMMIT: &str = "cae490d741bfaa82863cf1ad0f94f88e15e46d61";
const MAX_DOWNLOAD: usize = 64 * 1024 * 1024;

fn error(message: &'static str) -> io::Error {
    io::Error::other(message)
}
fn known(name: &str) -> bool {
    matches!(name, "typst" | "ouro")
}

/// Accept only absolute, executable regular files outside the canonical workspace.
fn executable(path: &Path, workspace: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let (Ok(path), Ok(workspace)) = (path.canonicalize(), workspace.canonicalize()) else {
        return false;
    };
    if path.starts_with(workspace) {
        return false;
    }
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Never execute a file writable by other users.
        metadata.permissions().mode() & 0o111 != 0 && metadata.permissions().mode() & 0o022 == 0
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub fn installed(name: &str, workspace: &Path) -> bool {
    if !known(name) {
        return false;
    }
    if name == "ouro"
        && let Some(path) = env::var_os("OURO_BIN")
        && executable(Path::new(&path), workspace)
    {
        return true;
    }
    if let Ok(dir) = installation_dir()
        && executable(&dir.join(name), workspace)
    {
        return true;
    }
    env::var_os("PATH").is_some_and(|paths| {
        env::split_paths(&paths)
            .filter(|p| p.is_absolute())
            .any(|p| executable(&p.join(name), workspace))
    })
}

fn real_directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(error("extension directory must be a real directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o022 != 0 {
            return Err(error("extension directory is writable by other users"));
        }
    }
    Ok(())
}

/// Return the user installation directory without creating or following suffix symlinks.
pub fn installation_dir() -> io::Result<PathBuf> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| error("absolute HOME required"))?;
    let home = home.canonicalize()?;
    for path in [home.join(".local"), home.join(".local/bin")] {
        match fs::symlink_metadata(&path) {
            Ok(_) => real_directory(&path)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(home.join(".local/bin"))
}

fn open_directory(parent: &fs::File, name: &std::ffi::CStr) -> io::Result<fs::File> {
    // Descriptor-relative traversal prevents a replaced parent from redirecting writes.
    let created = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o755) };
    if created != 0 && io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let directory = unsafe { fs::File::from_raw_fd(fd) };
    if directory.metadata()?.permissions().mode() & 0o022 != 0 {
        return Err(error("extension directory is writable by other users"));
    }
    Ok(directory)
}

fn prepare_directory(workspace: &Path) -> io::Result<fs::File> {
    let dir = installation_dir()?;
    if dir.starts_with(workspace.canonicalize()?) {
        return Err(error("installation directory is inside workspace"));
    }
    let home = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(
            dir.parent()
                .and_then(Path::parent)
                .ok_or_else(|| error("invalid HOME"))?,
        )?;
    let local = open_directory(&home, c".local")?;
    open_directory(&local, c"bin")
}

fn command(program: &Path, cwd: &Path, home: &Path, workspace: &Path) -> io::Result<Command> {
    if !executable(program, workspace) {
        return Err(io::Error::other(format!(
            "required build tool unavailable: {}",
            program.display()
        )));
    }
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("PATH", SAFE_PATH)
        .env("HOME", home)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    Ok(command)
}

struct ProcessGroup(i32);
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        // Also stop Git helpers and Go compiler children on timeout or cancellation.
        unsafe {
            libc::kill(-self.0, libc::SIGKILL);
        }
    }
}

async fn run(command: &mut Command) -> io::Result<Vec<u8>> {
    let mut child = command.spawn()?;
    let _group = ProcessGroup(
        child
            .id()
            .ok_or_else(|| error("extension process unavailable"))? as i32,
    );
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| error("extension stdout unavailable"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| error("extension stderr unavailable"))?;
    let (status, output, diagnostic) = tokio::time::timeout(Duration::from_secs(300), async {
        tokio::join!(child.wait(), bounded_output(stdout), bounded_output(stderr))
    })
    .await
    .map_err(|_| error("extension command timed out"))?;
    let output = output?;
    let diagnostic = diagnostic?;
    if status?.success() {
        Ok(output)
    } else {
        let diagnostic: String = String::from_utf8_lossy(&diagnostic)
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .collect();
        Err(io::Error::other(format!(
            "extension command failed: {diagnostic}"
        )))
    }
}

async fn bounded_output(mut reader: impl tokio::io::AsyncRead + Unpin) -> io::Result<Vec<u8>> {
    let mut captured = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let size = reader.read(&mut buffer).await?;
        if size == 0 {
            return Ok(captured);
        }
        let retained = size.min(8192usize.saturating_sub(captured.len()));
        captured.extend_from_slice(&buffer[..retained]);
        // Drain remaining bytes so verbose build tools cannot deadlock on a full pipe.
    }
}

fn verify_checksum(hash: Sha256, expected: &str) -> io::Result<()> {
    if format!("{:x}", hash.finalize()) == expected {
        Ok(())
    } else {
        Err(error("extension checksum mismatch"))
    }
}

fn typst_release(arch: &str) -> io::Result<(&'static str, &'static str)> {
    match arch {
        "x86_64" => Ok((
            "typst-x86_64-unknown-linux-musl",
            "a6d077d0a95eed5a2eba715b2dae06be954f624ccbf85758a03f389ded33118c",
        )),
        "aarch64" => Ok((
            "typst-aarch64-unknown-linux-musl",
            "5aa8d74a3d906e60ea12a66ac2f37f8eef1b14cbad7182a745e393a10c23dcee",
        )),
        _ => Err(error("unsupported Typst architecture")),
    }
}

async fn build_typst(root: &Path, workspace: &Path) -> io::Result<PathBuf> {
    let (package, expected) = typst_release(env::consts::ARCH)?;
    let url = format!("https://github.com/typst/typst/releases/download/v0.15.1/{package}.tar.xz");
    let client = reqwest::Client::builder()
        .https_only(true)
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|_| error("download client unavailable"))?;
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|_| error("extension download failed"))?
        .error_for_status()
        .map_err(|_| error("extension download failed"))?;
    if response
        .content_length()
        .is_some_and(|n| n > MAX_DOWNLOAD as u64)
    {
        return Err(error("extension download too large"));
    }
    let archive = root.join("typst.tar.xz");
    let mut file = fs::File::create(&archive)?;
    let mut hash = Sha256::new();
    let mut size = 0usize;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| error("extension download failed"))?
    {
        size = size
            .checked_add(chunk.len())
            .ok_or_else(|| error("extension download too large"))?;
        if size > MAX_DOWNLOAD {
            return Err(error("extension download too large"));
        }
        hash.update(&chunk);
        file.write_all(&chunk)?;
    }
    drop(file);
    verify_checksum(hash, expected)?;
    let member = format!("{package}/typst");
    run(command(Path::new("/usr/bin/tar"), root, root, workspace)?
        .arg("--extract")
        .arg("--xz")
        .arg("--file")
        .arg(&archive)
        .arg("--no-same-owner")
        .arg("--no-same-permissions")
        .arg("--")
        .arg(&member))
    .await?;
    Ok(root.join(member))
}

async fn build_ouro(root: &Path, workspace: &Path) -> io::Result<PathBuf> {
    let git = Path::new("/usr/bin/git");
    // Disable system configuration as well as user configuration via the temporary HOME.
    for args in [
        vec!["init", "."],
        vec![
            "-c",
            "protocol.file.allow=never",
            "fetch",
            "--depth=1",
            "https://github.com/VBenevides/Ouro",
            OURO_COMMIT,
        ],
    ] {
        run(command(git, root, root, workspace)?
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(args))
        .await?;
    }
    let output = run(command(git, root, root, workspace)?
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["rev-parse", "FETCH_HEAD"]))
    .await?;
    if String::from_utf8_lossy(&output).trim() != OURO_COMMIT {
        return Err(error("source commit mismatch"));
    }
    run(command(git, root, root, workspace)?
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["checkout", "--detach", OURO_COMMIT]))
    .await?;
    let go = ["/usr/local/go/bin/go", "/usr/bin/go", "/bin/go"]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| executable(p, workspace))
        .ok_or_else(|| error("Go toolchain unavailable"))?;
    let output = root.join("ouro");
    run(command(&go, root, root, workspace)?
        .env("CGO_ENABLED", "0")
        .env("GOTOOLCHAIN", "local")
        .env("GOENV", "off")
        .env("GOWORK", "off")
        .env("GOFLAGS", "")
        .env("GOPROXY", "https://proxy.golang.org")
        .env("GOSUMDB", "sum.golang.org")
        .args(["build", "-o"])
        .arg(&output)
        .arg("./cmd/ouro"))
    .await?;
    Ok(output)
}

fn publish(source: &Path, directory: &fs::File, name: &str) -> io::Result<()> {
    if !known(name) {
        return Err(error("unknown extension"));
    }
    // procfs resolves this open descriptor, not a mutable HOME/.local/bin path.
    let parent = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
    let destination = parent.join(name);
    if fs::symlink_metadata(&destination).is_ok() {
        return Err(error("extension destination already exists"));
    }
    let metadata = fs::symlink_metadata(source)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(error("invalid extension executable"));
    }
    let mut temporary = tempfile::NamedTempFile::new_in(&parent)?;
    io::copy(&mut fs::File::open(source)?, &mut temporary)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(&destination)
        .map_err(|_| error("extension destination could not be installed"))?;
    Ok(())
}

pub async fn install(name: &str, workspace: &Path) -> io::Result<()> {
    if !known(name) {
        return Err(error("unknown extension"));
    }
    if env::consts::OS != "linux" {
        return Err(error("extension installation requires Linux"));
    }
    tokio::time::timeout(Duration::from_secs(600), async {
        if installed(name, workspace) {
            return Ok(());
        }
        let directory = prepare_directory(workspace)?;
        let destination = PathBuf::from(format!("/proc/self/fd/{}/{name}", directory.as_raw_fd()));
        if fs::symlink_metadata(&destination).is_ok() {
            return Err(error("extension destination already exists"));
        }
        let temporary = tempfile::tempdir()?;
        let binary = match name {
            "typst" => build_typst(temporary.path(), workspace).await?,
            "ouro" => build_ouro(temporary.path(), workspace).await?,
            _ => unreachable!(),
        };
        publish(&binary, &directory, name)
    })
    .await
    .map_err(|_| error("extension installation timed out"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_names_are_not_installed() {
        assert!(!installed("../typst", Path::new("/")));
        assert!(!known("Typst"));
    }
    #[test]
    fn release_pins_cover_supported_architectures() {
        for arch in ["x86_64", "aarch64"] {
            let (package, hash) = typst_release(arch).unwrap();
            assert!(package.contains(arch));
            assert_eq!(hash.len(), 64);
            assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        assert!(typst_release("unknown").is_err());
    }
    #[test]
    fn executable_rejects_relative_directory_and_workspace_files() {
        let root = tempfile::tempdir().unwrap();
        assert!(!executable(Path::new("typst"), root.path()));
        assert!(!executable(root.path(), root.path()));
        let file = root.path().join("typst");
        fs::write(&file, b"test").unwrap();
        assert!(!executable(&file, root.path()));
    }
    #[test]
    fn publishing_is_atomic_executable_and_anchored_to_the_open_directory() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let directory = fs::File::open(&bin).unwrap();
        let moved = root.path().join("moved");
        fs::rename(&bin, &moved).unwrap();
        std::os::unix::fs::symlink(root.path(), &bin).unwrap();
        let source = root.path().join("source");
        fs::write(&source, b"fixture, never executed").unwrap();
        publish(&source, &directory, "typst").unwrap();
        assert_eq!(
            fs::read(moved.join("typst")).unwrap(),
            b"fixture, never executed"
        );
        assert!(!root.path().join("typst").exists());
        assert_eq!(
            fs::metadata(moved.join("typst"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        let workspace = root.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        assert!(executable(&moved.join("typst"), &workspace));
        fs::set_permissions(moved.join("typst"), fs::Permissions::from_mode(0o775)).unwrap();
        assert!(!executable(&moved.join("typst"), &workspace));
        assert!(open_directory(&fs::File::open(root.path()).unwrap(), c"bin").is_err());
    }

    #[test]
    fn checksum_mismatch_rejects_tampered_downloads() {
        let mut hash = Sha256::new();
        hash.update(b"fixture");
        let expected = format!("{:x}", hash.clone().finalize());
        assert!(verify_checksum(hash.clone(), &expected).is_ok());
        hash.update(b"tampered");
        assert!(verify_checksum(hash, &expected).is_err());
    }

    #[tokio::test]
    async fn command_errors_preserve_bounded_stderr_without_network() {
        let root = tempfile::tempdir().unwrap();
        let result = run(command(
            Path::new("/usr/bin/tar"),
            root.path(),
            root.path(),
            root.path(),
        )
        .unwrap()
        .arg("--spore-invalid-option"))
        .await
        .unwrap_err();
        assert!(result.to_string().contains("--spore-invalid-option"));
        assert!(result.to_string().len() < 9000);
        let data = vec![b'x'; 65536];
        assert_eq!(bounded_output(data.as_slice()).await.unwrap().len(), 8192);
    }

    #[test]
    fn publishing_never_overwrites() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let destination = root.path().join("typst");
        fs::write(&source, b"new").unwrap();
        fs::write(&destination, b"old").unwrap();
        assert!(publish(&source, &fs::File::open(root.path()).unwrap(), "typst").is_err());
        assert_eq!(fs::read(destination).unwrap(), b"old");
    }
    #[cfg(unix)]
    #[test]
    fn symlink_directories_and_destinations_are_rejected() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let link = root.path().join("link");
        symlink(root.path(), &link).unwrap();
        assert!(real_directory(&link).is_err());
        let source = root.path().join("source");
        fs::write(&source, b"new").unwrap();
        let destination = root.path().join("typst");
        symlink(root.path().join("missing"), &destination).unwrap();
        assert!(publish(&source, &fs::File::open(root.path()).unwrap(), "typst").is_err());
    }
}
