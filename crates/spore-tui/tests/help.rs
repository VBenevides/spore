use std::process::{Command, Stdio};

fn help_output(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_spore-tui"))
        .args(args)
        .stdin(Stdio::null())
        .env_remove("SPORE_STATE_DIR")
        .env_remove("XDG_DATA_HOME")
        .output()
        .unwrap()
}

#[test]
fn help_prints_the_man_page() {
    let output = help_output(&["--help"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    for heading in [
        "NAME",
        "SYNOPSIS",
        "SLASH COMMANDS",
        "FILES",
        "ENVIRONMENT",
        "SEE ALSO",
    ] {
        assert!(
            text.contains(heading),
            "{heading} missing from help:\n{text}"
        );
    }
    assert!(text.contains("/request"), "{text}");
    assert!(text.contains("--read-only-host"), "{text}");
}

#[test]
fn version_prints_without_starting_the_server() {
    for flag in ["--version", "-V"] {
        let output = help_output(&[flag]);
        assert!(
            output.status.success(),
            "{flag}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.starts_with("spore "), "{flag}: {text}");
        assert!(text.contains(env!("CARGO_PKG_VERSION")), "{flag}: {text}");
    }
}

#[test]
fn short_help_flag_also_succeeds() {
    let output = help_output(&["-h"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("SLASH COMMANDS"));
}

#[test]
fn help_does_not_start_the_server_or_require_a_terminal() {
    let output = help_output(&["--server", "/nonexistent/spore-server", "--help"]);
    assert!(
        output.status.success(),
        "help tried to use the server: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("NAME"));
}
