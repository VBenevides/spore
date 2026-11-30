use spore_tui::connection::ssh;
use std::{path::Path, process::Command};
#[test]
fn ssh_transport_keeps_host_checks_encryption_and_no_forwarding() {
    let arguments = ssh::arguments(
        "user@example.com",
        Path::new("/usr/bin/spore-server"),
        &["--workspace".into(), "/remote/project".into()],
    )
    .unwrap();
    for option in [
        "BatchMode=yes",
        "StrictHostKeyChecking=yes",
        "ClearAllForwardings=yes",
        "ForwardAgent=no",
        "ForwardX11=no",
        "PermitLocalCommand=no",
        "ConnectTimeout=10",
    ] {
        assert!(arguments.iter().any(|argument| argument == option));
    }
    assert_eq!(arguments[arguments.len() - 2], "user@example.com");
    assert!(
        arguments
            .last()
            .unwrap()
            .starts_with("exec '/usr/bin/spore-server'")
    );
    assert!(
        !arguments
            .iter()
            .any(|argument| argument.contains("StrictHostKeyChecking=no")
                || argument.contains("UserKnownHostsFile=/dev/null"))
    );
}
#[test]
fn shell_arguments_roundtrip_without_execution_of_injected_text() {
    let root = tempfile::tempdir().unwrap();
    let marker = root.path().join("must-not-exist");
    let values = vec![
        "spaces and 'quotes'".into(),
        format!("'; touch {}; echo '", marker.display()),
        "$(touch forbidden)".into(),
        "; | > & `command`".into(),
    ];
    let mut args = vec![
        "-c".into(),
        "import json,sys; print(json.dumps(sys.argv[1:]))".into(),
    ];
    args.extend(values.clone());
    let arguments = ssh::arguments("fixture", Path::new("/usr/bin/python3"), &args).unwrap();
    let result = Command::new("/bin/sh")
        .arg("-c")
        .arg(arguments.last().unwrap())
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(
        serde_json::from_slice::<Vec<String>>(&result.stdout).unwrap(),
        values
    );
    assert!(!marker.exists());
}
#[test]
fn rejects_host_option_injection_control_text_and_relative_programs() {
    for host in [
        "-oProxyCommand=touch",
        "host;touch",
        "host name",
        "host\nname",
        "user@host@other",
        "",
    ] {
        assert!(ssh::arguments(host, Path::new("/usr/bin/spore-server"), &[]).is_err());
    }
    for program in ["spore-server", "/tmp/server;touch", "/tmp/server name"] {
        assert!(ssh::arguments("fixture", Path::new(program), &[]).is_err());
    }
    assert!(
        ssh::arguments(
            "fixture",
            Path::new("/usr/bin/spore-server"),
            &["newline\ninjection".into()]
        )
        .is_err()
    );
    assert!(
        ssh::arguments(
            "fixture",
            Path::new("/usr/bin/spore-server"),
            &vec!["x".into(); 129]
        )
        .is_err()
    );
}
