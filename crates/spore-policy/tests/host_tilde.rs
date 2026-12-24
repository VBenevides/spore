use spore_policy::{ExecutionProfile, Operation, select_backend};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn foreground_and_managed_shell_expand_user_tilde_without_replacing_private_home() {
    let root = tempfile::tempdir().unwrap();
    let private_home = root.path().join("private-home");
    let user_home = std::env::var("HOME").expect("test requires launching HOME");
    for inherit_environment in [false, true] {
        let environment = select_backend("none")
            .unwrap()
            .create(ExecutionProfile {
                workspace: root.path().into(),
                home: Some(private_home.clone()),
                inherit_environment,
                ..Default::default()
            })
            .await
            .unwrap();
        for managed in [false, true] {
            let command = "printf '%s\\n' ~ ~/repo \"$HOME\" '~'".to_owned();
            let operation = if managed {
                Operation::ManagedShell {
                    command,
                    timeout_ms: 1000,
                    live: None,
                }
            } else {
                Operation::Shell {
                    command,
                    timeout_ms: 1000,
                }
            };
            let output = environment
                .execute(operation, CancellationToken::new())
                .await
                .unwrap();
            assert_eq!(output.exit_code, 0, "{}", output.stderr);
            assert_eq!(
                output.stdout,
                format!(
                    "{user_home}\n{user_home}/repo\n{}\n~\n",
                    private_home.display()
                )
            );
        }
    }
}
