//! Persistent, owner-only approval grants scoped to one workspace. Invalid
//! state fails closed to prompting instead of blocking startup.
use serde::{Deserialize, Serialize};
use spore_models::ToolCall;
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

const VERSION: u32 = 1;
const FILE_NAME: &str = "approval-grants.json";
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_GRANTS: usize = 256;
const MAX_TOOL_BYTES: usize = 128;
const MAX_SCOPE_BYTES: usize = 8_192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    workspace: String,
    tool: String,
    scope: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u32,
    grants: Vec<Grant>,
}

/// Exact tool/scope grants for one canonical workspace. The optional path
/// keeps the store usable in memory for tests; a disabled store never allows.
pub struct Grants {
    grants: Mutex<Vec<Grant>>,
    path: Option<PathBuf>,
    workspace: String,
}

fn valid_key(workspace: &str, tool: &str, scope: &str) -> bool {
    !workspace.is_empty()
        && !tool.is_empty()
        && tool.len() <= MAX_TOOL_BYTES
        && !scope.is_empty()
        && scope.len() <= MAX_SCOPE_BYTES
}

impl Grant {
    fn valid(&self) -> bool {
        valid_key(&self.workspace, &self.tool, &self.scope)
    }

    fn matches(&self, workspace: &str, tool: &str, scope: &str) -> bool {
        self.workspace == workspace && self.tool == tool && self.scope == scope
    }
}

fn grant_path(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE_NAME)
}

/// Load the store for one workspace. Missing state starts empty; any invalid
/// state starts empty so the next request prompts instead of failing startup.
pub fn open(state_dir: &Path, workspace: &Path) -> Grants {
    let workspace = std::fs::canonicalize(workspace)
        .unwrap_or_else(|_| workspace.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let path = grant_path(state_dir);
    let grants = load(&path).unwrap_or_default();
    Grants {
        grants: Mutex::new(grants),
        path: Some(path),
        workspace,
    }
}

/// A non-persistent store for callers that only support single-use approvals.
pub fn disabled() -> Grants {
    Grants::disabled()
}

fn load(path: &Path) -> Option<Vec<Grant>> {
    if std::fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
    {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return None;
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return None;
    }
    let saved = serde_json::from_slice::<Saved>(&bytes).ok()?;
    if saved.version != VERSION || saved.grants.len() > MAX_GRANTS {
        return None;
    }
    if saved.grants.iter().any(|grant| !grant.valid()) {
        return None;
    }
    Some(saved.grants)
}

fn save(path: &Path, grants: &[Grant]) -> io::Result<()> {
    let bytes = serde_json::to_vec(&Saved {
        version: VERSION,
        grants: grants.to_vec(),
    })
    .map_err(io::Error::other)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "approval grants file exceeds bounds",
        ));
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    temporary.write_all(&bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    std::fs::File::open(parent)?.sync_all()
}

impl Grants {
    /// Load the persistent store for one workspace.
    pub fn open(state_dir: &Path, workspace: &Path) -> Self {
        open(state_dir, workspace)
    }

    /// A non-persistent store for callers that only support single-use approvals.
    pub fn disabled() -> Self {
        Self {
            grants: Mutex::new(Vec::new()),
            path: None,
            workspace: String::new(),
        }
    }

    /// Exact workspace, tool, and scope match only.
    pub fn allows(&self, tool: &str, scope: &str) -> bool {
        if self.workspace.is_empty() {
            return false;
        }
        self.grants
            .lock()
            .map(|grants| {
                grants
                    .iter()
                    .any(|grant| grant.matches(&self.workspace, tool, scope))
            })
            .unwrap_or(false)
    }

