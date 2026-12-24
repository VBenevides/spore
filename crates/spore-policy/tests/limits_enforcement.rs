//! The two session limits reach the command that runs.
use spore_policy::limits::Limits;
use spore_policy::{ExecutionEnvironment, ExecutionProfile, Operation};
use tokio_util::sync::CancellationToken;

async fn environment(limits: Limits) -> std::sync::Arc<dyn ExecutionEnvironment> {
    let workspace = tempfile::tempdir().unwrap();
    let backend =
        spore_policy::select_backend_with_worker("none", std::env::current_exe().unwrap()).unwrap();
    let profile = ExecutionProfile {
        workspace: workspace.path().to_path_buf(),
        limits,
        ..Default::default()
    };
    // The workspace must outlive the environment, so leak the handle.
    std::mem::forget(workspace);
    backend.create(profile).await.unwrap()
}

async fn shell(
    environment: &dyn ExecutionEnvironment,
    command: &str,
) -> spore_policy::ExecutionOutput {
    environment
        .execute(
            Operation::Shell {
                command: command.into(),
                timeout_ms: 10_000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap()
}

/// Count the CPUs of a `Cpus_allowed_list` value such as `0` or `0-3,8`.
fn count_cpus(list: &str) -> u32 {
    list.trim()
        .split(',')
        .filter(|part| !part.is_empty())
        .map(|part| match part.split_once('-') {
            Some((start, end)) => {
                let start: u32 = start.parse().unwrap_or(0);
                let end: u32 = end.parse().unwrap_or(0);
                end.saturating_sub(start) + 1
            }
            None => 1,
        })
        .sum()
}

#[tokio::test]
async fn the_core_limit_reaches_the_command() {
    let environment = environment(Limits {
        cpu_cores: Some(1),
        memory_bytes: None,
    })
    .await;
    let output = shell(
        environment.as_ref(),
        "grep Cpus_allowed_list /proc/self/status",
    )
    .await;
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    let list = output
        .stdout
        .split_whitespace()
        .last()
        .unwrap_or_default()
        .to_owned();
    assert_eq!(count_cpus(&list), 1, "one core is allowed: {list}");
    environment.shutdown().await.unwrap();
}

#[tokio::test]
async fn without_a_limit_every_core_stays_available() {
    let environment = environment(Limits::default()).await;
    let output = shell(
        environment.as_ref(),
        "grep Cpus_allowed_list /proc/self/status",
    )
    .await;
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    let list = output
        .stdout
        .split_whitespace()
        .last()
        .unwrap_or_default()
        .to_owned();
    assert!(
        count_cpus(&list) > 1,
        "no limit keeps the host mask: {list}"
    );
    environment.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_memory_limit_stops_a_large_allocation() {
    let limits = Limits {
        cpu_cores: None,
        memory_bytes: Some(64 * 1024 * 1024),
    };
    // A host without a delegated cgroup refuses the command instead of
    // ignoring the limit, so both states have a defined result.
    if limits.prepare().is_err() {
        let environment = environment(limits).await;
        let refused = environment
            .execute(
                Operation::Shell {
                    command: "printf reached".into(),
                    timeout_ms: 5000,
                },
                CancellationToken::new(),
            )
            .await;
        let error = match refused {
            Ok(output) => panic!("a limit with no cgroup must be refused: {output:?}"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("memory limit"), "{error}");
        return;
    }
    let environment = environment(limits).await;
    let output = shell(
        environment.as_ref(),
        r#"x=$(head -c 200000000 /dev/zero | tr "\0" a); printf "%s" "${#x}""#,
    )
    .await;
    assert!(
        output.exit_code != 0 || !output.stdout.contains("200000000"),
        "a 200 MB allocation under a 64 MiB bound is stopped: {:?}",
        output.stdout
    );
    environment.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_command_inside_the_memory_bound_finishes() {
    let limits = Limits {
        cpu_cores: None,
        memory_bytes: Some(256 * 1024 * 1024),
    };
    if limits.prepare().is_err() {
        return;
    }
    let environment = environment(limits).await;
    let output = shell(environment.as_ref(), "printf ok").await;
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(output.stdout.trim(), "ok");
    // The command lands in a cgroup named after this feature.
    let cgroup = shell(environment.as_ref(), "cat /proc/self/cgroup").await;
    assert!(
        cgroup.stdout.contains("spore-"),
        "the command runs inside the limit cgroup: {}",
        cgroup.stdout
    );
    environment.shutdown().await.unwrap();
}
