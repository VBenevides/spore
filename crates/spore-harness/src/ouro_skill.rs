//! Keep a local `ouro-quality` skill equal to the text that the installed Ouro
//! prints with `ouro skill`, so the instructions match the gate that runs.
use crate::config::Config;
use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

/// `0`, `off`, `false`, or `no` stops the check.
const SYNC_VARIABLE: &str = "SPORE_OURO_SKILL_SYNC";
const DEADLINE: Duration = Duration::from_secs(10);
const LIMIT: u64 = 256 * 1024;

/// Start the check in the background. It does nothing for an offline fixture, a
/// read-only host, an opt-out, or a host without Ouro. A failure changes nothing.
pub fn start_sync(config: &Config) {
    let opted_out = std::env::var(SYNC_VARIABLE)
        .is_ok_and(|value| matches!(value.as_str(), "0" | "off" | "false" | "no"));
    if config.script.is_some() || config.read_only_host() || opted_out {
        return;
    }
    let Some(program) = crate::extensions::locate("ouro", &config.workspace) else {
        return;
    };
    let state_dir = config.state_dir.clone();
    tokio::spawn(async move {
        match sync(&program, &state_dir).await {
            Ok(true) => eprintln!("spore: updated the ouro-quality skill from `ouro skill`"),
            Ok(false) => {}
            Err(error) => eprintln!("spore: ouro-quality skill check failed: {error}"),
        }
    });
}

/// Replace a different local skill with the output of `program skill` and keep
/// the old text in `SKILL.md.bak`. A missing or symlinked skill stays as it is.
/// The result reports whether the skill changed.
pub async fn sync(program: &Path, state_dir: &Path) -> io::Result<bool> {
    let directory = state_dir.join("skills").join("ouro-quality");
    let path = directory.join("SKILL.md");
    let real = |path: &Path| fs::symlink_metadata(path).map(|metadata| metadata.file_type());
    if !real(&directory).is_ok_and(|kind| kind.is_dir())
        || !real(&path).is_ok_and(|kind| kind.is_file())
    {
        return Ok(false);
    }
    let text = printed_skill(program, state_dir).await?;
    let current = fs::read(&path)?;
    if current == text.as_bytes() {
        return Ok(false);
    }
    replace(&directory, "SKILL.md.bak", &current)?;
    replace(&directory, "SKILL.md", text.as_bytes())?;
    Ok(true)
}

async fn printed_skill(program: &Path, directory: &Path) -> io::Result<String> {
    let mut child = Command::new(program)
        .arg("skill")
        .env_clear()
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("ouro output is unavailable"))?;
    let mut text = String::new();
    let status = tokio::time::timeout(DEADLINE, async {
        stdout.take(LIMIT + 1).read_to_string(&mut text).await?;
        if text.len() as u64 > LIMIT {
            return Err(io::Error::other("`ouro skill` output is too large"));
        }
        child.wait().await
    })
    .await
    .map_err(|_| io::Error::other("`ouro skill` timed out"))??;
    // An Ouro release without this command exits with an error.
    let named = text
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---"))
        .is_some_and(|(header, _)| header.lines().any(|line| line == "name: ouro-quality"));
    if !status.success() || !named {
        return Err(io::Error::other("`ouro skill` did not print the skill"));
    }
    Ok(text)
}

fn replace(directory: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.persist(directory.join(name))?;
    Ok(())
}