    /// Persist one exact grant, dropping the oldest entry when the store is
    /// full. The in-memory store only changes after the file is durable.
    pub fn insert(&self, tool: &str, scope: &str) -> io::Result<()> {
        if !valid_key(&self.workspace, tool, scope) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid approval grant key",
            ));
        }
        let mut grants = self
            .grants
            .lock()
            .map_err(|_| io::Error::other("approval grant lock failed"))?;
        let mut next = grants.clone();
        next.retain(|grant| !grant.matches(&self.workspace, tool, scope));
        next.push(Grant {
            workspace: self.workspace.clone(),
            tool: tool.into(),
            scope: scope.into(),
        });
        while next.len() > MAX_GRANTS {
            next.remove(0);
        }
        if let Some(path) = &self.path {
            save(path, &next)?;
        }
        *grants = next;
        Ok(())
    }

    /// Exact key for a tool call. Tools without a stable command/path use the
    /// serialized arguments. No trimming or normalization is applied.
    pub fn key(call: &ToolCall) -> Option<(String, String)> {
        if call.name.is_empty() || call.name.len() > MAX_TOOL_BYTES {
            return None;
        }
        let scope = match call.name.as_str() {
            "bash" => call.arguments.get("command")?.as_str()?.to_owned(),
            "read" | "write" | "edit" => call.arguments.get("path")?.as_str()?.to_owned(),
            _ => serde_json::to_string(&call.arguments).ok()?,
        };
        if scope.is_empty() || scope.len() > MAX_SCOPE_BYTES {
            return None;
        }
        Some((call.name.clone(), scope))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn workspace(directory: &Path) -> PathBuf {
        let path = directory.join("workspace");
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn write_private(path: &Path, bytes: &[u8]) {
        std::fs::write(path, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    fn saved(workspace: &str, tool: &str, scope: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "version": 1,
            "grants": [{"workspace":workspace,"tool":tool,"scope":scope}],
        }))
        .unwrap()
    }

    #[test]
    fn missing_and_invalid_state_fails_closed() {
        let state = tempfile::tempdir().unwrap();
        let workspace = workspace(state.path());
        let path = grant_path(state.path());
        let workspace = workspace.to_str().unwrap();

        let empty = open(state.path(), Path::new(workspace));
        assert!(!empty.allows("bash", "cargo test"));

        write_private(&path, b"not json");
        assert!(!open(state.path(), Path::new(workspace)).allows("bash", "cargo test"));

        write_private(&path, b"{\"version\":2,\"grants\":[]}");
        assert!(!open(state.path(), Path::new(workspace)).allows("bash", "cargo test"));

        write_private(&path, saved(workspace, "bash", "cargo test").as_slice());
        assert!(open(state.path(), Path::new(workspace)).allows("bash", "cargo test"));
    }

    #[cfg(unix)]
    #[test]
    fn public_or_symlinked_state_fails_closed() {
        use std::os::unix::fs::PermissionsExt;

        let state = tempfile::tempdir().unwrap();
        let workspace = workspace(state.path());
        let path = grant_path(state.path());
        let workspace = workspace.to_str().unwrap();

        write_private(&path, &saved(workspace, "bash", "cargo test"));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!open(state.path(), Path::new(workspace)).allows("bash", "cargo test"));

        let target = state.path().join("target.json");
        write_private(&target, &saved(workspace, "bash", "cargo test"));
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(!open(state.path(), Path::new(workspace)).allows("bash", "cargo test"));
    }

    #[test]
    fn oversized_file_and_entries_fail_closed() {
        let state = tempfile::tempdir().unwrap();
        let workspace = workspace(state.path());
        let path = grant_path(state.path());
        let workspace = workspace.to_str().unwrap();

        let mut oversized = vec![b' '; MAX_FILE_BYTES as usize + 1];
        oversized[0] = b'{';
        write_private(&path, &oversized);
        assert!(!open(state.path(), Path::new(workspace)).allows("bash", "cargo test"));

        let mut grants = (0..=MAX_GRANTS)
            .map(|index| json!({"workspace":workspace,"tool":"bash","scope":format!("scope-{index}")}))
            .collect::<Vec<_>>();
        write_private(
            &path,
            serde_json::to_vec(&json!({"version":1,"grants":grants}))
                .unwrap()
                .as_slice(),
        );
        assert!(!open(state.path(), Path::new(workspace)).allows("bash", "scope-0"));

        grants = vec![
            json!({"workspace":workspace,"tool":"x".repeat(MAX_TOOL_BYTES + 1),"scope":"scope"}),
        ];
        write_private(
            &path,
            serde_json::to_vec(&json!({"version":1,"grants":grants}))
                .unwrap()
                .as_slice(),
        );
        assert!(!open(state.path(), Path::new(workspace)).allows("bash", "scope"));

        grants = vec![
            json!({"workspace":workspace,"tool":"bash","scope":"s".repeat(MAX_SCOPE_BYTES + 1)}),
        ];
        write_private(
            &path,
            serde_json::to_vec(&json!({"version":1,"grants":grants}))
                .unwrap()
                .as_slice(),
        );
        assert!(!open(state.path(), Path::new(workspace)).allows("bash", "scope"));

        grants = vec![json!({"workspace":workspace,"tool":"","scope":"scope"})];
        write_private(
            &path,
            serde_json::to_vec(&json!({"version":1,"grants":grants}))
                .unwrap()
                .as_slice(),
        );
        assert!(!open(state.path(), Path::new(workspace)).allows("bash", "scope"));
    }

    #[test]
    fn insert_load_and_exact_workspace_tool_scope_matching() {
        let state = tempfile::tempdir().unwrap();
        let workspace = workspace(state.path());
        let other = state.path().join("other");
        std::fs::create_dir_all(&other).unwrap();

        let grants = open(state.path(), &workspace);
        assert!(!grants.allows("bash", "cargo test"));
        grants.insert("bash", "cargo test").unwrap();
        assert!(grants.allows("bash", "cargo test"));
        assert!(!grants.allows("bash", "cargo test "));
        assert!(!grants.allows("bash", " cargo test"));
        assert!(!grants.allows("read", "cargo test"));

        let reloaded = open(state.path(), &workspace);
        assert!(reloaded.allows("bash", "cargo test"));
        assert!(!open(state.path(), &other).allows("bash", "cargo test"));
    }

    #[test]
    fn insert_deduplicates_and_drops_the_oldest_entry_at_the_bound() {
        let state = tempfile::tempdir().unwrap();
        let workspace = workspace(state.path());
        let grants = open(state.path(), &workspace);

        grants.insert("bash", "same").unwrap();
        grants.insert("bash", "same").unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(grant_path(state.path())).unwrap()).unwrap();
        assert_eq!(saved["grants"].as_array().unwrap().len(), 1);

        for index in 0..MAX_GRANTS {
            grants.insert("bash", &format!("scope-{index}")).unwrap();
        }
        assert_eq!(grants.grants.lock().unwrap().len(), MAX_GRANTS);
        assert!(!grants.allows("bash", "same"));

        grants.insert("bash", "newest").unwrap();
        assert_eq!(grants.grants.lock().unwrap().len(), MAX_GRANTS);
        assert!(!grants.allows("bash", "scope-0"));
        assert!(grants.allows("bash", "scope-1"));
        assert!(grants.allows("bash", "newest"));

        assert!(grants.insert("", "scope").is_err());
        assert!(grants.insert("bash", "").is_err());
        assert!(
            grants
                .insert(&"t".repeat(MAX_TOOL_BYTES + 1), "scope")
                .is_err()
        );
        assert!(
            grants
                .insert("bash", &"s".repeat(MAX_SCOPE_BYTES + 1))
                .is_err()
        );
    }

    #[test]
    fn call_keys_are_exact_and_reject_invalid_names_and_scopes() {
        let key = |name: &str, arguments: serde_json::Value| {
            Grants::key(&ToolCall {
                id: "call".into(),
                name: name.into(),
                arguments,
            })
        };
        assert_eq!(
            key("bash", json!({"command":"cargo test"})),
            Some(("bash".into(), "cargo test".into()))
        );
        assert_eq!(
            key("read", json!({"path":"src/lib.rs"})),
            Some(("read".into(), "src/lib.rs".into()))
        );
        assert_eq!(
            key("write", json!({"path":"notes","content":"one"})),
            Some(("write".into(), "notes".into()))
        );
        assert_eq!(
            key("write", json!({"path":"notes","content":"two"})),
            Some(("write".into(), "notes".into()))
        );
        assert_eq!(
            key("edit", json!({"path":"notes","old":"a","new":"b"})),
            Some(("edit".into(), "notes".into()))
        );
        assert_eq!(
            key("custom", json!({"a":1,"b":2})),
            Some(("custom".into(), "{\"a\":1,\"b\":2}".into()))
        );
        assert_eq!(key("bash", json!({})), None);
        assert_eq!(key("bash", json!({"command":""})), None);
        assert_eq!(key("bash", json!({"command":7})), None);
        assert_eq!(
            key("read", json!({"path":" "})),
            Some(("read".into(), " ".into()))
        );
        assert_eq!(key("", json!({})), None);
        assert_eq!(key(&"t".repeat(MAX_TOOL_BYTES + 1), json!({})), None);
        assert_eq!(
            key("bash", json!({"command":"s".repeat(MAX_SCOPE_BYTES + 1)})),
            None
        );
        assert_eq!(
            key("bash", json!({"command":"s".repeat(MAX_SCOPE_BYTES)})),
            Some(("bash".into(), "s".repeat(MAX_SCOPE_BYTES)))
        );
    }

    #[test]
    fn disabled_store_never_allows_and_cannot_insert() {
        let grants = disabled();
        assert!(!grants.allows("bash", "cargo test"));
        assert!(grants.insert("bash", "cargo test").is_err());
    }
}
