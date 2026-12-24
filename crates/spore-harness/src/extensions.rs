//! Optional, explicitly requested extension installation. Ouro runs the
//! upstream release installer, which executes a downloaded shell script.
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
/// The Ouro release that the upstream installer fetches.
const OURO_VERSION: &str = "0.2.0";
/// The source fallback commit. Spore uses it only when the release install fails.
const OURO_COMMIT: &str = "4f5f8cb441de43df0cd11d2a38a4faaffaf95914";
/// The install command from the Ouro README, pinned to the v0.2.0 commit. The
/// script fetches the release binary and verifies its SHA-256.
const OURO_INSTALLER: &str = "https://raw.githubusercontent.com/VBenevides/Ouro/4f5f8cb441de43df0cd11d2a38a4faaffaf95914/install.sh";
/// SHA-256 of the installer at `OURO_INSTALLER`. SEC-05 checks this value at
/// release time.
const OURO_INSTALLER_SHA256: &str =
    "f8df6514e4da8070bf755a6744b9935307eb4ad620aee4a21ec185e3ca283a7c";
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
    locate(name, workspace).is_some()
}

/// Find the trusted executable of a known extension.
pub(crate) fn locate(name: &str, workspace: &Path) -> Option<PathBuf> {
    if !known(name) {
        return None;
    }
    if name == "ouro"
        && let Some(path) = env::var_os("OURO_BIN").map(PathBuf::from)
        && executable(&path, workspace)
    {
        return Some(path);
    }
    if let Ok(dir) = installation_dir()
        && executable(&dir.join(name), workspace)
    {
        return Some(dir.join(name));
    }
    env::var_os("PATH").and_then(|paths| {
        env::split_paths(&paths)
            .filter(|p| p.is_absolute())
            .map(|p| p.join(name))
            .find(|p| executable(p, workspace))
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

async fn fetch(url: &str, path: &Path, expected: Option<&str>) -> io::Result<()> {
    fetch_inner(url, path, expected, true).await
}

async fn fetch_inner(
    url: &str,
    path: &Path,
    expected: Option<&str>,
    https_only: bool,
) -> io::Result<()> {
    let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(180));
    if https_only {
        builder = builder.https_only(true);
    }
    let client = builder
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
    let mut file = fs::File::create(path)?;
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
    if let Some(expected) = expected {
        verify_checksum(hash, expected)?;
    }
    Ok(())
}

async fn build_typst(root: &Path, workspace: &Path) -> io::Result<PathBuf> {
    let (package, expected) = typst_release(env::consts::ARCH)?;
    let url = format!("https://github.com/typst/typst/releases/download/v0.15.1/{package}.tar.xz");
    let archive = root.join("typst.tar.xz");
    fetch(&url, &archive, Some(expected)).await?;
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

/// Run the upstream installer into a temporary directory. The script runs with
/// a cleared environment and the fixed safe PATH.
async fn run_ouro_installer(script: &Path, root: &Path, workspace: &Path) -> io::Result<PathBuf> {
    let destination = root.join("install");
    run(command(Path::new("/bin/sh"), root, root, workspace)?
        .arg(script)
        .env("OURO_INSTALL_DIR", &destination)
        .env("OURO_VERSION", OURO_VERSION))
    .await?;
    let binary = destination.join("ouro");
    if !executable(&binary, workspace) {
        return Err(error("Ouro installer did not produce an executable"));
    }
    Ok(binary)
}

async fn install_ouro_release(root: &Path, workspace: &Path) -> io::Result<PathBuf> {
    install_ouro_release_at(OURO_INSTALLER, OURO_INSTALLER_SHA256, root, workspace, true).await
}

async fn install_ouro_release_at(
    url: &str,
    expected: &str,
    root: &Path,
    workspace: &Path,
    https_only: bool,
) -> io::Result<PathBuf> {
    let script = root.join("install.sh");
    fetch_inner(url, &script, Some(expected), https_only).await?;
    run_ouro_installer(&script, root, workspace).await
}

/// Prefer the Ouro release installer. Fall back to the pinned source build
/// when the release binary is unavailable, for example on ARM64.
async fn install_ouro(root: &Path, workspace: &Path) -> io::Result<PathBuf> {
    install_ouro_with(
        install_ouro_release(root, workspace).await,
        build_ouro(root, workspace),
    )
    .await
}

async fn install_ouro_with(
    release: io::Result<PathBuf>,
    fallback: impl std::future::Future<Output = io::Result<PathBuf>>,
) -> io::Result<PathBuf> {
    match release {
        Ok(binary) => Ok(binary),
        Err(release) => fallback.await.map_err(|source| {
            io::Error::other(format!(
                "Ouro release install failed: {release}; source build failed: {source}"
            ))
        }),
    }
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
            "ouro" => install_ouro(temporary.path(), workspace).await?,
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

    #[tokio::test]
    async fn ouro_installer_writes_to_the_given_destination() {
        let root = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let script = root.path().join("install.sh");
        fs::write(
            &script,
            "#!/bin/sh\nset -eu\nmkdir -p \"$OURO_INSTALL_DIR\"\nprintf '#!/bin/sh\\nexit 0\\n' > \"$OURO_INSTALL_DIR/ouro\"\nchmod 0755 \"$OURO_INSTALL_DIR/ouro\"\n",
        )
        .unwrap();
        let binary = run_ouro_installer(&script, root.path(), workspace.path())
            .await
            .unwrap();
        assert_eq!(binary, root.path().join("install/ouro"));
        assert!(executable(&binary, workspace.path()));
    }

    #[tokio::test]
    async fn ouro_installer_requires_an_executable() {
        let root = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let script = root.path().join("install.sh");
        fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        assert!(
            run_ouro_installer(&script, root.path(), workspace.path())
                .await
                .is_err()
        );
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

    fn sha256(text: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(text.as_bytes());
        format!("{:x}", hash.finalize())
    }

    async fn serve_installer(body: String) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        format!("http://{address}/install.sh")
    }

    #[test]
    fn ouro_installer_pin_is_a_sha256_and_a_commit_url() {
        assert_eq!(OURO_INSTALLER_SHA256.len(), 64);
        assert!(OURO_INSTALLER_SHA256.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(OURO_INSTALLER.contains("/4f5f8cb441de43df0cd11d2a38a4faaffaf95914/install.sh"));
    }

    #[tokio::test]
    async fn ouro_installer_requires_the_checked_in_checksum() {
        let script = "#!/bin/sh\nset -eu\nmkdir -p \"$OURO_INSTALL_DIR\"\nprintf ran > \"$OURO_INSTALL_DIR/ran\"\nprintf '#!/bin/sh\\nexit 0\\n' > \"$OURO_INSTALL_DIR/ouro\"\nchmod 0755 \"$OURO_INSTALL_DIR/ouro\"\n";
        let expected = sha256(script);
        let workspace = tempfile::tempdir().unwrap();

        let root = tempfile::tempdir().unwrap();
        let url = serve_installer(script.to_owned()).await;
        let binary = install_ouro_release_at(&url, &expected, root.path(), workspace.path(), false)
            .await
            .unwrap();
        assert!(executable(&binary, workspace.path()));
        assert!(root.path().join("install/ran").exists());

        let root = tempfile::tempdir().unwrap();
        let tampered = script.replace("printf ran", "printf tampered");
        let url = serve_installer(tampered).await;
        let error = install_ouro_release_at(&url, &expected, root.path(), workspace.path(), false)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "extension checksum mismatch");
        assert!(!root.path().join("install/ran").exists());

        let root = tempfile::tempdir().unwrap();
        let url = serve_installer(script.to_owned()).await;
        let error = install_ouro_release_at(&url, "", root.path(), workspace.path(), false)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "extension checksum mismatch");
        assert!(!root.path().join("install/ran").exists());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let root = tempfile::tempdir().unwrap();
        let error = install_ouro_release_at(
            &format!("http://{address}/install.sh"),
            &expected,
            root.path(),
            workspace.path(),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "extension download failed");
    }

    #[tokio::test]
    async fn ouro_release_failure_uses_the_source_fallback() {
        for message in ["extension download failed", "extension checksum mismatch"] {
            let fallback = async { Ok(PathBuf::from("/source-build/ouro")) };
            let binary = install_ouro_with(Err(io::Error::other(message)), fallback)
                .await
                .unwrap();
            assert_eq!(binary, PathBuf::from("/source-build/ouro"));
        }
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
