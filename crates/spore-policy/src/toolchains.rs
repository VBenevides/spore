//! Narrow, read-only host toolchain exposure for Bubblewrap only.
use crate::ExecutionError;
use std::{
    collections::BTreeMap,
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

const BIN: &str = "/opt/spore-toolchains/bin";
const CACHE: &str = "/output/toolchains";
const COMMANDS: &[&str] = &[
    "python3",
    "python",
    "pip3",
    "pip",
    "uv",
    "go",
    "gofmt",
    "rustup",
    "cargo",
    "rustc",
    "rustfmt",
    "cargo-fmt",
    "cargo-clippy",
    "clippy-driver",
    "cargo-audit",
    "ouro",
    "typst",
    "node",
    "nodejs",
    "npm",
    "npx",
    "corepack",
    "pnpm",
    "yarn",
    "bun",
    "bunx",
    "deno",
    "tsc",
    "tsserver",
    "tsx",
    "ts-node",
];

#[derive(Clone, Default)]
pub(crate) struct Toolchains {
    pub mounts: Vec<(PathBuf, PathBuf)>,
    pub environment: BTreeMap<String, String>,
    aliases: BTreeMap<String, PathBuf>,
    rustup_default: Option<String>,
}

/// Paths a toolchain may never come from, bundled for `safe_path`.
struct Trust<'a> {
    home: Option<&'a Path>,
    workspace: &'a Path,
    references: &'a [PathBuf],
}

impl Trust<'_> {
    fn allows(&self, path: &Path) -> bool {
        safe_path(path, self.home, self.workspace, self.references)
    }
}

#[derive(Clone, Eq, PartialEq)]
struct ToolchainCacheKey {
    workspace: PathBuf,
    references: Vec<PathBuf>,
    environment: BTreeMap<std::ffi::OsString, std::ffi::OsString>,
}

#[derive(Clone, Eq, PartialEq)]
struct ChangeStamp {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    mtime: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    #[cfg(not(unix))]
    modified: Option<std::time::SystemTime>,
    #[cfg(not(unix))]
    len: u64,
}

fn change_stamp(path: &Path) -> Option<ChangeStamp> {
    let metadata = fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(ChangeStamp {
            dev: metadata.dev(),
            ino: metadata.ino(),
            mtime: metadata.mtime(),
            mtime_nsec: metadata.mtime_nsec(),
            ctime: metadata.ctime(),
            ctime_nsec: metadata.ctime_nsec(),
        })
    }
    #[cfg(not(unix))]
    {
        Some(ChangeStamp {
            modified: metadata.modified().ok(),
            len: metadata.len(),
        })
    }
}

struct DiscoveryWatches {
    paths: Vec<(PathBuf, Option<ChangeStamp>)>,
}

impl DiscoveryWatches {
    fn new(
        tools: &Toolchains,
        environment: &BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    ) -> Self {
        let mut paths = Vec::new();
        let mut watch = |path: PathBuf| {
            if !paths
                .iter()
                .any(|(existing, _): &(PathBuf, Option<ChangeStamp>)| existing == &path)
            {
                let stamp = change_stamp(&path);
                paths.push((path, stamp));
            }
        };
        if let Some(path) = environment.get(std::ffi::OsStr::new("PATH")) {
            for entry in std::env::split_paths(path).filter(|entry| entry.is_absolute()) {
                watch(entry);
            }
        }
        if let Some(ouro) = environment.get(std::ffi::OsStr::new("OURO_BIN")) {
            watch(PathBuf::from(ouro));
        }
        let home = environment
            .get(std::ffi::OsStr::new("HOME"))
            .map(PathBuf::from)
            .map(|path| path.canonicalize().unwrap_or(path));
        let rustup = environment
            .get(std::ffi::OsStr::new("RUSTUP_HOME"))
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".rustup")));
        if let Some(rustup) = rustup {
            watch(rustup.join("toolchains"));
            watch(rustup.join("settings.toml"));
        }
        for (source, _) in &tools.mounts {
            watch(source.clone());
        }
        for target in tools.aliases.values() {
            watch(target.clone());
        }
        Self { paths }
    }

    fn is_current(&self) -> bool {
        self.paths
            .iter()
            .all(|(path, stamp)| change_stamp(path) == *stamp)
    }
}

struct CachedToolchains {
    tools: Toolchains,
    watches: DiscoveryWatches,
}

