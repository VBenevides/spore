use crate::{ExecutionError, ExecutionProfile};
use std::collections::BTreeMap;

/// Environment variables a worker shell may receive from trusted host configuration.
pub const ALLOWED_SHELL_ENVIRONMENT: &[&str] = &[
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TZ",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "GOPATH",
    "GOCACHE",
    "GOMODCACHE",
    "PYTHONPYCACHEPREFIX",
    "GOTMPDIR",
    "TMPDIR",
    "GOROOT",
    "CARGO_TARGET_DIR",
    "PIP_CACHE_DIR",
    "npm_config_cache",
    "CC",
    "CXX",
    "PKG_CONFIG_PATH",
    "LD_LIBRARY_PATH",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

/// Reject shell environment keys and values that are not explicitly permitted.
pub fn validate_shell_environment(
    environment: &BTreeMap<String, String>,
) -> Result<(), ExecutionError> {
    for (key, value) in environment {
        if !ALLOWED_SHELL_ENVIRONMENT.contains(&key.as_str())
            || value.len() > 4096
            || value.contains('\0')
        {
            return Err(ExecutionError::Denied(
                "worker environment key or value is not permitted".into(),
            ));
        }
    }
    Ok(())
}

/// Validate explicit, agent-visible values without relaxing the shell allowlist.
pub fn validate_shared_environment(
    environment: &BTreeMap<String, String>,
) -> Result<(), ExecutionError> {
    if environment.len() > 64
        || environment.iter().any(|(key, value)| {
            let mut chars = key.chars();
            !chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
                || value.len() > 4096
                || value.contains('\0')
        })
    {
        return Err(ExecutionError::Denied(
            "shared environment requires at most 64 valid keys and values of at most 4096 bytes without NUL".into(),
        ));
    }
    Ok(())
}

/// Worker environments never inherit the provider process environment.
pub(crate) fn validate_environment(profile: &ExecutionProfile) -> Result<(), ExecutionError> {
    validate_shell_environment(&profile.environment)?;
    validate_shared_environment(&profile.shared_environment)
}

/// Variables Spore manages itself or that would leak credentials. They are
/// never copied from the launching shell.
const NEVER_INHERITED: &[&str] = &[
    "PWD",
    "OLDPWD",
    "SHLVL",
    "_",
    "OPENAI_API_KEY",
    "OPENAI_COMPATIBLE_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENCODE_API_KEY",
    "OPENCODE_GO_API_KEY",
    "PARALLEL_API_KEY",
    "EXA_API_KEY",
];

fn inheritable(key: &str) -> bool {
    !NEVER_INHERITED.contains(&key) && !key.starts_with("SPORE_")
}

/// The launching shell's environment for host commands. Non-UTF-8 entries and
/// excluded names are dropped.
pub fn inherited_environment() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(key, value)| !key.is_empty() && inheritable(key) && !value.contains('\0'))
        .collect()
}

#[cfg(test)]
mod inherit_tests {
    use super::*;

    #[test]
    fn credentials_and_managed_variables_are_not_inherited() {
        for key in ["OPENAI_API_KEY", "ANTHROPIC_API_KEY", "SPORE_THEME"] {
            assert!(!inheritable(key), "{key}");
        }
        for key in ["HOME", "TMPDIR", "PATH", "EDITOR", "GOPATH", "AWS_PROFILE"] {
            assert!(inheritable(key), "{key}");
        }
    }
}
