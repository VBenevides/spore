use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config, secrets::REPLACEMENT};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn exec_and_saved_job_output_are_redacted_before_protocol_egress() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let value = "egress-private-value";
    let dotenv = format!("API_KEY={value}\n");
    std::fs::write(work.join(".env"), &dotenv).unwrap();
    let command = format!(
        "printf '%s\\n' '{value}' 'eulav-etavirp-sserge' 'ZWdyZXNzLXByaXZhdGUtdmFsdWU=' 'e g r e s s - p r i v a t e - v a l u e'; printf '%s' '{value}' >&2"
    );
    let app = Application::open(
        Config {
            workspace: work.clone(),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            approval_policy: Some(spore_policy::approval_policy::Mode::Off),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap();
    let session = app.session_id().to_owned();
    let jobs = app.job_handle().unwrap();
    jobs.start(&session, "secret-output", &command, 5000)
        .await
        .unwrap();
    jobs.wait(&session, "secret-output", 5000, CancellationToken::new())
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
    for request in [
        json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{"version":1}}),
        json!({"jsonrpc":"2.0","id":"job-output","method":"job_output","params":{"session":session,"id":"secret-output"}}),
        json!({"jsonrpc":"2.0","id":"exec","method":"exec","params":{"command":command}}),
    ] {
        write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        loop {
            let frame = next(&mut lines).await;
            let text = frame.to_string();
            for secret in [
                value,
                "eulav-etavirp-sserge",
                "ZWdyZXNzLXByaXZhdGUtdmFsdWU=",
                "e g r e s s - p r i v a t e - v a l u e",
            ] {
                assert!(!text.contains(secret), "raw secret in protocol output");
            }
            if frame["id"] == request["id"] {
                assert!(frame.get("error").is_none(), "{frame}");
                if frame["id"] == "job-output" {
                    assert!(text.contains(REPLACEMENT));
                }
                break;
            }
        }
    }
    loop {
        let frame = next(&mut lines).await;
        assert!(!frame.to_string().contains(value));
        if frame["params"]["event"] == "exec_finished" {
            let output = frame["params"]["data"]["output"].as_str().unwrap();
            assert!(output.contains(REPLACEMENT), "{output}");
            assert!(!output.contains("eulav-etavirp-sserge"));
            assert!(!output.contains("ZWdyZXNzLXByaXZhdGUtdmFsdWU="));
            break;
        }
    }
    write
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":\"stop\",\"method\":\"shutdown\",\"params\":null}\n",
        )
        .await
        .unwrap();
    drop(write);
    while lines.next_line().await.unwrap().is_some() {}
    task.await.unwrap().unwrap();
    assert_eq!(std::fs::read_to_string(work.join(".env")).unwrap(), dotenv);
}

#[tokio::test]
async fn a_failed_scan_keeps_output_and_the_server_running() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join(".env"), "API_KEY='unclosed").unwrap();
    let app = Application::open(
        Config {
            workspace: work.clone(),
            state_dir: root.path().join("state"),
            backend: "none".into(),
            approval_policy: Some(spore_policy::approval_policy::Mode::Off),
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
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
    let init = json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{"version":1}});
    write
        .write_all(format!("{init}\n").as_bytes())
        .await
        .unwrap();
    while next(&mut lines).await["id"] != "init" {}
    for (id, repaired) in [("broken", false), ("repaired", true)] {
        if repaired {
            std::fs::write(work.join(".env"), "API_KEY=repaired-private-value\n").unwrap();
        }
        let exec = json!({"jsonrpc":"2.0","id":id,"method":"exec","params":{"command":"echo visible repaired-private-value"}});
        write
            .write_all(format!("{exec}\n").as_bytes())
            .await
            .unwrap();
        let output = loop {
            let frame = next(&mut lines).await;
            if frame["params"]["event"] == "exec_finished" {
                break frame["params"]["data"]["output"]
                    .as_str()
                    .unwrap()
                    .to_owned();
            }
        };
        if repaired {
            assert!(output.contains("visible"), "{output}");
            assert!(output.contains(REPLACEMENT), "{output}");
        } else {
            assert!(
                output.contains("visible repaired-private-value"),
                "{output}"
            );
        }
    }
    write
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":\"stop\",\"method\":\"shutdown\",\"params\":null}\n",
        )
        .await
        .unwrap();
    drop(write);
    while lines.next_line().await.unwrap().is_some() {}
    task.await.unwrap().unwrap();
}

async fn next(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
) -> Value {
    serde_json::from_str(
        &tokio::time::timeout(std::time::Duration::from_secs(8), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
    )
    .unwrap()
}
