//! Optional parser-backed search through a host-installed ast-grep executable.
use crate::{ExecutionError, ExecutionOutput, ExecutionProfile, resolve_path};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

pub(crate) struct Request {
    pub path: String,
    pub pattern: String,
    pub language: String,
    pub limit: usize,
}

fn executable(paths: &[&str]) -> Result<PathBuf, ExecutionError> {
    paths.iter().map(PathBuf::from).find(|path| path.is_file()).ok_or_else(|| {
        ExecutionError::Failed("AST search requires a host-installed ast-grep executable; none was found in trusted system paths".into())
    })
}

async fn invoke(
    executable: &Path,
    home: &Path,
    path: &Path,
    language: &str,
    matcher: (&str, &str),
    cancel: CancellationToken,
    lifetime: CancellationToken,
) -> Result<ExecutionOutput, ExecutionError> {
    let mut command = Command::new(executable);
    command
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("PATH", "/usr/bin:/bin")
        .arg("run")
        .arg("--config")
        .arg(home.join("sgconfig.yml"))
        .arg("--lang")
        .arg(language)
        .arg(matcher.0)
        .arg(matcher.1)
        .arg("--json=stream")
        .arg("--color=never")
        .arg("--threads=1")
        .arg("--no-ignore=parent")
        .arg("--no-ignore=global")
        .arg("--globs=!**/.git/**")
        .arg("--globs=!**/.agent-work/**")
        .arg("--globs=!**/target/**")
        .arg("--globs=!**/node_modules/**")
        .arg("--")
        .arg(path);
    let output = crate::process::supervise(command, 1500, cancel, lifetime, 48_000).await?;
    if ![0, 1].contains(&output.exit_code) || !output.stderr.is_empty() || output.truncated {
        return Err(ExecutionError::Failed(format!(
            "AST search did not complete cleanly (exit {}, truncated {}): {}",
            output.exit_code, output.truncated, output.stderr
        )));
    }
    Ok(output)
}

pub(crate) async fn run(
    profile: &ExecutionProfile,
    request: Request,
    cancel: CancellationToken,
    lifetime: CancellationToken,
) -> Result<ExecutionOutput, ExecutionError> {
    if request.pattern.is_empty()
        || request.pattern.len() > 4096
        || request.pattern.contains('\0')
        || !(1..=200).contains(&request.limit)
    {
        return Err(ExecutionError::Denied(
            "invalid AST pattern or result limit".into(),
        ));
    }
    if !["rust", "python", "javascript", "typescript", "go", "json"]
        .contains(&request.language.as_str())
    {
        return Err(ExecutionError::Denied(
            "unsupported AST language; use rust, python, javascript, typescript, go, or json"
                .into(),
        ));
    }
    if cancel.is_cancelled() || lifetime.is_cancelled() {
        return Err(ExecutionError::Cancelled);
    }
    let path = resolve_path(profile, &request.path, false)?;
    let executable = executable(&[
        "/usr/bin/ast-grep",
        "/usr/sbin/ast-grep",
        "/usr/local/bin/ast-grep",
    ])?;
    let home = crate::process::private_directory_in(profile.scratch.as_deref(), "spore-ast-")?;
    // An explicit empty host-owned config prevents project config or custom parser loading.
    std::fs::write(home.path().join("sgconfig.yml"), "")?;
    let syntax = invoke(
        &executable,
        home.path(),
        &path,
        &request.language,
        ("--kind", "ERROR"),
        cancel.clone(),
        lifetime.clone(),
    )
    .await?;
    if !syntax.stdout.trim().is_empty() {
        return Err(ExecutionError::Failed(
            "AST source contains parser ERROR nodes; repair the source or narrow the path".into(),
        ));
    }
    let output = invoke(
        &executable,
        home.path(),
        &path,
        &request.language,
        ("--pattern", &request.pattern),
        cancel,
        lifetime,
    )
    .await?;
    let base = if path.is_dir() {
        &path
    } else {
        path.parent().unwrap_or(&path)
    };
    let mut matches = Vec::new();
    let mut truncated = false;
    let mut bytes = 0;
    for line in output.stdout.lines().filter(|line| !line.trim().is_empty()) {
        let value: Value = serde_json::from_str(line).map_err(|error| {
            ExecutionError::Failed(format!("invalid ast-grep response: {error}"))
        })?;
        let file = value["file"]
            .as_str()
            .ok_or_else(|| ExecutionError::Failed("ast-grep response lacks a file".into()))?;
        let confirmed = resolve_path(profile, file, false)?;
        let relative = confirmed.strip_prefix(base).map_err(|_| {
            ExecutionError::Denied("AST result is outside the requested root".into())
        })?;
        let text = value["text"]
            .as_str()
            .ok_or_else(|| ExecutionError::Failed("ast-grep response lacks match text".into()))?;
        let range = &value["range"];
        if !range.is_object() {
            return Err(ExecutionError::Failed(
                "ast-grep response lacks a range".into(),
            ));
        }
        let result = json!({"path":relative,"text":text,"range":range});
        bytes += serde_json::to_vec(&result)
            .map_err(|error| ExecutionError::Failed(error.to_string()))?
            .len();
        if matches.len() == request.limit || bytes > 40_000 {
            truncated = true;
            break;
        }
        matches.push(result);
    }
    Ok(ExecutionOutput {
        stdout: json!({"backend":"ast-grep","matching":"parser_ast","range_base":0,"matches":matches,"truncated":truncated}).to_string(),
        stderr: String::new(), exit_code: 0, truncated,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn missing_parser_backend_is_an_error() {
        assert!(super::executable(&["/nonexistent/spore-ast-grep"]).is_err());
    }
}
