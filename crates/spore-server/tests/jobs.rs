use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use spore_policy::Mode;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn completion_events_are_durable_private_and_not_repeated_after_reconnect() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(&script, "[]").unwrap();
    let config = Config {
        workspace: work.clone(),
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        mode: Mode::Act,
        script: Some(script),
        ..Default::default()
    };
    let app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let session = app.snapshot()["session"].as_str().unwrap().to_owned();
    let jobs = app.job_handle().unwrap();
    // The first application owns the session until this server exits.
    let (client, server) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(server);
    let task = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    write.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"init\",\"method\":\"initialize\",\"params\":{\"version\":1}}\n").await.unwrap();
    loop {
        let value = next(&mut lines).await;
        if value["id"] == "init" {
            break;
        }
    }
    jobs.start(
        &session,
        "build",
        "printf x >> count; printf private-output",
        1000,
    )
    .await
    .unwrap();
    let replay_sequence = loop {
        let value = next(&mut lines).await;
        if value["params"]["event"] == "job_completed" {
            assert!(!value.to_string().contains("private-output"));
            assert_eq!(value["params"]["data"]["job"]["status"], "succeeded");
            let record: Value = serde_json::from_slice(
                &std::fs::read(
                    config
                        .state_dir
                        .join("jobs")
                        .join(&session)
                        .join("build.json"),
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(record["status"], "succeeded");
            break value["params"]["data"]["job"]["sequence"].clone();
        }
    };
    let request = json!({"jsonrpc":"2.0","id":"jobs","method":"jobs","params":{"session":session}});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let value = next(&mut lines).await;
        if value["id"] == "jobs" {
            assert_eq!(value["result"]["jobs"][0]["id"], "build");
            break;
        }
    }
    write.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
    drop(jobs);

    let resumed = Application::open(config, std::env::current_exe().unwrap(), Some(&session))
        .await
        .unwrap();
    let (client, server) = tokio::io::duplex(65536);
    let (read, write) = tokio::io::split(server);
    let task = tokio::spawn(spore_server::serve(
        resumed,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    write.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"init\",\"method\":\"initialize\",\"params\":{\"version\":1}}\n").await.unwrap();
    loop {
        let value = next(&mut lines).await;
        // The first connection already announced this job, so it stays quiet.
        assert_ne!(value["params"]["event"], "job_completed", "{value}");
        if value["params"]["event"] == "jobs_state" {
            assert_eq!(
                value["params"]["data"]["jobs"][0]["sequence"],
                replay_sequence
            );
            break;
        }
    }
    assert_eq!(std::fs::read_to_string(work.join("count")).unwrap(), "x");
    let request =
        json!({"jsonrpc":"2.0","id":"stale","method":"jobs","params":{"session":"other"}});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let value = next(&mut lines).await;
        if value["id"] == "stale" {
            assert!(value.get("error").is_some());
            break;
        }
    }
    write.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}

async fn next(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
) -> Value {
    let line = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}
