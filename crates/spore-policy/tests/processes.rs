use spore_policy::*;
use std::path::Path;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn shell_preserves_exit_status_and_filters_parent_environment() {
    let root = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let result = env
        .execute(
            Operation::Shell {
                command: "printf hello; printf failure >&2; exit 7".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.exit_code, 7);
    assert_eq!(result.stdout, "hello");
    assert_eq!(result.stderr, "failure");
}

#[tokio::test]
async fn timeout_and_shutdown_stop_owned_commands() {
    let root = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let result = env
        .execute(
            Operation::Shell {
                command: "sleep 30 & wait".into(),
                timeout_ms: 30,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(result.unwrap_err().to_string().contains("deadline"));
    let running = {
        let env = env.clone();
        tokio::spawn(async move {
            env.execute(
                Operation::Shell {
                    command: "sleep 30".into(),
                    timeout_ms: 10000,
                },
                CancellationToken::new(),
            )
            .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    env.shutdown().await.unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), running)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
}

#[tokio::test]
async fn large_output_has_a_private_recovery_log() {
    let root = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::Shell {
                command: "printf 'HEAD-MARK\\n'; head -c 200000 /dev/zero | tr '\\0' x; printf '\\nTAIL-MARK-END\\n'".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.truncated);
    assert!(
        output.stdout.starts_with("HEAD-MARK\n"),
        "{:?}",
        output.stdout
    );
    assert!(
        output.stdout.ends_with("TAIL-MARK-END\n"),
        "{:?}",
        output.stdout
    );
    assert!(
        output.stdout.contains("[output truncated:"),
        "{:?}",
        output.stdout
    );
    assert!(
        output.stdout.len() <= 65_536 + 128,
        "visible output exceeded its budget: {}",
        output.stdout.len()
    );
    assert!(output.stderr.contains("Full output:"));
    let path = output
        .stderr
        .split("Full output: ")
        .nth(1)
        .unwrap()
        .split(" (private")
        .next()
        .unwrap();
    let raw = std::fs::read(std::path::Path::new(path).join("stdout")).unwrap();
    assert_eq!(raw.len(), 200_025);
    assert!(raw.starts_with(b"HEAD-MARK\n"));
    assert!(raw.ends_with(b"TAIL-MARK-END\n"));
    assert!(raw.len() > output.stdout.len());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[tokio::test]
async fn stable_profile_home_persists_across_shell_calls() {
    let root = tempfile::tempdir().unwrap();
    let base = tempfile::tempdir().unwrap();
    let home = base.path().join("trial-home");
    assert!(!home.exists());
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            home: Some(home.clone()),
            inherit_environment: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let first = env
        .execute(
            Operation::Shell {
                command:
                    "printf '%s\\n%s\\n' \"$HOME\" \"$TMPDIR\"; printf persisted > \"$HOME/marker\""
                        .into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        first.stdout,
        format!("{}\n{}\n", home.display(), home.display())
    );
    let second = env
        .execute(
            Operation::Shell {
                command: "cat \"$HOME/marker\"; printf '%s\\n%s\\n' \"$HOME\" \"$TMPDIR\"".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        second.stdout,
        format!("persisted{}\n{}\n", home.display(), home.display())
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&home).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}

#[tokio::test]
async fn absent_profile_home_uses_a_temporary_directory() {
    let root = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::Shell {
                command: "printf '%s' \"$HOME\"".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!output.stdout.is_empty());
}

#[tokio::test]
async fn managed_shell_uses_stable_profile_home() {
    let root = tempfile::tempdir().unwrap();
    let base = tempfile::tempdir().unwrap();
    let home = base.path().join("managed-home");
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            home: Some(home.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::ManagedShell {
                live: None,
                command: "printf '%s' \"$HOME\"".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout, home.to_string_lossy());
}

#[tokio::test]
async fn pipelines_preserve_a_failing_stage_when_bash_is_available() {
    if !Path::new("/bin/bash").is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::Shell {
                command: "false | true".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_ne!(
        output.exit_code, 0,
        "pipefail must preserve the failing pipeline stage"
    );
}

#[tokio::test]
async fn shell_sets_no_color_by_default() {
    let root = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::Shell {
                command: "printf '%s' \"$NO_COLOR\"".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout, "1");
}

#[tokio::test]
async fn large_shell_output_keeps_the_first_lines_and_final_summary() {
    let root = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::Shell {
                command: "printf 'HEAD-MARK\\n'; seq 1 500; printf 'MIDDLE MARKER\\n'; seq 501 2000; printf 'TAIL-MARK-END\\n'".into(),
                timeout_ms: 5000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 0);
    assert!(output.truncated);
    assert!(output.stdout.starts_with("HEAD-MARK\n"));
    assert!(output.stdout.ends_with("TAIL-MARK-END\n"));
    assert!(output.stdout.contains("[output truncated: first"));
    assert!(output.stdout.contains("/ last"));
    assert!(output.stdout.len() <= 65_536 + 128);
    assert!(!output.stdout.contains("MIDDLE MARKER"));
}

#[tokio::test]
async fn failing_command_tail_is_visible() {
    let root = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::Shell {
                command: "seq 1 1000 >&2; printf 'final failure reason\\n' >&2; exit 9".into(),
                timeout_ms: 5000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 9);
    assert!(output.truncated);
    assert!(output.stderr.starts_with("1\n2\n"));
    assert!(output.stderr.contains("final failure reason\n"));
    assert!(output.stderr.contains("[output truncated: first"));
    assert!(output.stderr.len() <= 65_536 + 128);
}

#[tokio::test]
async fn ansi_and_progress_output_is_cleaned_only_from_the_visible_result() {
    let root = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::Shell {
                command: "printf '\\033[31mred\\033[0m\\rprogress 1\\033[K\\rprogress 2\\033[K\\n'; seq 1 1000; printf '\\033[32mFINAL\\033[0m summary\\n'".into(),
                timeout_ms: 5000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.exit_code, 0);
    assert!(output.truncated);
    assert!(output.stdout.starts_with("progress 2\n"));
    assert!(output.stdout.ends_with("FINAL summary\n"));
    assert!(output.stdout.contains("[output truncated: first"));
    assert!(output.stdout.len() <= 65_536 + 128);
    assert!(!output.stdout.contains('\r'));
    assert!(!output.stdout.contains('\u{1b}'));
    let path = output
        .stderr
        .split("Full output: ")
        .nth(1)
        .unwrap()
        .split(" (private")
        .next()
        .unwrap();
    let raw = std::fs::read(std::path::Path::new(path).join("stdout")).unwrap();
    assert!(raw.contains(&0x1b));
    assert!(raw.contains(&b'\r'));
    assert!(raw.windows(10).any(|window| window == b"progress 1"));
    assert!(raw.windows(5).any(|window| window == b"FINAL"));
    assert!(raw.len() > output.stdout.len());
    std::fs::remove_dir_all(path).unwrap();
}

#[tokio::test]
async fn parent_environment_sentinel_is_not_inherited() {
    const KEY: &str = "SPORE_POLICY_SENTINEL_SECRET";
    // SAFETY: no other test reads this name, and the shell clears its environment.
    unsafe { std::env::set_var(KEY, "sentinel-value") };
    let root = tempfile::tempdir().unwrap();
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::Shell {
                command: format!("printf '%s' \"${{{KEY}:-absent}}\""),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    unsafe { std::env::remove_var(KEY) };
    assert_eq!(output.stdout, "absent");
}

#[tokio::test]
async fn profile_path_overrides_default_path() {
    let root = tempfile::tempdir().unwrap();
    let mut profile = ExecutionProfile {
        workspace: root.path().into(),
        ..Default::default()
    };
    profile
        .environment
        .insert("PATH".into(), "/spore/custom/bin".into());
    let env = select_backend("none")
        .unwrap()
        .create(profile)
        .await
        .unwrap();
    let output = env
        .execute(
            Operation::Shell {
                command: "printf '%s' \"$PATH\"".into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.stdout, "/spore/custom/bin");
}

#[tokio::test]
async fn inherited_environment_reaches_host_shells_only_when_enabled() {
    // Cargo exports CARGO_MANIFEST_DIR to the test process.
    let expected = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    for (inherit, visible) in [(true, true), (false, false)] {
        let root = tempfile::tempdir().unwrap();
        let env = select_backend("none")
            .unwrap()
            .create(ExecutionProfile {
                workspace: root.path().into(),
                inherit_environment: inherit,
                ..Default::default()
            })
            .await
            .unwrap();
        let result = env
            .execute(
                Operation::Shell {
                    command: "printf %s \"$CARGO_MANIFEST_DIR\"; printf ' %s' \"$HOME\"".into(),
                    timeout_ms: 2000,
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let (value, home) = result.stdout.split_once(' ').unwrap();
        assert_eq!(value == expected, visible);
        let parent_home = std::env::var("HOME").unwrap();
        assert_eq!(home == parent_home, inherit);
    }
}

#[tokio::test]
async fn host_paths_let_file_tools_leave_the_workspace_only_when_enabled() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let outside = root.path().join("outside.txt");
    std::fs::write(&outside, "secret\n").unwrap();
    for (host_paths, allowed) in [(true, true), (false, false)] {
        let profile = ExecutionProfile {
            workspace: workspace.clone(),
            host_paths,
            ..Default::default()
        };
        let resolved = resolve_path(&profile, outside.to_str().unwrap(), false);
        assert_eq!(resolved.is_ok(), allowed, "host_paths={host_paths}");
        let written = resolve_path(&profile, outside.to_str().unwrap(), true);
        assert_eq!(written.is_ok(), allowed);
    }
}