const TOOLCHAIN_CACHE_LIMIT: usize = 8;
static TOOLCHAIN_CACHE: std::sync::Mutex<Vec<(ToolchainCacheKey, CachedToolchains)>> =
    std::sync::Mutex::new(Vec::new());

impl Toolchains {
    pub fn discover(workspace: &Path, references: &[PathBuf]) -> Result<Self, ExecutionError> {
        let environment = [
            "PATH",
            "HOME",
            "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN",
            "OURO_BIN",
        ]
        .into_iter()
        .filter_map(|key| std::env::var_os(key).map(|value| (key.into(), value)))
        .collect();
        let workspace = workspace.canonicalize()?;
        let references = references
            .iter()
            .map(|path| path.canonicalize())
            .collect::<Result<Vec<_>, _>>()?;
        Self::from_environment(&workspace, &references, &environment)
    }

    fn from_environment(
        workspace: &Path,
        references: &[PathBuf],
        environment: &BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    ) -> Result<Self, ExecutionError> {
        let key = ToolchainCacheKey {
            workspace: workspace.to_path_buf(),
            references: references.to_vec(),
            environment: environment.clone(),
        };
        if let Ok(cache) = TOOLCHAIN_CACHE.lock()
            && let Some(cached) = cache.iter().find(|(cached_key, _)| *cached_key == key)
            && cached.1.watches.is_current()
        {
            return Ok(cached.1.tools.clone());
        }
        let tools = Self::discover_uncached(workspace, references, environment)?;
        let watches = DiscoveryWatches::new(&tools, environment);
        if let Ok(mut cache) = TOOLCHAIN_CACHE.lock() {
            if cache.len() >= TOOLCHAIN_CACHE_LIMIT {
                cache.remove(0);
            }
            cache.push((
                key,
                CachedToolchains {
                    tools: tools.clone(),
                    watches,
                },
            ));
        }
        Ok(tools)
    }

