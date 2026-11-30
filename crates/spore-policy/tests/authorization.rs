use spore_policy::{Mode, ToolPolicy};
use tokio_util::sync::CancellationToken;

#[test]
fn ask_denies_mutation_and_names_are_exact() {
    let policy = ToolPolicy::new(Mode::Ask, ["read", "write", "bash"]);
    let cancel = CancellationToken::new();
    assert!(policy.authorize("read", true, &cancel).is_ok());
    assert!(policy.authorize("write", false, &cancel).is_err());
    assert!(policy.authorize("bash", false, &cancel).is_err());
    assert!(policy.authorize("read_extra", true, &cancel).is_err());
    assert!(policy.authorize("disabled", true, &cancel).is_err());
    cancel.cancel();
    assert!(policy.authorize("read", true, &cancel).is_err());
}

#[test]
fn act_does_not_mean_all_tools_are_enabled() {
    let policy = ToolPolicy::new(Mode::Act, ["write"]);
    assert!(
        policy
            .authorize("write", false, &CancellationToken::new())
            .is_ok()
    );
    assert!(
        policy
            .authorize("bash", false, &CancellationToken::new())
            .is_err()
    );
}
