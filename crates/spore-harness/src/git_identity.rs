//! Git author and committer identity used by agent shell commands.
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    process::{Command, Stdio},
};

pub const MAX_NAME_BYTES: usize = 256;
pub const MAX_EMAIL_BYTES: usize = 254;

fn clean(value: &str, max: usize) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()
        && value.len() <= max
        && !value.chars().any(char::is_control)
        && !value.contains('\0'))
    .then(|| value.to_owned())
}

/// Explicit local overrides. `None` inherits from repository-local Git config,
/// then global Git config. `Some("")` is explicitly empty and never inherits.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GitIdentity {
    pub name: Option<String>,
    pub email: Option<String>,
}

impl GitIdentity {
    pub fn validate(&self) -> Result<(), String> {
        if self.name.as_deref().is_some_and(|name| {
            !name.is_empty() && clean(name, MAX_NAME_BYTES).as_deref() != Some(name)
        }) {
            return Err("invalid Git author name; use 1 to 256 visible bytes".into());
        }
        if self.email.as_deref().is_some_and(|email| {
            !email.is_empty()
                && (clean(email, MAX_EMAIL_BYTES).as_deref() != Some(email) || !valid_email(email))
        }) {
            return Err("invalid Git author email; use a bounded address without spaces".into());
        }
        Ok(())
    }
}

