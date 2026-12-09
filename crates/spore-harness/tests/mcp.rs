use serde_json::json;
use sha2::{Digest, Sha256};
use spore_agent::Tool;
use spore_harness::{config::Config, mcp::Mcp, project_trust::Approval};
use spore_policy::{ExecutionProfile, Mode, select_backend};
use tokio_util::sync::CancellationToken;
fn approval(root: &std::path::Path, configuration: &str, text: &str) -> Approval {
    Approval {
        project_root: root.canonicalize().unwrap(),
        configuration: configuration.into(),
        sha256: format!("{:x}", Sha256::digest(text.as_bytes())),
    }
}

#[tokio::test]
async fn http_transport_requires_egress_exact_trust_and_public_endpoint() {
    let root = tempfile::tempdir().unwrap();
    let text = json!({"mcp_http":{
        "private":{"url":"https://127.0.0.1/mcp"},
        "local":{"url":"https://localhost/mcp"},
        "plain":{"url":"http://example.com/mcp"},
        "query":{"url":"https://example.com/mcp?token=secret"},
        "fragment":{"url":"https://example.com/mcp#section"}
    }})
    .to_string();
    std::fs::write(root.path().join("http.json"), &text).unwrap();
    let mut config = Config {
        workspace: root.path().into(),
        mode: Mode::Act,
        tools: vec!["mcp".into()],
        web_network: false,
        ..Default::default()
    };
    config.validate().unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let request =
        |server: &str| json!({"configuration":"http.json","server":server,"transport":"http"});
    let error = Mcp::new(config.clone())
        .execute(
            request("private"),
            environment.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("egress is disabled"));
    config.web_network = true;
    let error = Mcp::new(config.clone())
        .execute(
            request("private"),
            environment.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not approved"));
    config
        .project_trust
        .push(approval(root.path(), "http.json", &text));
    for (server, message) in [
        ("private", "private or reserved"),
        ("local", "local hostname"),
        ("plain", "public HTTPS"),
        ("query", "query or fragment"),
        ("fragment", "query or fragment"),
    ] {
        let error = Mcp::new(config.clone())
            .execute(
                request(server),
                environment.as_ref(),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains(message), "{server}: {error}");
    }
    std::fs::write(root.path().join("http.json"), b"{}").unwrap();
    let error = Mcp::new(config.clone())
        .execute(
            request("private"),
            environment.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not approved"));
    environment.shutdown().await.unwrap();
}

#[tokio::test]
async fn reviewed_stdio_host_requires_list_and_separate_call_policy() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("fixture.py"),
        include_str!("../../../tests/fixtures/mcp_server.py"),
    )
    .unwrap();
    let text = json!({"mcp":{"fixture":{"program":"/usr/bin/python3","arguments":["fixture.py"]}}})
        .to_string();
    std::fs::write(root.path().join("commands.json"), &text).unwrap();
    let mut config = Config {
        workspace: root.path().into(),
        mode: Mode::Act,
        tools: vec!["mcp".into(), "mcp__fixture__touch".into()],
        ..Default::default()
    };
    config.project_trust.push(Approval {
        project_root: root.path().canonicalize().unwrap(),
        configuration: "commands.json".into(),
        sha256: format!("{:x}", Sha256::digest(text.as_bytes())),
    });
    config.validate().unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let call =
        json!({"configuration":"commands.json","server":"fixture","tool":"touch","arguments":{}});
    let list = json!({"configuration":"commands.json","server":"fixture"});
    let cancel = CancellationToken::new();
    let host = Mcp::new(config.clone());
    assert!(
        host.execute(call.clone(), environment.as_ref(), cancel.clone())
            .await
            .is_err()
    );
    assert!(
        host.execute(list.clone(), environment.as_ref(), cancel.clone())
            .await
            .unwrap()
            .contains("inputSchema")
    );
    assert!(
        host.execute(call.clone(), environment.as_ref(), cancel.clone())
            .await
            .unwrap()
            .contains("exit_code=0")
    );
    host.reset_session();
    assert!(
        host.execute(call.clone(), environment.as_ref(), cancel.clone())
            .await
            .is_err()
    );
    config.tools.retain(|name| name == "mcp");
    let restricted = Mcp::new(config.clone());
    restricted
        .execute(list.clone(), environment.as_ref(), cancel.clone())
        .await
        .unwrap();
    assert!(
        restricted
            .execute(call.clone(), environment.as_ref(), cancel.clone())
            .await
            .is_err()
    );
    config.mode = Mode::Ask;
    assert!(
        Mcp::new(config.clone())
            .execute(list.clone(), environment.as_ref(), cancel.clone())
            .await
            .is_err()
    );
    config.mode = Mode::Act;
    config.project_trust.clear();
    assert!(
        Mcp::new(config)
            .execute(list, environment.as_ref(), cancel)
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("effects")).unwrap(),
        "one\n"
    );
    environment.shutdown().await.unwrap();
}

