//! Host-selected approvals for project command configuration, not instruction text.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

const CONFIG_LIMIT: u64 = 65_536;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub project_root: PathBuf,
    pub configuration: PathBuf,
    pub sha256: String,
}

impl Approval {
    pub fn validate(&self) -> Result<(), String> {
        if !self.project_root.is_absolute()
            || self
                .project_root
                .components()
                .any(|part| matches!(part, Component::ParentDir))
            || !relative_path(&self.configuration)
            || self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err("project trust requires an absolute root, relative config path, and lowercase SHA-256".into());
        }
        Ok(())
    }
}

fn relative_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn denied(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

/// Immutable command arguments from an approved configuration snapshot.
/// Only the trust gate can construct this value. It is not an execution grant.
#[derive(Clone, Debug)]
pub struct ApprovedCommand {
    project_root: PathBuf,
    program: PathBuf,
    arguments: Vec<String>,
    configuration_sha256: String,
}

impl ApprovedCommand {
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }
    pub fn program(&self) -> &Path {
        &self.program
    }
    pub fn arguments(&self) -> &[String] {
        &self.arguments
    }
    pub fn configuration_sha256(&self) -> &str {
        &self.configuration_sha256
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    program: PathBuf,
    #[serde(default)]
    arguments: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProjectCommands {
    #[serde(default)]
    lsp: BTreeMap<String, Command>,
    #[serde(default)]
    mcp: BTreeMap<String, Command>,
    #[serde(default)]
    checks: BTreeMap<String, Command>,
    #[serde(default)]
    extensions: BTreeMap<String, Command>,
    #[serde(default)]
    debug: BTreeMap<String, Command>,
    #[serde(default)]
    browser: BTreeMap<String, Command>,
}

/// Read and verify the current file for every command lookup. No process starts here.
/// Callers must still enforce execution, network, and sandbox policy.
pub fn command(
    project: &Path,
    configuration: &Path,
    approvals: &[Approval],
    family: &str,
    name: &str,
) -> io::Result<ApprovedCommand> {
    if name.is_empty() || name.len() > 128 {
        return Err(denied("invalid project command identity"));
    }
    let (root, bytes, digest) = approved_bytes(project, configuration, approvals)?;
    let config: ProjectCommands = serde_json::from_slice(&bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid approved project command configuration",
        )
    })?;
    resolve_command(root, config, digest, family, name)
}

/// A reviewed hash grants permission to read this exact bounded file, not execute it.
pub(crate) fn approved_bytes(
    project: &Path,
    configuration: &Path,
    approvals: &[Approval],
) -> io::Result<(PathBuf, Vec<u8>, String)> {
    if !relative_path(configuration) || approvals.len() > 64 {
        return Err(denied("invalid trusted project file identity"));
    }
    let root = project.canonicalize()?;
    let mut matching = approvals.iter().filter(|approval| {
        approval.project_root == root && approval.configuration == configuration
    });
    let approval = matching.next().ok_or_else(|| denied("project command configuration is not trusted; add a reviewed hash to the explicitly selected host configuration"))?;
    approval.validate().map_err(|error| denied(&error))?;
    if matching.next().is_some() {
        return Err(denied("duplicate project trust approvals"));
    }
    let mut path = root.clone();
    for component in configuration.components() {
        path.push(component.as_os_str());
        if fs::symlink_metadata(&path)?.file_type().is_symlink() {
            return Err(denied("project command configuration cannot use symlinks"));
        }
    }
    if path.canonicalize()?.strip_prefix(&root).is_err() {
        return Err(denied("configuration escaped project root"));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() || file.metadata()?.len() > CONFIG_LIMIT {
        return Err(denied(
            "project command configuration must be a bounded regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(CONFIG_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > CONFIG_LIMIT {
        return Err(denied("project command configuration exceeds 64 KiB"));
    }
    let digest = format!("{:x}", Sha256::digest(&bytes));
    if digest != approval.sha256 {
        return Err(denied(
            "project command configuration changed; review and approve its new hash",
        ));
    }
    Ok((root, bytes, digest))
}

fn resolve_command(
    root: PathBuf,
    config: ProjectCommands,
    digest: String,
    family: &str,
    name: &str,
) -> io::Result<ApprovedCommand> {
    let commands = match family {
        "lsp" => config.lsp,
        "mcp" => config.mcp,
        "checks" => config.checks,
        "extensions" => config.extensions,
        "debug" => config.debug,
        "browser" => config.browser,
        _ => return Err(denied("unsupported project command family")),
    };
    let command = commands
        .into_iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
        .ok_or_else(|| denied("command is absent from approved configuration"))?;
    if !command.program.is_absolute()
        || command.program.as_os_str().len() > 4096
        || command
            .program
            .to_str()
            .is_none_or(|program| program.contains('\0'))
        || command
            .program
            .components()
            .any(|part| matches!(part, Component::ParentDir))
        || command.arguments.len() > 128
        || command
            .arguments
            .iter()
            .any(|argument| argument.len() > 4096 || argument.contains('\0'))
    {
        return Err(denied(
            "approved command requires an absolute executable and bounded arguments",
        ));
    }
    Ok(ApprovedCommand {
        project_root: root,
        program: command.program,
        arguments: command.arguments,
        configuration_sha256: digest,
    })
}
