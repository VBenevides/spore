#![cfg(unix)]

use std::{
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

#[test]
fn current_backend_and_launch_options_reach_the_server_unchanged() {
    let root = tempfile::tempdir().unwrap();
    let server = root.path().join("server");
    let captured = root.path().join("arguments");
    std::fs::write(
        &server,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$SPORE_TEST_ARGS\"\nread -r frame\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o700)).unwrap();
    for preset in ["spore-regular", "spore-slim", "spore-native", "pi-rewrite"] {
        let forwarded = [
            "--agent-backend",
            preset,
            "--backend",
            "none",
            "--system-prompt-source",
            "spore-slim",
            "--instructions-source",
            "spore-regular",
            "--tools-source",
            "spore-regular",
            "--tool-schemas-source",
            "spore-slim",
            "--tool-output-source",
            "spore-slim",
            "--agent-loop-source",
            "spore-regular",
            "--context-source",
            "spore-slim",
            "--transport-source",
            "spore-regular",
            "--thinking-level",
            "high",
            "--no-reasoning-trace",
            "--clean-env",
            "--no-sandbox-ssh-agent",
            "--tools-profile",
            "minimal",
            "--no-auto-resume",
            "--shell-env",
            "CFLAGS=-O2",
        ];
        let mut child = Command::new(env!("CARGO_BIN_EXE_spore-tui"))
            .arg("--plain")
            .arg("--server")
            .arg(&server)
            .args(forwarded)
            .env("SPORE_TEST_ARGS", &captured)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"offline check\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        // The stub deliberately closes without a reply. No provider is called.
        assert!(!output.status.success());
        let actual = std::fs::read_to_string(&captured).unwrap();
        assert_eq!(actual.lines().collect::<Vec<_>>(), forwarded, "{preset}");
    }
}