#[tokio::test]
async fn reviewed_stdio_host_reads_bounded_resources_and_prompts() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("fixture.py"),
        include_str!("../../../tests/fixtures/mcp_server.py"),
    )
    .unwrap();
    let server = |mode: Option<&str>| {
        let mut arguments = vec!["fixture.py"];
        if let Some(mode) = mode {
            arguments.push(mode);
        }
        json!({"program":"/usr/bin/python3","arguments":arguments})
    };
    let text = json!({"mcp":{
        "fixture":server(None),
        "blob":server(Some("resource-blob")),
        "resource_injection":server(Some("resource-injection")),
        "prompt_injection":server(Some("prompt-injection")),
        "resource_oversized":server(Some("resource-oversized")),
        "resource_invalid":server(Some("resource-invalid-json")),
        "resource_bad_uri":server(Some("resource-bad-uri")),
        "many_resources":server(Some("many-resources")),
        "prompt_many":server(Some("prompt-many-messages")),
        "prompt_big":server(Some("prompt-oversized-message")),
        "prompt_total":server(Some("prompt-oversized-total")),
        "prompt_invalid":server(Some("prompt-invalid-json")),
        "many_prompts":server(Some("many-prompts")),
        "prompt_bad_name":server(Some("prompt-bad-name")),
        "no_resources":server(Some("no-resources")),
        "no_prompts":server(Some("no-prompts")),
    }})
    .to_string();
    std::fs::write(root.path().join("commands.json"), &text).unwrap();
    let mut config = Config {
        workspace: root.path().into(),
        mode: Mode::Act,
        tools: vec!["mcp".into()],
        ..Default::default()
    };
    config
        .project_trust
        .push(approval(root.path(), "commands.json", &text));
    config.validate().unwrap();
    let environment = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let host = std::sync::Arc::new(Mcp::new(config));
    let execute = |server: &str, action: &str, extra: serde_json::Value| {
        let mut request = json!({
            "configuration":"commands.json",
            "server":server,
            "action":action,
        });
        if let (Some(request), Some(extra)) = (request.as_object_mut(), extra.as_object()) {
            request.extend(extra.clone());
        }
        let cancel = CancellationToken::new();
        let host = host.clone();
        let environment = &environment;
        async move { host.execute(request, environment.as_ref(), cancel).await }
    };

    let resources = execute("fixture", "resources", json!({})).await.unwrap();
    assert!(resources.contains("fixture://resource/one"));
    assert!(!resources.contains(&root.path().display().to_string()));
    let text_resource = execute(
        "fixture",
        "read_resource",
        json!({"uri":"fixture://resource/one"}),
    )
    .await
    .unwrap();
    assert!(text_resource.contains("fixture resource text"));
    let file_resource = execute(
        "fixture",
        "read_resource",
        json!({"uri":"file:///virtual/fixture.txt"}),
    )
    .await
    .unwrap();
    assert!(file_resource.contains("file:///virtual/fixture.txt"));
    let blob = execute(
        "blob",
        "read_resource",
        json!({"uri":"fixture://resource/one"}),
    )
    .await
    .unwrap();
    assert!(blob.contains("blob omitted"));
    assert!(!blob.contains("c2VjcmV0"));
    assert!(!blob.contains("secret-bytes"));
    let prompts = execute("fixture", "prompts", json!({})).await.unwrap();
    assert!(prompts.contains("\"review\""));
    assert!(prompts.contains("\"path\""));
    let prompt = execute(
        "fixture",
        "get_prompt",
        json!({"prompt":"review","arguments":{"path":"README.md","focus":"tests"}}),
    )
    .await
    .unwrap();
    assert!(prompt.contains("README.md"));
    assert!(prompt.contains("tests"));

    let injected = execute(
        "resource_injection",
        "read_resource",
        json!({"uri":"fixture://resource/one"}),
    )
    .await
    .unwrap();
    assert!(!injected.contains('\u{1b}'));
    assert!(!injected.contains('\0'));
    assert_eq!(injected.lines().count(), 2, "{injected}");
    assert!(
        injected
            .lines()
            .next()
            .unwrap()
            .starts_with("MCP result. exit_code=0. action=read_resource.")
    );
    assert!(injected.lines().nth(1).unwrap().starts_with('{'));
    let prompt_injected = execute(
        "prompt_injection",
        "get_prompt",
        json!({"prompt":"review","arguments":{}}),
    )
    .await
    .unwrap();
    assert!(!prompt_injected.contains('\u{1b}'));
    assert!(!prompt_injected.contains('\0'));
    assert_eq!(prompt_injected.lines().count(), 2, "{prompt_injected}");

    for (server, action, extra, message) in [
        (
            "resource_oversized",
            "read_resource",
            json!({"uri":"fixture://resource/one"}),
            "256 KiB",
        ),
        ("many_resources", "resources", json!({}), "200"),
        (
            "resource_bad_uri",
            "resources",
            json!({}),
            "invalid MCP resource URI",
        ),
        (
            "resource_invalid",
            "read_resource",
            json!({"uri":"fixture://resource/one"}),
            "invalid MCP",
        ),
        ("many_prompts", "prompts", json!({}), "200"),
        (
            "prompt_bad_name",
            "prompts",
            json!({}),
            "invalid MCP prompt name",
        ),
        (
            "prompt_many",
            "get_prompt",
            json!({"prompt":"review"}),
            "16 messages",
        ),
        (
            "prompt_big",
            "get_prompt",
            json!({"prompt":"review"}),
            "32 KiB",
        ),
        (
            "prompt_total",
            "get_prompt",
            json!({"prompt":"review"}),
            "64 KiB",
        ),
        (
            "prompt_invalid",
            "get_prompt",
            json!({"prompt":"review"}),
            "invalid MCP",
        ),
        ("no_resources", "resources", json!({}), "capability"),
        ("no_prompts", "prompts", json!({}), "capability"),
    ] {
        let error = execute(server, action, extra).await.unwrap_err();
        assert!(error.to_string().contains(message), "{server}: {error}");
    }

    for (extra, message) in [
        (json!({"uri":"http://127.0.0.1/private"}), "private"),
        (
            json!({"uri":"https://user:secret@example.com/resource"}),
            "credentials",
        ),
        (json!({"uri":"fixture://resource/one#fragment"}), "fragment"),
        (json!({"uri":"fixture://resource/\n"}), "invalid bounded"),
        (json!({}), "invalid bounded"),
    ] {
        let error = execute("fixture", "read_resource", extra)
            .await
            .unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
    }
    let argument_error = || {
        let arguments = (0..65)
            .map(|index| (format!("argument{index}"), json!("value")))
            .collect::<serde_json::Map<_, _>>();
        json!({"prompt":"review","arguments":arguments})
    };
    let error = execute("fixture", "get_prompt", argument_error())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("limit"), "{error}");
    let error = execute("fixture", "call", json!({})).await.unwrap_err();
    assert!(error.to_string().contains("requires a tool"), "{error}");
    let error = execute("fixture", "resources", json!({"tool":"touch"}))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("does not accept call fields"),
        "{error}"
    );
    let error = execute("fixture", "unknown", json!({})).await.unwrap_err();
    assert!(error.to_string().contains("unknown variant"), "{error}");
    environment.shutdown().await.unwrap();
}