    fn discover_uncached(
        workspace: &Path,
        references: &[PathBuf],
        environment: &BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    ) -> Result<Self, ExecutionError> {
        let get = |name: &str| {
            environment
                .get(std::ffi::OsStr::new(name))
                .map(PathBuf::from)
        };
        let home = get("HOME").map(|path| path.canonicalize().unwrap_or(path));
        let trust = Trust {
            home: home.as_deref(),
            workspace,
            references,
        };
        let mut result = Self::default();
        let mut bins = BTreeSet::new();
        let path = environment.get(std::ffi::OsStr::new("PATH"));
        let search = path
            .map(std::env::split_paths)
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        for name in COMMANDS {
            let explicit = (*name == "ouro").then(|| get("OURO_BIN")).flatten();
            let candidates = explicit.into_iter().chain(
                search
                    .iter()
                    .filter(|p| p.is_absolute())
                    .map(|p| p.join(name)),
            );
            for candidate in candidates {
                if result.add_command(name, &candidate, &trust, &mut bins)? {
                    break;
                }
            }
        }
        result.add_rustup(
            get("RUSTUP_HOME").or_else(|| home.as_ref().map(|p| p.join(".rustup"))),
            environment,
            &trust,
        );
        let path = std::iter::once(PathBuf::from(BIN))
            .chain([
                PathBuf::from(format!("{CACHE}/cargo/bin")),
                PathBuf::from(format!("{CACHE}/go/bin")),
                PathBuf::from("/output/home/.local/bin"),
            ])
            .chain(bins)
            .chain(["/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from))
            .collect::<Vec<_>>();
        let path = std::env::join_paths(path)
            .map_err(|_| ExecutionError::Denied("toolchain PATH is not representable".into()))?;
        result
            .environment
            .insert("PATH".into(), path.to_string_lossy().into_owned());
        for (key, directory) in [
            ("CARGO_HOME", "cargo"),
            ("GOPATH", "go"),
            ("GOCACHE", "go-build"),
            ("GOMODCACHE", "go/pkg/mod"),
            ("PIP_CACHE_DIR", "pip"),
            ("PYTHONPYCACHEPREFIX", "pycache"),
            ("npm_config_cache", "npm"),
        ] {
            result
                .environment
                .insert(key.into(), format!("{CACHE}/{directory}"));
        }
        Ok(result)
    }

    /// Try one candidate path for a command. `true` means it was accepted and
    /// the search for this command ends.
    fn add_command(
        &mut self,
        name: &str,
        candidate: &Path,
        trust: &Trust<'_>,
        bins: &mut BTreeSet<PathBuf>,
    ) -> Result<bool, ExecutionError> {
        if !candidate.is_absolute() {
            return Ok(false);
        }
        let Some(parent) = candidate.parent().and_then(|path| path.canonicalize().ok()) else {
            return Ok(false);
        };
        let Some(file_name) = candidate.file_name() else {
            return Ok(false);
        };
        let candidate = parent.join(file_name);
        let Ok(executable) = candidate.canonicalize() else {
            return Ok(false);
        };
        if !is_executable(&executable) || !trust.allows(&candidate) || !trust.allows(&executable) {
            return Ok(false);
        }
        // Keep recognized runtime layouts intact: Python needs its stdlib,
        // Go its source/tool tree, and npm/TypeScript their JS packages.
        let root =
            installation_root(&candidate, name).or_else(|| installation_root(&executable, name));
        let Some(root) = root else {
            self.add_mount(executable.clone(), executable.clone());
            self.aliases.insert(name.into(), executable);
            return Ok(true);
        };
        let source = root.canonicalize()?;
        if !trust.allows(&source) || !trust.allows(&root) {
            return Ok(false);
        }
        self.add_mount(source.clone(), root.clone());
        self.add_mount(source.clone(), source);
        if let Some(base) = installation_root(&executable, name) {
            let base_source = base.canonicalize()?;
            if !trust.allows(&base_source) {
                return Ok(false);
            }
            self.add_mount(base_source.clone(), base);
            self.add_mount(base_source.clone(), base_source);
        }
        self.add_mount(executable.clone(), executable.clone());
        let bin = root.join("bin");
        if bin.is_dir() {
            bins.insert(bin);
        }
        // Symlinks, rather than relocated copies, preserve Python venv
        // identity and Node's package-relative imports.
        let entry = if root.join("pyvenv.cfg").is_file() {
            candidate
        } else {
            executable
        };
        self.aliases.insert(name.into(), entry);
        if name == "go" {
            self.environment
                .insert("GOROOT".into(), root.display().to_string());
        }
        Ok(true)
    }

    /// Rustup shims alone are not a Rust installation. Expose installed
    /// toolchains, never the host Cargo home (which can contain credentials).
    fn add_rustup(
        &mut self,
        rustup: Option<PathBuf>,
        environment: &BTreeMap<std::ffi::OsString, std::ffi::OsString>,
        trust: &Trust<'_>,
    ) {
        let Some(rustup) = rustup else {
            return;
        };
        let Ok(source) = rustup.join("toolchains").canonicalize() else {
            return;
        };
        if !trust.allows(&source) || !source.is_dir() {
            return;
        }
        self.add_mount(source, Path::new(CACHE).join("rustup/toolchains"));
        self.environment
            .insert("RUSTUP_HOME".into(), format!("{CACHE}/rustup"));
        // Copy only the selected channel, not host directory overrides.
        let selected = environment
            .get(std::ffi::OsStr::new("RUSTUP_TOOLCHAIN"))
            .and_then(|v| v.to_str())
            .map(str::to_owned)
            .or_else(|| default_toolchain(&rustup.join("settings.toml")));
        if let Some(selected) = selected.filter(|s| channel_name(s)) {
            self.rustup_default = Some(selected);
        }
    }

    fn add_mount(&mut self, source: PathBuf, target: PathBuf) {
        // /usr is already exposed read-only by the base sandbox.
        if source == target && source.starts_with("/usr") {
            return;
        }
        if self
            .mounts
            .iter()
            .any(|(existing_source, existing_target)| {
                target
                    .strip_prefix(existing_target)
                    .is_ok_and(|relative| source == existing_source.join(relative))
            })
        {
            return;
        }
        self.mounts.retain(|(existing_source, existing_target)| {
            !existing_target
                .strip_prefix(&target)
                .is_ok_and(|relative| *existing_source == source.join(relative))
        });
        self.mounts.push((source, target));
    }

    pub fn prepare(&self, output: &Path) -> Result<(), ExecutionError> {
        let root = output.join("toolchains");
        for name in [
            "cargo",
            "go/pkg/mod",
            "go-build",
            "pip",
            "pycache",
            "npm",
            "rustup",
        ] {
            fs::create_dir_all(root.join(name))?;
        }
        fs::create_dir_all(output.join("home"))?;
        if let Some(channel) = &self.rustup_default {
            fs::write(
                root.join("rustup/settings.toml"),
                format!("version = \"12\"\ndefault_toolchain = \"{channel}\"\n"),
            )?;
        }
        crate::validate_shell_environment(&self.environment)
    }

    pub fn apply(&self, command: &mut tokio::process::Command) {
        for (source, target) in &self.mounts {
            command.arg("--ro-bind").arg(source).arg(target);
        }
        command.args(["--dir", BIN]);
        for (name, target) in &self.aliases {
            command
                .arg("--symlink")
                .arg(target)
                .arg(Path::new(BIN).join(name));
        }
        for (key, value) in &self.environment {
            command.args(["--setenv", key, value]);
        }
    }
}

fn channel_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn default_toolchain(settings: &Path) -> Option<String> {
    if fs::metadata(settings).ok()?.len() > 65536 {
        return None;
    }
    fs::read_to_string(settings).ok()?.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "default_toolchain").then(|| value.trim().trim_matches('"').to_owned())
    })
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    metadata.is_file()
}

