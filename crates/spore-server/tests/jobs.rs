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
    // The server no longer pushes a completion. The job store is the record,
    // and the client reads it with a `jobs` request.
    let replay_sequence = json!(
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Ok(job) = jobs.status(&session, "build").await
                    && job.status == spore_protocol::JobStatus::Succeeded
                {
                    break job.sequence;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the job never reached a terminal state")
    );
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

#[tokio::test]
async fn job_cancel_command_stops_a_running_job() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let config = Config {
        workspace: work,
        state_dir: root.path().join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        mode: Mode::Act,
        ..Default::default()
    };
    let app = Application::open(config, std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let session = app.snapshot()["session"].as_str().unwrap().to_owned();
    let jobs = app.job_handle().unwrap();
    jobs.start(&session, "long", "sleep 30", 60_000)
        .await
        .unwrap();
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
    write
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":\"init\",\"method\":\"initialize\",\"params\":{\"version\":1}}\n",
        )
        .await
        .unwrap();
    loop {
        if next(&mut lines).await["id"] == "init" {
            break;
        }
    }
    let request = json!({
        "jsonrpc":"2.0",
        "id":"cancel",
        "method":"job_cancel",
        "params":{"session":session,"id":"long"}
    });
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let value = next(&mut lines).await;
        if value["id"] == "cancel" {
            assert!(value.get("error").is_none(), "{value}");
            assert_eq!(value["result"]["job"]["id"], "long");
            break;
        }
    }
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Ok(job) = jobs.status(&session, "long").await
                && job.status == spore_protocol::JobStatus::Cancelled
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the cancelled job stayed running");
    write.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn job_and_service_counters_receive_live_state_while_idle_or_in_a_turn() {
    async fn expect_counts(
        lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        session: &str,
        expected: (usize, usize),
    ) {
        loop {
            let frame = next(lines).await;
            let event = frame["params"]["event"].as_str().unwrap_or_default();
            assert_ne!(
                event, "job_completed",
                "live state must not announce completions: {frame}"
            );
            assert_ne!(
                event, "turn_finished",
                "state must update before the turn ends: {frame}"
            );
            if event != "jobs_state" {
                continue;
            }
            assert_eq!(frame["params"]["data"]["session_id"], session);
            let jobs = frame["params"]["data"]["jobs"].as_array().unwrap();
            let running = |kind| {
                jobs.iter()
                    .filter(|job| job["kind"] == kind && job["status"] == "running")
                    .count()
            };
            if (running("job"), running("service")) == expected {
                break;
            }
        }
    }

    for busy in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let script = root.path().join("script.json");
        let steps = vec![spore_models::scripted::Step {
            delay_ms: 30_000,
            reply: spore_models::Reply {
                text: "done".into(),
                ..Default::default()
            },
            ..Default::default()
        }];
        std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
        let app = Application::open(
            Config {
                workspace: work,
                state_dir: root.path().join("state"),
                backend: "none".into(),
                delegation_enabled: false,
                mode: Mode::Act,
                script: Some(script),
                ..Default::default()
            },
            std::env::current_exe().unwrap(),
            None,
        )
        .await
        .unwrap();
        let session = app.session_id().to_owned();
        let jobs = app.job_handle().unwrap();
        let (client, served) = tokio::io::duplex(65536);
        let (read, write) = tokio::io::split(served);
        let task = tokio::spawn(spore_server::serve(
            app,
            read,
            write,
            CancellationToken::new(),
        ));
        let (read, mut write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        write.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"init\",\"method\":\"initialize\",\"params\":{\"version\":1}}\n").await.unwrap();
        while next(&mut lines).await["id"] != "init" {}
        expect_counts(&mut lines, &session, (0, 0)).await;
        if busy {
            write.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"run\",\"method\":\"prompt\",\"params\":{\"text\":\"keep working\"}}\n").await.unwrap();
            loop {
                let frame = next(&mut lines).await;
                if frame["id"] == "run" {
                    assert_eq!(frame["result"]["accepted"], true, "{frame}");
                    break;
                }
            }
        }
        jobs.start(&session, "build", "sleep 60", 60_000)
            .await
            .unwrap();
        jobs.start_service(&session, "db", "sleep 60")
            .await
            .unwrap();
        expect_counts(&mut lines, &session, (1, 1)).await;
        jobs.cancel(&session, "build").await.unwrap();
        expect_counts(&mut lines, &session, (0, 1)).await;
        jobs.cancel(&session, "db").await.unwrap();
        expect_counts(&mut lines, &session, (0, 0)).await;
        write.shutdown().await.unwrap();
        task.await.unwrap().unwrap();
    }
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
