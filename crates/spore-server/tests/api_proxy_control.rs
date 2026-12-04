use serde_json::json;
use spore_harness::{config::Config, settings_store::Store};
use spore_models::http::Kind;
use spore_protocol::api_proxy::{self, Action, parse};
use spore_server::api_proxy::control::Control;

#[test]
fn command_arguments_validate_all_settings() {
    for action in ["enable", "disable", "status", "log"] {
        assert!(parse(&[action]).is_ok());
    }
    assert_eq!(parse(&[]).unwrap(), Action::Status);
    let action = parse(&[
        "set",
        "port=9001",
        "provider-model=codex/gpt-5.4",
        "compatibility=both",
    ])
    .unwrap();
    let Action::Set { changes } = action else {
        panic!()
    };
    assert_eq!(changes.len(), 3);
    assert_eq!(changes["api_proxy.provider_model"], "codex/gpt-5.4");
    assert_eq!(changes["api_proxy.compatibility"], "both");
    for words in [
        vec!["set"],
        vec!["status", "extra"],
        vec!["set", "port=0"],
        vec!["set", "port=65536"],
        vec!["set", "port=1", "port=2"],
        vec!["set", "model=x"],
        vec!["set", "compatibility=grpc"],
    ] {
        assert!(parse(&words).is_err(), "{words:?}");
    }
}

#[tokio::test]
async fn lifecycle_repeated_calls_busy_port_persistence_and_edit_refusal() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = Config {
        state_dir: root.path().into(),
        provider: Some(Kind::OpenAi),
        model: Some("gpt-4.1".into()),
        ..Default::default()
    };
    let store = Store::new(root.path().join("settings.json"));
    let mut control = Control::new(&config);
    let busy = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = busy.local_addr().unwrap().port();
    let action = parse(&["set", &format!("port={port}")]).unwrap();
    control
        .execute(action, &mut config, &store, 0)
        .await
        .unwrap();
    assert_eq!(config.api_proxy.port, port);
    assert_eq!(
        Config::load(&root.path().join("config.yml"))
            .unwrap()
            .api_proxy
            .port,
        port
    );
    let error = control
        .execute(Action::Enable, &mut config, &store, 1)
        .await
        .unwrap_err();
    assert!(error.contains("in use"), "{error}");
    assert!(!control.enabled());
    drop(busy);
    let status = control
        .execute(Action::Enable, &mut config, &store, 1)
        .await
        .unwrap();
    assert_eq!(status["enabled"], true);
    assert_eq!(status["port"], port);
    assert_eq!(status["active_configuration"]["port"], port);
    control
        .execute(Action::Enable, &mut config, &store, 1)
        .await
        .unwrap();
    assert!(
        control
            .execute(
                parse(&["set", "port=9002"]).unwrap(),
                &mut config,
                &store,
                1
            )
            .await
            .unwrap_err()
            .contains("Disable")
    );
    control
        .execute(Action::Disable, &mut config, &store, 1)
        .await
        .unwrap();
    control
        .execute(Action::Disable, &mut config, &store, 1)
        .await
        .unwrap();
    let status = control
        .execute(Action::Status, &mut config, &store, 1)
        .await
        .unwrap();
    assert_eq!(status["enabled"], false);
    assert_eq!(status["active_configuration"], json!(null));
    assert!(
        tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn settings_snapshot_shows_active_values_and_locks_edits_while_enabled() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = Config {
        state_dir: root.path().into(),
        provider: Some(Kind::OpenAi),
        model: Some("gpt-4.1".into()),
        ..Default::default()
    };
    let store = Store::new(root.path().join("settings.json"));
    let mut control = Control::new(&config);
    let free = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    control
        .execute(
            parse(&["set", &format!("port={port}")]).unwrap(),
            &mut config,
            &store,
            0,
        )
        .await
        .unwrap();
    let mut snapshot = store.snapshot(&config).unwrap();
    control.annotate(&mut snapshot);
    let entry = snapshot
        .entries
        .iter()
        .find(|e| e.key == "api_proxy.port")
        .unwrap();
    assert!(entry.restriction.is_none());
    assert!(entry.source.contains("disabled"));
    control
        .execute(Action::Enable, &mut config, &store, 1)
        .await
        .unwrap();
    // A saved value that differs from the running listener must stay visible.
    let revision = store.snapshot(&config).unwrap().revision;
    let update = spore_protocol::settings::Update {
        revision,
        changes: [("api_proxy.compatibility".to_string(), json!("anthropic"))].into(),
    };
    store.apply(&update).unwrap();
    let mut snapshot = store.snapshot(&config).unwrap();
    control.annotate(&mut snapshot);
    let port_entry = snapshot
        .entries
        .iter()
        .find(|e| e.key == "api_proxy.port")
        .unwrap();
    assert_eq!(port_entry.value, json!(port));
    assert!(
        port_entry
            .restriction
            .as_deref()
            .unwrap()
            .contains("Disable")
    );
    let messages = snapshot
        .entries
        .iter()
        .find(|e| e.key == "api_proxy.compatibility")
        .unwrap();
    assert_eq!(
        messages.value,
        json!("auto"),
        "the listener keeps its active compatibility"
    );
    assert!(messages.source.contains("saved value differs"));
    control
        .execute(Action::Disable, &mut config, &store, 1)
        .await
        .unwrap();
}

#[test]
fn the_listener_limit_follows_the_saved_configuration() {
    let mut config = Config::default();
    config.api_proxy.max_body_bytes = 2 * 1024 * 1024;
    assert_eq!(
        spore_server::api_proxy::Limits::from_config(&config.api_proxy).body_bytes,
        2 * 1024 * 1024
    );
    config.api_proxy.max_body_bytes = api_proxy::MAX_BODY_BYTES;
    assert_eq!(
        spore_server::api_proxy::Limits::from_config(&config.api_proxy).body_bytes as u64,
        api_proxy::MAX_BODY_BYTES
    );
}
