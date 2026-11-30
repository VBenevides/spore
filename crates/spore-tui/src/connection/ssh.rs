use std::{io, path::Path};

/// Build one quoted remote exec command. No local shell is used.
pub fn arguments(host: &str, program: &Path, arguments: &[String]) -> io::Result<Vec<String>> {
    let program = program
        .to_str()
        .ok_or_else(|| io::Error::other("remote executable must be UTF-8"))?;
    if host.is_empty()
        || host.len() > 255
        || host.starts_with('-')
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._@-".contains(&byte))
        || host.matches('@').count() > 1
    {
        return Err(io::Error::other(
            "SSH target must be a bounded host alias or user@host without options",
        ));
    }
    if !program.starts_with('/')
        || program.len() > 1024
        || !program
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
        || arguments.len() > 128
        || arguments.iter().map(String::len).sum::<usize>() > 16_384
        || arguments
            .iter()
            .any(|argument| argument.chars().any(char::is_control))
    {
        return Err(io::Error::other(
            "remote executable must be an absolute safe path and arguments must be bounded text",
        ));
    }
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
    let mut remote = format!("exec {}", quote(program));
    for argument in arguments {
        remote.push(' ');
        remote.push_str(&quote(argument));
    }
    let mut result: Vec<String> = [
        "-T",
        "-S",
        "none",
        "-a",
        "-x",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "ForwardAgent=no",
        "-o",
        "ForwardX11=no",
        "-o",
        "PermitLocalCommand=no",
        "-o",
        "RemoteCommand=none",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=2",
        "--",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    result.push(host.to_owned());
    result.push(remote);
    Ok(result)
}