pub fn valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && local.len() + domain.len() < MAX_EMAIL_BYTES
        && !email.chars().any(|c| c.is_whitespace() || c.is_control())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    Local,
    Global,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Inherited {
    pub value: String,
    pub source: Source,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Resolved {
    pub name: Option<String>,
    pub email: Option<String>,
    /// Present only when the value came from Git config.
    pub name_inherited: Option<Inherited>,
    pub email_inherited: Option<Inherited>,
}

impl Resolved {
    pub fn environment(&self) -> Vec<(&'static str, String)> {
        let mut environment = Vec::new();
        if let Some(name) = &self.name {
            environment.push(("GIT_AUTHOR_NAME", name.clone()));
            environment.push(("GIT_COMMITTER_NAME", name.clone()));
        }
        if let Some(email) = &self.email {
            environment.push(("GIT_AUTHOR_EMAIL", email.clone()));
            environment.push(("GIT_COMMITTER_EMAIL", email.clone()));
        }
        environment
    }
}

fn configured_with(workspace: &Path, key: &str, global: Option<&Path>) -> Option<Inherited> {
    for (source, scope) in [(Source::Local, "--local"), (Source::Global, "--global")] {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(workspace)
            .args(["config", scope, "--get", key])
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        if let Some(global) = global {
            command.env("GIT_CONFIG_GLOBAL", global);
        }
        let output = command.output().ok()?;
        if !output.status.success() {
            continue;
        }
        let max = if key == "user.name" {
            MAX_NAME_BYTES
        } else {
            MAX_EMAIL_BYTES
        };
        let Ok(text) = String::from_utf8(output.stdout) else {
            continue;
        };
        if let Some(value) = clean(&text, max)
            && (key != "user.email" || valid_email(&value))
        {
            return Some(Inherited { value, source });
        }
    }
    None
}

/// Resolve explicit overrides first, then repository-local Git config, then
/// global Git config. The returned environment values are safe for a worker.
pub fn resolve(workspace: &Path, identity: &GitIdentity) -> Resolved {
    resolve_with_global(workspace, identity, None)
}

fn resolve_with_global(
    workspace: &Path,
    identity: &GitIdentity,
    global: Option<&Path>,
) -> Resolved {
    let mut resolved = Resolved::default();
    if let Some(name) = identity.name.as_deref().and_then(|value| {
        if value.is_empty() {
            Some(String::new())
        } else {
            clean(value, MAX_NAME_BYTES)
        }
    }) {
        resolved.name = Some(name);
    } else if let Some(inherited) = configured_with(workspace, "user.name", global) {
        resolved.name = Some(inherited.value.clone());
        resolved.name_inherited = Some(inherited);
    }
    if let Some(email) = identity.email.as_deref().and_then(|value| {
        if value.is_empty() {
            Some(String::new())
        } else {
            clean(value, MAX_EMAIL_BYTES)
        }
    }) {
        resolved.email = Some(email);
    } else if let Some(inherited) = configured_with(workspace, "user.email", global) {
        resolved.email = Some(inherited.value.clone());
        resolved.email_inherited = Some(inherited);
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git(workspace: &Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(workspace)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }

    fn repository() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        root
    }

    fn global(root: &Path, name: &str, email: &str) -> std::path::PathBuf {
        let path = root.join("gitconfig");
        fs::write(
            &path,
            format!("[user]\n\tname = {name}\n\temail = {email}\n"),
        )
        .unwrap();
        path
    }

    #[test]
    fn local_identity_wins_over_global_and_reaches_the_worker_environment() {
        let repository = repository();
        git(
            repository.path(),
            &["config", "--local", "user.name", "Local User"],
        );
        git(
            repository.path(),
            &["config", "--local", "user.email", "local@example.test"],
        );
        let global = global(repository.path(), "Global User", "global@example.test");
        let resolved =
            resolve_with_global(repository.path(), &GitIdentity::default(), Some(&global));
        assert_eq!(resolved.name.as_deref(), Some("Local User"));
        assert_eq!(resolved.email.as_deref(), Some("local@example.test"));
        assert_eq!(
            resolved.name_inherited.as_ref().unwrap().source,
            Source::Local
        );
        assert_eq!(
            resolved.email_inherited.as_ref().unwrap().source,
            Source::Local
        );
        assert!(
            resolved
                .environment()
                .contains(&("GIT_AUTHOR_NAME", "Local User".into()))
        );
        assert!(
            resolved
                .environment()
                .contains(&("GIT_COMMITTER_EMAIL", "local@example.test".into()))
        );
    }

    #[test]
    fn global_identity_is_the_fallback_and_overrides_win() {
        let repository = repository();
        let global = global(repository.path(), "Global User", "global@example.test");
        let inherited =
            resolve_with_global(repository.path(), &GitIdentity::default(), Some(&global));
        assert_eq!(inherited.name.as_deref(), Some("Global User"));
        assert_eq!(
            inherited.name_inherited.as_ref().unwrap().source,
            Source::Global
        );
        let explicit = resolve_with_global(
            repository.path(),
            &GitIdentity {
                name: Some("Agent User".into()),
                email: Some("agent@example.test".into()),
            },
            Some(&global),
        );
        assert_eq!(explicit.name.as_deref(), Some("Agent User"));
        assert_eq!(explicit.email.as_deref(), Some("agent@example.test"));
        assert!(explicit.name_inherited.is_none());
        assert!(explicit.email_inherited.is_none());
    }

    #[test]
    fn an_explicitly_empty_email_does_not_inherit_and_git_accepts_it() {
        let repository = repository();
        git(
            repository.path(),
            &["config", "user.email", "local@example.test"],
        );
        let global = global(repository.path(), "Global User", "global@example.test");
        let identity = GitIdentity {
            name: Some("Agent User".into()),
            email: Some(String::new()),
        };
        identity.validate().unwrap();
        let resolved = resolve_with_global(repository.path(), &identity, Some(&global));
        assert_eq!(resolved.email.as_deref(), Some(""));
        assert!(resolved.email_inherited.is_none());
        let environment = resolved.environment();
        assert!(environment.contains(&("GIT_AUTHOR_EMAIL", String::new())));
        assert!(environment.contains(&("GIT_COMMITTER_EMAIL", String::new())));
        let author = Command::new("git")
            .arg("-C")
            .arg(repository.path())
            .args(["var", "GIT_AUTHOR_IDENT"])
            .envs(environment)
            .output()
            .unwrap();
        assert!(
            author.status.success(),
            "{}",
            String::from_utf8_lossy(&author.stderr)
        );
        assert!(
            String::from_utf8(author.stdout)
                .unwrap()
                .starts_with("Agent User <> ")
        );
    }

    #[test]
    fn empty_name_is_valid_and_never_falls_back_to_global() {
        let repository = repository();
        let global = global(repository.path(), "Global User", "global@example.test");
        let identity = GitIdentity {
            name: Some(String::new()),
            email: None,
        };
        identity.validate().unwrap();
        let resolved = resolve_with_global(repository.path(), &identity, Some(&global));
        assert_eq!(resolved.name.as_deref(), Some(""));
        assert!(resolved.name_inherited.is_none());
        assert_eq!(resolved.email.as_deref(), Some("global@example.test"));
        assert!(
            resolved
                .environment()
                .contains(&("GIT_AUTHOR_NAME", String::new()))
        );
    }

    #[test]
    fn invalid_or_missing_config_is_not_exported() {
        let repository = repository();
        let global = global(repository.path(), "Bad\u{1}Name", "not-an-email");
        let resolved =
            resolve_with_global(repository.path(), &GitIdentity::default(), Some(&global));
        assert!(resolved.name.is_none());
        assert!(resolved.email.is_none());
        assert!(resolved.environment().is_empty());
        assert!(
            GitIdentity {
                name: Some(" padded ".into()),
                email: None
            }
            .validate()
            .is_err()
        );
        assert!(
            GitIdentity {
                name: None,
                email: Some("not-an-email".into())
            }
            .validate()
            .is_err()
        );
        assert!(
            GitIdentity {
                name: Some("Agent User".into()),
                email: Some("agent@example.test".into())
            }
            .validate()
            .is_ok()
        );
    }
}