fn safe_path(path: &Path, home: Option<&Path>, workspace: &Path, references: &[PathBuf]) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        && ![
            "/", "/opt", "/srv", "/var", "/tmp", "/home", "/root", "/mnt", "/media", "/run",
        ]
        .iter()
        .any(|root| path == Path::new(root))
        && !home.is_some_and(|home| {
            home.starts_with(path)
                || [".local", ".config", ".cache", ".cargo", ".rustup"]
                    .iter()
                    .any(|directory| path == home.join(directory))
        })
        && ![workspace]
            .into_iter()
            .chain(references.iter().map(PathBuf::as_path))
            .any(|root| root.starts_with(path) || path.starts_with(root))
        && ![
            "/workspace",
            "/references",
            "/output",
            "/proc",
            "/dev",
            "/etc",
            "/opt/spore-toolchains",
        ]
        .iter()
        .any(|root| path.starts_with(root))
        && !home
            .and_then(|home| path.strip_prefix(home).ok())
            .unwrap_or(path)
            .components()
            .any(|c| {
                c.as_os_str()
                    .to_str()
                    .is_some_and(|name| name == ".spore" || crate::bubblewrap::protected(name))
            })
}

fn installation_root(executable: &Path, name: &str) -> Option<PathBuf> {
    // Node package entry points often resolve out of bin into node_modules.
    let javascript = [
        "node", "nodejs", "npm", "npx", "corepack", "pnpm", "yarn", "tsc", "tsserver", "tsx",
        "ts-node",
    ]
    .contains(&name);
    if javascript
        && let Some(modules) = executable
            .ancestors()
            .find(|p| p.file_name().is_some_and(|n| n == "node_modules"))
    {
        return Some(modules.to_path_buf());
    }
    let bin = executable.parent()?;
    if bin.file_name()? != "bin" {
        return None;
    }
    let prefix = bin.parent()?;
    if prefix == Path::new("/") {
        return None;
    }
    let python = ["python", "python3", "pip", "pip3"].contains(&name)
        && (prefix.join("pyvenv.cfg").is_file()
            || fs::read_dir(prefix.join("lib"))
                .ok()
                .is_some_and(|entries| {
                    entries.flatten().any(|entry| {
                        entry
                            .file_name()
                            .to_str()
                            .is_some_and(|n| n.starts_with("python"))
                            && entry.path().join("os.py").is_file()
                    })
                }));
    let go = ["go", "gofmt"].contains(&name)
        && prefix.join("src/runtime").is_dir()
        && prefix.join("pkg/tool").is_dir();
    let node =
        javascript && prefix.join("bin/node").is_file() && prefix.join("lib/node_modules").is_dir();
    let rust = [
        "rustc",
        "cargo",
        "rustfmt",
        "cargo-fmt",
        "cargo-clippy",
        "clippy-driver",
    ]
    .contains(&name)
        && prefix.join("lib/rustlib").is_dir();
    (python || go || node || rust).then(|| prefix.to_path_buf())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        ffi::OsString,
        os::unix::fs::{PermissionsExt, symlink},
    };

    fn executable(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn environment(home: &Path, bin: &Path) -> BTreeMap<OsString, OsString> {
        BTreeMap::from([
            ("HOME".into(), home.into()),
            ("PATH".into(), bin.into()),
            ("OPENAI_API_KEY".into(), "must-not-leak".into()),
        ])
    }

    #[test]
    fn discovery_cache_rediscovers_after_a_toolchain_disappears() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("home");
        let bin = home.join(".local/bin");
        let typst = bin.join("typst");
        executable(&typst);
        let workspace = fixture.path().join("workspace");
        let env = environment(&home, &bin);
        let first = Toolchains::from_environment(&workspace, &[], &env).unwrap();
        assert_eq!(first.aliases.get("typst"), Some(&typst));
        fs::remove_file(&typst).unwrap();
        let second = Toolchains::from_environment(&workspace, &[], &env).unwrap();
        assert!(!second.aliases.contains_key("typst"));
        assert!(!second.mounts.iter().any(|(source, _)| source == &typst));
    }

    #[test]
    fn path_boundaries_reject_sources_workspaces_and_credentials() {
        let home = Path::new("/home/developer");
        let workspace = home.join("project");
        for path in [
            "/",
            "/home",
            "/home/developer",
            "/home/developer/.local",
            "/home/developer/.config",
            "/home/developer/.cargo",
            "/opt",
            "/tmp",
            "/etc/go",
            "/output/go",
            "/opt/spore-toolchains/go",
            "/home/developer/project/.venv",
            "/home/developer/.ssh/ouro",
            "/home/developer/.spore/ouro",
            "/home/developer/bin/../ouro",
        ] {
            assert!(
                !safe_path(Path::new(path), Some(home), &workspace, &[]),
                "{path}"
            );
        }
        assert!(safe_path(
            &home.join(".cargo/bin/rustup"),
            Some(home),
            &workspace,
            &[]
        ));
        assert!(!safe_path(
            Path::new("/opt/ref/bin/node"),
            Some(home),
            &workspace,
            &["/opt/ref".into()]
        ));
    }

    #[test]
    fn discovers_runtime_trees_and_symlinked_javascript_packages() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("home");
        let prefix = home.join("node");
        let bin = prefix.join("bin");
        executable(&bin.join("node"));
        let npm = prefix.join("lib/node_modules/npm/bin/npm-cli.js");
        let tsc = prefix.join("lib/node_modules/typescript/bin/tsc");
        executable(&npm);
        executable(&tsc);
        symlink(&npm, bin.join("npm")).unwrap();
        symlink(&tsc, bin.join("tsc")).unwrap();
        let env = environment(&home, &bin);
        let tools =
            Toolchains::from_environment(&fixture.path().join("workspace"), &[], &env).unwrap();
        assert_eq!(tools.aliases.get("node"), Some(&bin.join("node")));
        assert_eq!(tools.aliases.get("npm"), Some(&npm));
        assert_eq!(tools.aliases.get("tsc"), Some(&tsc));
        assert_eq!(tools.mounts, vec![(prefix.clone(), prefix)]);
        assert!(!tools.environment.contains_key("OPENAI_API_KEY"));
        assert_eq!(
            tools.environment["npm_config_cache"],
            "/output/toolchains/npm"
        );
        let mut command = tokio::process::Command::new("bwrap");
        tools.apply(&mut command);
        let arguments = command
            .as_std()
            .get_args()
            .map(|s| s.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(arguments.iter().any(|s| s == "--ro-bind"));
        assert!(
            !arguments
                .iter()
                .any(|s| s == "--bind" || s == "must-not-leak")
        );
        assert!(arguments.windows(3).any(|a| a
            == [
                "--symlink",
                npm.to_str().unwrap(),
                "/opt/spore-toolchains/bin/npm"
            ]));
    }

    #[test]
    fn python_venv_keeps_its_identity_and_base_installation() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("home");
        let base = home.join("python");
        executable(&base.join("bin/python3"));
        fs::create_dir_all(base.join("lib/python3.14")).unwrap();
        fs::write(base.join("lib/python3.14/os.py"), "").unwrap();
        let venv = home.join("venv");
        fs::create_dir_all(venv.join("bin")).unwrap();
        fs::write(venv.join("pyvenv.cfg"), "home = base\n").unwrap();
        symlink(base.join("bin/python3"), venv.join("bin/python3")).unwrap();
        let tools = Toolchains::from_environment(
            &fixture.path().join("workspace"),
            &[],
            &environment(&home, &venv.join("bin")),
        )
        .unwrap();
        assert_eq!(
            tools.aliases.get("python3"),
            Some(&venv.join("bin/python3"))
        );
        assert!(tools.mounts.contains(&(venv.clone(), venv)));
        assert!(tools.mounts.contains(&(base.clone(), base)));
    }

    #[test]
    fn rustup_uses_private_settings_and_never_mounts_host_cargo_home() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("home");
        let cargo = home.join(".cargo");
        let rustup = home.join(".rustup");
        executable(&cargo.join("bin/rustup"));
        symlink(cargo.join("bin/rustup"), cargo.join("bin/cargo")).unwrap();
        fs::create_dir_all(rustup.join("toolchains/stable-test/lib/rustlib")).unwrap();
        fs::write(rustup.join("settings.toml"), "version = \"12\"\ndefault_toolchain = \"stable-test\"\n[overrides]\nsecret = \"private\"\n").unwrap();
        let tools = Toolchains::from_environment(
            &fixture.path().join("workspace"),
            &[],
            &environment(&home, &cargo.join("bin")),
        )
        .unwrap();
        assert_eq!(tools.rustup_default.as_deref(), Some("stable-test"));
        assert!(
            !tools
                .mounts
                .iter()
                .any(|(source, _)| source == &cargo || source == &rustup)
        );
        assert!(tools.mounts.contains(&(
            rustup.join("toolchains"),
            PathBuf::from("/output/toolchains/rustup/toolchains")
        )));
        let output = fixture.path().join("output");
        tools.prepare(&output).unwrap();
        let settings = fs::read_to_string(output.join("toolchains/rustup/settings.toml")).unwrap();
        assert!(settings.contains("stable-test"));
        assert!(!settings.contains("secret"));
        assert_eq!(tools.environment["CARGO_HOME"], "/output/toolchains/cargo");
    }

    #[test]
    fn go_and_explicit_ouro_are_discovered_without_mounting_bin_siblings() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("home");
        let go = home.join("sdk/go");
        executable(&go.join("bin/go"));
        fs::create_dir_all(go.join("src/runtime")).unwrap();
        fs::create_dir_all(go.join("pkg/tool")).unwrap();
        let ouro = home.join("local/bin/ouro-custom");
        let real_ouro = home.join("tools/ouro");
        executable(&real_ouro);
        fs::create_dir_all(ouro.parent().unwrap()).unwrap();
        symlink(&real_ouro, &ouro).unwrap();
        let mut env = environment(&home, &go.join("bin"));
        env.insert("OURO_BIN".into(), ouro.clone().into());
        let tools =
            Toolchains::from_environment(&fixture.path().join("workspace"), &[], &env).unwrap();
        assert_eq!(tools.environment["GOROOT"], go.to_str().unwrap());
        assert_eq!(tools.aliases.get("ouro"), Some(&real_ouro));
        assert!(!tools.mounts.iter().any(|(_, target)| target == &ouro));
        assert!(
            !tools
                .mounts
                .iter()
                .any(|(source, _)| Some(source.as_path()) == ouro.parent())
        );
    }

    #[test]
    fn typst_is_exposed_as_a_single_read_only_executable() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("home");
        let bin = home.join(".local/bin");
        let typst = bin.join("typst");
        executable(&typst);
        executable(&bin.join("unrelated"));
        let tools = Toolchains::from_environment(
            &fixture.path().join("workspace"),
            &[],
            &environment(&home, &bin),
        )
        .unwrap();
        assert_eq!(tools.aliases.get("typst"), Some(&typst));
        assert!(tools.mounts.iter().any(|(source, _)| source == &typst));
        assert!(!tools.mounts.iter().any(|(source, _)| source == &bin));
        assert!(!tools.aliases.contains_key("unrelated"));
    }

    #[test]
    fn symlinked_path_entries_cannot_promote_workspace_tools() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("home");
        let workspace = home.join("project");
        executable(&workspace.join("bin/ouro"));
        let alias = home.join("host-bin");
        symlink(workspace.join("bin"), &alias).unwrap();
        let tools = Toolchains::from_environment(
            &workspace.canonicalize().unwrap(),
            &[],
            &environment(&home, &alias),
        )
        .unwrap();
        assert!(tools.mounts.is_empty());
        assert!(tools.aliases.is_empty());
    }

    #[test]
    fn absent_tools_and_unsafe_channel_names_do_not_trigger_installation() {
        let tools =
            Toolchains::from_environment(Path::new("/workspace"), &[], &BTreeMap::new()).unwrap();
        assert!(tools.mounts.is_empty());
        assert!(tools.aliases.is_empty());
        for name in ["", ".", "..", "../stable", "stable\"\nsecret=1"] {
            assert!(!channel_name(name));
        }
    }
}
