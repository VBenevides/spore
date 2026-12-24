//! SBX-02: the visible home sits at its real path, and `HOME` names that path.
use spore_policy::deny_paths::DenyPaths;
use spore_policy::{ExecutionBackend, ExecutionEnvironment, ExecutionProfile, Operation};
use tokio_util::sync::CancellationToken;

struct Fixture {
    _root: tempfile::TempDir,
    home: std::path::PathBuf,
    workspace: std::path::PathBuf,
    projects: std::path::PathBuf,
}

/// A home below the ignored build tree of the project, not below `/tmp`. The
/// sandbox builds `/tmp` itself and refuses a home that lies below it.
fn fixture() -> Fixture {
    let root = tempfile::Builder::new()
        .prefix("sbx02-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let home = root.path().join("user");
    let projects = home.join("Projects");
    let workspace = projects.join("app");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(home.join(".local/opt/tool/bin")).unwrap();
    std::fs::write(
        home.join(".local/opt/tool/bin/tool"),
        "#!/bin/sh\necho tool-ran\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            home.join(".local/opt/tool/bin/tool"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    std::fs::write(home.join("visible.txt"), "home file").unwrap();
    Fixture {
        _root: root,
        home,
        workspace,
        projects,
    }
}

fn backend() -> spore_policy::bubblewrap::BubblewrapBackend {
    spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into())
}

fn profile(fixture: &Fixture) -> ExecutionProfile {
    ExecutionProfile {
        workspace: fixture.workspace.clone(),
        writable_roots: vec![fixture.projects.clone()],
        read_only_home: true,
        deny_paths: DenyPaths::default(),
        deny_home: Some(fixture.home.clone()),
        ..Default::default()
    }
}

async fn create(profile: ExecutionProfile) -> std::sync::Arc<dyn ExecutionEnvironment> {
    match backend().create(profile).await {
        Ok(environment) => environment,
        Err(error) => panic!("Bubblewrap must work for this test: {error:?}"),
    }
}

async fn shell(environment: &dyn ExecutionEnvironment, command: &str) -> String {
    let output = environment
        .execute(
            Operation::Shell {
                command: command.into(),
                timeout_ms: 10_000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    format!("{}{}", output.stdout, output.stderr)
}

#[tokio::test]
async fn e1_home_is_the_real_path_and_a_tool_under_it_runs_by_that_path() {
    let fixture = fixture();
    let environment = create(profile(&fixture)).await;
    let home = fixture.home.display();
    let text = shell(
        environment.as_ref(),
        &format!("echo HOME=$HOME; ls ~/.local/opt; {home}/.local/opt/tool/bin/tool"),
    )
    .await;
    assert!(text.contains(&format!("HOME={home}\n")), "{text}");
    assert!(
        text.contains("tool"),
        "the read of ~/.local/opt works: {text}"
    );
    assert!(text.contains("tool-ran"), "the absolute path runs: {text}");
}

#[tokio::test]
async fn e2_the_workspace_below_the_home_is_writable_at_both_paths() {
    let fixture = fixture();
    let environment = create(profile(&fixture)).await;
    let workspace = fixture.workspace.display();
    let text = shell(
        environment.as_ref(),
        &format!("printf a > {workspace}/host.txt && printf b > /workspace/alias.txt && echo done"),
    )
    .await;
    assert!(text.contains("done"), "{text}");
    assert!(fixture.workspace.join("host.txt").is_file());
    assert!(fixture.workspace.join("alias.txt").is_file());
}

#[tokio::test]
async fn e3_a_writable_root_below_the_home_is_writable_at_its_host_path() {
    let fixture = fixture();
    let environment = create(profile(&fixture)).await;
    let projects = fixture.projects.display();
    let text = shell(
        environment.as_ref(),
        &format!("printf a > {projects}/root.txt && printf b > ~/Projects/tilde.txt && echo done"),
    )
    .await;
    assert!(text.contains("done"), "{text}");
    assert!(fixture.projects.join("root.txt").is_file());
    assert!(fixture.projects.join("tilde.txt").is_file());
}

#[tokio::test]
async fn e4_a_write_to_the_home_outside_every_writable_root_fails() {
    let fixture = fixture();
    let environment = create(profile(&fixture)).await;
    let home = fixture.home.display();
    let text = shell(
        environment.as_ref(),
        &format!(
            "printf x > {home}/stray.txt; echo first=$?; printf x > ~/other.txt; echo second=$?; mkdir {home}/newdir; echo third=$?"
        ),
    )
    .await;
    assert!(text.contains("first=1"), "{text}");
    assert!(text.contains("second=1"), "{text}");
    assert!(text.contains("third=1"), "{text}");
    assert!(
        text.contains("Read-only file system"),
        "the error names the cause: {text}"
    );
    assert!(!fixture.home.join("stray.txt").exists());
    assert!(!fixture.home.join("other.txt").exists());
}

/// Credential paths under the home, with a secret in each.
fn credentials(fixture: &Fixture) {
    for directory in [
        ".ssh",
        ".aws",
        ".azure",
        ".config/gh",
        ".spore/auth",
        ".kube",
    ] {
        std::fs::create_dir_all(fixture.home.join(directory)).unwrap();
        std::fs::write(fixture.home.join(directory).join("secret"), "SECRET-VALUE").unwrap();
    }
    for file in [".npmrc", ".netrc", ".git-credentials", ".pypirc"] {
        std::fs::write(fixture.home.join(file), "SECRET-VALUE").unwrap();
    }
    std::fs::write(fixture.home.join(".kube/config"), "SECRET-VALUE").unwrap();
}

fn read_credentials(home: &std::path::Path) -> String {
    let home = home.display();
    format!(
        "cat {home}/.ssh/secret {home}/.aws/secret {home}/.azure/secret {home}/.config/gh/secret {home}/.spore/auth/secret {home}/.kube/config {home}/.npmrc {home}/.netrc {home}/.git-credentials {home}/.pypirc 2>&1; echo end; python3 -c \"import os; open(os.path.join(os.path.expanduser('~'), '.ssh', 'secret')).read()\" 2>&1 | tail -1"
    )
}

/// E5, first layer: the built-in credential mask of the visible home hides each
/// path even when no deny rule is set.
#[tokio::test]
async fn e5_the_home_credential_mask_alone_hides_each_path_at_the_real_home() {
    let fixture = fixture();
    credentials(&fixture);
    let mut bare = profile(&fixture);
    bare.deny_paths = DenyPaths::empty();
    let environment = create(bare).await;
    let text = shell(environment.as_ref(), &read_credentials(&fixture.home)).await;
    assert!(
        !text.contains("SECRET-VALUE"),
        "a credential leaked: {text}"
    );
    let readable = shell(
        environment.as_ref(),
        &format!("cat {}/visible.txt", fixture.home.display()),
    )
    .await;
    assert!(
        readable.contains("home file"),
        "the mask is targeted: {readable}"
    );
}

/// E5, second layer: the default deny rules hide the same paths at the real home.
#[tokio::test]
async fn e5_the_default_deny_rules_hide_each_path_at_the_real_home() {
    let fixture = fixture();
    credentials(&fixture);
    let environment = create(profile(&fixture)).await;
    let text = shell(environment.as_ref(), &read_credentials(&fixture.home)).await;
    assert!(
        !text.contains("SECRET-VALUE"),
        "a credential leaked: {text}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn e6_a_home_behind_a_link_works_by_both_names() {
    let fixture = fixture();
    let link = fixture._root.path().join("home-link");
    std::os::unix::fs::symlink(&fixture.home, &link).unwrap();
    let mut linked = profile(&fixture);
    linked.deny_home = Some(link.clone());
    linked.workspace = link.join("Projects/app");
    linked.writable_roots = vec![link.join("Projects")];
    let environment = create(linked).await;
    let real = fixture.home.display();
    let name = link.display();
    let text = shell(
        environment.as_ref(),
        &format!(
            "echo HOME=$HOME; cat {real}/visible.txt; cat {name}/visible.txt; printf x > {name}/stray.txt 2>/dev/null; echo write=$?"
        ),
    )
    .await;
    assert_eq!(
        text.matches("home file").count(),
        2,
        "both names read: {text}"
    );
    assert!(
        text.contains("write=1"),
        "the link does not open a write: {text}"
    );
    assert!(!fixture.home.join("stray.txt").exists());
}

#[tokio::test]
async fn e7_e8_a_home_that_the_sandbox_cannot_mount_is_refused_with_a_named_error() {
    let fixture = fixture();
    for (home, needle) in [
        ("/", "non-root"),
        ("relative/home", "absolute"),
        ("/tmp/some-home", "below /tmp"),
        ("/output/home", "below /output"),
        ("/workspace/home", "below /workspace"),
        ("/usr/share", "below /usr"),
        ("/etc/skel", "below /etc"),
        ("/proc/self", "below /proc"),
        ("/dev/shm", "below /dev"),
    ] {
        let mut refused = profile(&fixture);
        refused.deny_home = Some(home.into());
        let error = match backend().create(refused).await {
            Ok(_) => panic!("{home} must be refused"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains(needle), "{home}: {error}");
    }
}

#[tokio::test]
async fn e9_without_the_visible_home_home_stays_the_private_output_home() {
    let fixture = fixture();
    let mut hidden = profile(&fixture);
    hidden.read_only_home = false;
    let environment = create(hidden).await;
    let text = shell(
        environment.as_ref(),
        "echo HOME=$HOME; ls ~/.local 2>&1; test -e /home/agent && echo agent-exists",
    )
    .await;
    assert!(text.contains("HOME=/output/home"), "{text}");
    assert!(
        !text.contains("tool"),
        "the host home is not visible: {text}"
    );
    assert!(
        !text.contains("agent-exists"),
        "no `/home/agent` is left: {text}"
    );
}

#[tokio::test]
async fn e11_a_toolchain_below_the_home_does_not_cause_a_duplicate_mount() {
    let fixture = fixture();
    // The home mount and a toolchain mount both name a path below the home.
    let environment = create(ExecutionProfile {
        read_only_roots: vec![fixture.home.join(".local/opt")],
        ..profile(&fixture)
    })
    .await;
    let text = shell(
        environment.as_ref(),
        &format!("{}/.local/opt/tool/bin/tool", fixture.home.display()),
    )
    .await;
    assert!(text.contains("tool-ran"), "{text}");
}

#[tokio::test]
async fn e12_the_tilde_and_the_absolute_path_name_the_same_file() {
    let fixture = fixture();
    let environment = create(profile(&fixture)).await;
    let home = fixture.home.display();
    let text = shell(
        environment.as_ref(),
        &format!("cat ~/visible.txt; cat {home}/visible.txt; test ~/visible.txt -ef {home}/visible.txt && echo same"),
    )
    .await;
    assert_eq!(text.matches("home file").count(), 2, "{text}");
    assert!(text.contains("same"), "{text}");
}

/// E7: with no `deny_home` and no `HOME`, the option is refused by name. The
/// check runs in a child process, so it does not change the variable for the
/// other tests of this file.
#[tokio::test]
async fn e7_an_unset_home_is_refused_with_a_named_error() {
    if std::env::var_os("SBX02_CHILD").is_some() {
        let workspace = tempfile::tempdir().unwrap();
        let error = match backend()
            .create(ExecutionProfile {
                workspace: workspace.keep(),
                read_only_home: true,
                deny_home: None,
                ..Default::default()
            })
            .await
        {
            Ok(_) => panic!("an unset HOME must be refused"),
            Err(error) => error.to_string(),
        };
        println!("CHILD-ERROR: {error}");
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "e7_an_unset_home_is_refused_with_a_named_error",
            "--nocapture",
        ])
        .env_remove("HOME")
        .env("SBX02_CHILD", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("CHILD-ERROR: "), "{text}");
    assert!(text.contains("HOME is not set"), "{text}");
}
