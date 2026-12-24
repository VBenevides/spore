use spore_policy::*;
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

#[test]
fn shell_environment_allows_build_caches_and_rejects_secrets() {
    for key in [
        "GOTMPDIR",
        "TMPDIR",
        "GOROOT",
        "CARGO_TARGET_DIR",
        "GOPATH",
        "GOMODCACHE",
        "GOCACHE",
    ] {
        assert!(ALLOWED_SHELL_ENVIRONMENT.contains(&key));
        let environment = BTreeMap::from([(key.to_string(), "/tmp/value".to_string())]);
        validate_shell_environment(&environment).unwrap();
    }
    for key in [
        "OPENCODE_GO_API_KEY",
        "OPENAI_API_KEY",
        "OPENAI_COMPATIBLE_API_KEY",
        "SPORE_ARBITRARY",
    ] {
        let environment = BTreeMap::from([(key.to_string(), "fake-secret".to_string())]);
        assert!(validate_shell_environment(&environment).is_err());
    }
    assert!(
        validate_shell_environment(&BTreeMap::from([("PATH".to_string(), "x".repeat(4097),)]))
            .is_err()
    );
    assert!(
        validate_shell_environment(&BTreeMap::from([(
            "PATH".to_string(),
            "bad\0value".to_string(),
        )]))
        .is_err()
    );
}

#[tokio::test]
async fn provider_keys_and_shell_startup_hooks_are_not_worker_settings() {
    let root = tempfile::tempdir().unwrap();
    for key in [
        "OPENAI_API_KEY",
        "OPENAI_COMPATIBLE_API_KEY",
        "ANTHROPIC_API_KEY",
        "LD_PRELOAD",
        "BASH_ENV",
        "HOME",
    ] {
        let mut profile = ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        };
        profile.environment.insert(key.into(), "fake-secret".into());
        assert!(
            select_backend("none")
                .unwrap()
                .create(profile)
                .await
                .is_err()
        );
    }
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
                command:
                    "test -z \"$OPENAI_API_KEY$ANTHROPIC_API_KEY$SSH_AUTH_SOCK\" && printf clean"
                        .into(),
                timeout_ms: 1000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.stdout, "clean");
}
