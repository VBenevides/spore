use serde_json::{Value, json};
use spore_harness::{config::Config, settings_store::Store};
use spore_models::http::Kind;
use spore_protocol::api_proxy::Action;
use spore_server::api_proxy::control::Control;

fn config(state: &std::path::Path) -> Config {
    Config {
        state_dir: state.into(),
        provider: Some(Kind::OpenAi),
        model: Some("gpt-4.1".into()),
        ..Default::default()
    }
}
async fn free_port() -> u16 {
    tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[tokio::test]
async fn shared_child() {
    let Some(state) = std::env::var_os("SPORE_PROXY_TEST_STATE") else {
        return;
    };
    let mut config = config(std::path::Path::new(&state));
    config.api_proxy.port = free_port().await;
    let mut observer = Control::new(&config);
    let store = Store::new(config.state_dir.join("settings.json"));
    let report = observer
        .execute(Action::Enable, &mut config, &store, 0)
        .await
        .unwrap();
    assert_eq!(report["enabled"], true);
    assert_ne!(report["port"], json!(config.api_proxy.port));
    assert_eq!(
        report["active_configuration"]["provider_model"],
        "openai/gpt-4.1"
    );
    assert_eq!(report["logs"].as_array().unwrap().len(), 30);
    let report = observer
        .execute(Action::Log, &mut config, &store, 0)
        .await
        .unwrap();
    assert_eq!(report["view"], "logs");
    assert_eq!(report["logs"].as_array().unwrap().len(), 30);
    observer
        .execute(Action::Disable, &mut config, &store, 0)
        .await
        .unwrap();
    assert!(!observer.enabled());
}

#[tokio::test]
async fn one_owner_across_processes_pinned_route_and_bounded_private_logs() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = config(root.path());
    config.api_proxy.port = free_port().await;
    let store = Store::new(root.path().join("settings.json"));
    let mut owner = Control::new(&config);
    owner
        .execute(Action::Enable, &mut config, &store, 0)
        .await
        .unwrap();
    config.model = Some("other-model".into());
    config.provider = Some(Kind::Anthropic);
    let key = std::fs::read_to_string(root.path().join("auth/api-proxy.key")).unwrap();
    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{}", config.api_proxy.port);
    for _ in 0..31 {
        let reply: Value = client
            .get(format!("{url}/v1/models"))
            .bearer_auth(&key)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(reply["data"][0]["id"], "gpt-4.1");
    }
    let rejected = client
        .get(format!("{url}/secret-path?secret-token=yes"))
        .header("authorization", "Bearer secret-credential")
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status().as_u16(), 401);
    rejected.bytes().await.unwrap();
    let report = owner.status(&config);
    assert_eq!(report["logs"].as_array().unwrap().len(), 30);
    let last = report["logs"].as_array().unwrap().last().unwrap();
    assert_eq!(last["status"], 401);
    assert_eq!(last["error"], "A proxy API key is required");
    assert!(!report.to_string().contains("secret-"));
    assert!(!report.to_string().contains(&key));
    let child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "shared_child", "--nocapture"])
        .env("SPORE_PROXY_TEST_STATE", root.path())
        .output()
        .await
        .unwrap();
    assert!(
        child.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(!owner.enabled());
    owner.stop().await;
    // A stopped owner's old report must not be mistaken for a live listener.
    assert_eq!(owner.status(&config)["enabled"], false);
    let mut next = Control::new(&config);
    next.execute(Action::Enable, &mut config, &store, 0)
        .await
        .unwrap();
    assert!(next.enabled());
    next.stop().await;
}
