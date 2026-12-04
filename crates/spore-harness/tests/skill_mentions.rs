use spore_agent::AgentEvent;
use spore_harness::{application::Application, config::Config};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn one_prompt_injects_multiple_skill_bodies_and_emits_sections() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    for (name, body) in [("alpha", "ALPHA BODY"), ("beta", "BETA BODY")] {
        let path = workspace.join("skills").join(name).join("SKILL.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            format!("---\nname: {name}\ndescription: {name} skill\n---\n{body}"),
        )
        .unwrap();
    }
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        serde_json::json!([{"reply":{
            "text":"done",
            "tool_calls":[],
            "usage":{"input_tokens":1,"output_tokens":1,"cache_read_tokens":0,"cache_write_tokens":0},
            "stop_reason":"stop"
        }}, {"reply":{
            "text":"done again",
            "tool_calls":[],
            "usage":{"input_tokens":1,"output_tokens":1,"cache_read_tokens":0,"cache_write_tokens":0},
            "stop_reason":"stop"
        }}])
        .to_string(),
    )
    .unwrap();
    let mut app = Application::open(
        Config {
            workspace,
            state_dir: root.path().join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            script: Some(script),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    app.prompt(
        "Fix the bug /skill:alpha /skill:beta",
        tx,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let mut skills = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::Skill { name, content } = event {
            skills.push((name, content));
        }
    }
    assert_eq!(skills.len(), 2, "{skills:?}");
    assert_eq!(skills[0].0, "alpha");
    assert!(skills[0].1.contains("ALPHA BODY"));
    assert_eq!(skills[1].0, "beta");
    assert!(skills[1].1.contains("BETA BODY"));

    let snapshot = app.snapshot();
    let user = snapshot["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap();
    let text = user["text"].as_str().unwrap();
    assert!(text.contains("Fix the bug"));
    assert!(text.contains("/skill:alpha"));
    assert!(text.contains("/skill:beta"));
    let snapshot_skills = user["skills"].as_array().unwrap();
    assert_eq!(snapshot_skills.len(), 2);
    assert_eq!(snapshot_skills[0]["name"], "alpha");
    assert!(
        snapshot_skills[0]["text"]
            .as_str()
            .unwrap()
            .contains("ALPHA BODY")
    );
    assert_eq!(snapshot_skills[1]["name"], "beta");
    assert!(
        snapshot_skills[1]["text"]
            .as_str()
            .unwrap()
            .contains("BETA BODY")
    );
    app.prompt(
        "/skill:alpha /skill:beta",
        mpsc::channel(64).0,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let snapshot = app.snapshot();
    let users: Vec<_> = snapshot["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "user")
        .collect();
    assert_eq!(users.len(), 2);
    let repeated = users[1]["text"].as_str().unwrap();
    assert!(repeated.contains("Use /skill:alpha"));
    assert!(repeated.contains("Use /skill:beta"));
    assert!(!repeated.contains("ALPHA BODY"));
    assert!(!repeated.contains("BETA BODY"));
    app.shutdown().await.unwrap();
}
