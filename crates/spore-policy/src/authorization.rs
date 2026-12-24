use crate::{
    ExecutionError, PermissionMode,
    guard::{Guard, GuardAsk, GuardDecision, Risk},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Ask,
    #[default]
    Act,
}

/// The host constructs this policy. Model arguments cannot change it.
#[derive(Clone)]
pub struct ToolPolicy {
    mode: Mode,
    enabled: BTreeSet<String>,
    permission_mode: Option<PermissionMode>,
    guard: Option<Arc<Guard>>,
    profile: Option<Arc<crate::approval_profile::Profile>>,
}
impl ToolPolicy {
    pub fn mode(&self) -> Mode {
        self.mode
    }
    /// The same policy with another ASK/ACT mode.
    pub fn with_mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }
    pub fn enabled(&self, name: &str) -> bool {
        self.enabled.contains(name)
    }
    pub fn new(mode: Mode, enabled: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            mode,
            enabled: enabled.into_iter().map(Into::into).collect(),
            permission_mode: None,
            guard: None,
            profile: None,
        }
    }
    pub fn with_guard(mut self, mode: PermissionMode, guard: Arc<Guard>) -> Self {
        self.permission_mode = Some(mode);
        self.guard = Some(guard);
        self
    }
    /// Record every shell command with the verdict both enforcing policies
    /// would give it. Recording works while approvals are off.
    pub fn with_profile(mut self, profile: Arc<crate::approval_profile::Profile>) -> Self {
        self.profile = Some(profile);
        self
    }
    pub fn permission_mode(&self) -> Option<PermissionMode> {
        self.permission_mode
    }
    /// Uniform approvals are the legacy path for policies without a preset or
    /// with the permissive preset. Guarded asks use their own approval path.
    pub fn uniform_approvals(&self) -> bool {
        matches!(
            self.permission_mode,
            None | Some(PermissionMode::Permissive)
        )
    }
    /// Deterministic guard decision for one tool call, when a guard is attached.
    pub fn guard_decision(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Option<GuardDecision> {
        let guard = self.guard.as_ref()?;
        if name != "bash" {
            return Some(guard.check_file_tool(name, arguments));
        }
        let Some(command) = arguments.get("command").and_then(serde_json::Value::as_str) else {
            return Some(GuardDecision::Ask(GuardAsk {
                risk: Risk::High,
                reasons: vec!["bash command must be a string".into()],
                operations: Vec::new(),
                matched_rule: None,
            }));
        };
        let decision = guard.check_command(command);
        if let Some(profile) = &self.profile {
            // Preview first: the live decision may short-circuit while off.
            let (lax, strict) = guard.preview_command(command);
            profile.record(crate::approval_profile::Entry::new(
                guard.approval_policy().as_str(),
                (&lax).into(),
                (&strict).into(),
                command,
                crate::approval_profile::now_millis(),
            ));
        }
        Some(decision)
    }
    pub fn authorize_call(
        &self,
        name: &str,
        read_only: bool,
        arguments: &serde_json::Value,
        cancel: &CancellationToken,
    ) -> Result<(), ExecutionError> {
        let command = (name == "bash")
            .then(|| arguments.get("command").and_then(serde_json::Value::as_str))
            .flatten();
        let inspection = command.and_then(crate::inspection::classify).is_some();
        // ASK keeps an investigation available: a shell command that the guard
        // proves read-only runs, while every write and every unknown program
        // stays denied.
        let proven_read = self
            .guard
            .as_ref()
            .zip(command)
            .is_some_and(|(guard, command)| guard.command_read_only(command));
        self.authorize(name, read_only || inspection || proven_read, cancel)
    }
    pub fn authorize(
        &self,
        name: &str,
        read_only: bool,
        cancel: &CancellationToken,
    ) -> Result<(), ExecutionError> {
        if cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        if !self.enabled.contains(name) {
            return Err(ExecutionError::Denied(format!(
                "tool {name:?} is not enabled"
            )));
        }
        if matches!(self.mode, Mode::Ask) && !read_only {
            return Err(ExecutionError::Denied(
                "ASK mode does not permit file writes or mutating commands; choose ACT explicitly. Read-only tools and read-only shell commands remain available."
                    .into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::GuardPolicy;
    use serde_json::json;

    fn guarded(mode: PermissionMode) -> ToolPolicy {
        let guard = Guard::new(GuardPolicy::default()).expect("guard");
        ToolPolicy::new(Mode::Act, ["bash", "write"]).with_guard(mode, Arc::new(guard))
    }

    #[test]
    fn guard_decisions_are_exposed_by_the_policy() {
        let policy = guarded(PermissionMode::Guarded);
        assert_eq!(policy.permission_mode(), Some(PermissionMode::Guarded));
        assert!(!policy.uniform_approvals());

        assert_eq!(
            policy.guard_decision("bash", &json!({"command": "pwd"})),
            Some(GuardDecision::Allow)
        );
        assert!(matches!(
            policy.guard_decision("bash", &json!({"command": "rm -rf /"})),
            Some(GuardDecision::Ask(_))
        ));
        assert!(matches!(
            policy.guard_decision("bash", &json!({"command": "python script.py"})),
            Some(GuardDecision::Ask(_))
        ));
    }

    #[test]
    fn ask_mode_allows_proved_reads_and_denies_writes() {
        let guard = Arc::new(Guard::new(GuardPolicy::default()).expect("guard"));
        let policy = ToolPolicy::new(Mode::Ask, ["read", "edit", "bash"])
            .with_guard(PermissionMode::Permissive, guard);
        let cancel = CancellationToken::new();

        assert!(
            policy
                .authorize_call("read", true, &json!({"path": "Cargo.toml"}), &cancel)
                .is_ok()
        );
        for command in ["ls", "pwd", "git status", "git diff", "wc"] {
            assert!(
                policy
                    .authorize_call("bash", false, &json!({"command": command}), &cancel)
                    .is_ok(),
                "{command}"
            );
        }
        for command in [
            "rm -rf src",
            "sed -i s/a/b/ src/lib.rs",
            "printf x > out.txt",
            "python build.py",
            "make install",
            "rg TODO | tee out.txt",
        ] {
            assert!(
                policy
                    .authorize_call("bash", false, &json!({"command": command}), &cancel)
                    .is_err(),
                "{command}"
            );
        }
        assert!(
            policy
                .authorize_call("edit", false, &json!({"path": "Cargo.toml"}), &cancel)
                .is_err()
        );
    }

    #[test]
    fn the_profile_records_commands_with_both_verdicts_while_off() {
        let directory = tempfile::tempdir().unwrap();
        let guard = Arc::new(Guard::new(GuardPolicy::default()).expect("guard"));
        guard.set_approval_policy(crate::approval_policy::Mode::Off);
        let profile = Arc::new(crate::approval_profile::Profile::open(directory.path()));
        let policy = ToolPolicy::new(Mode::Act, ["bash"])
            .with_guard(PermissionMode::Guarded, guard)
            .with_profile(profile.clone());

        // Off allows both; the profile still stores what lax and strict decide.
        assert_eq!(
            policy.guard_decision("bash", &json!({"command": "pwd"})),
            Some(GuardDecision::Allow)
        );
        assert_eq!(
            policy.guard_decision("bash", &json!({"command": "rm -rf /"})),
            Some(GuardDecision::Allow)
        );
        let entries = profile.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].command, "pwd");
        assert_eq!(entries[0].mode, "off");
        assert_eq!(entries[0].lax, crate::approval_profile::Verdict::Pass);
        assert_eq!(entries[0].strict, crate::approval_profile::Verdict::Pass);
        assert_eq!(entries[1].command, "rm -rf /");
        assert_eq!(entries[1].lax, crate::approval_profile::Verdict::Ask);
        assert_eq!(entries[1].strict, crate::approval_profile::Verdict::Ask);
    }

    #[test]
    fn missing_bash_command_requires_high_risk_approval() {
        let decision = guarded(PermissionMode::Guarded)
            .guard_decision("bash", &json!({}))
            .expect("guard decision");
        let GuardDecision::Ask(ask) = decision else {
            panic!("expected ask, got {decision:?}");
        };
        assert_eq!(ask.risk, Risk::High);
        assert_eq!(ask.reasons, ["bash command must be a string"]);
    }

    #[test]
    fn a_policy_without_a_guard_has_uniform_approvals() {
        let policy = ToolPolicy::new(Mode::Act, ["bash"]);
        assert_eq!(policy.permission_mode(), None);
        assert!(policy.uniform_approvals());
        assert_eq!(
            policy.guard_decision("bash", &json!({"command": "rm -rf /"})),
            None
        );
    }

    #[test]
    fn only_absent_or_permissive_presets_keep_uniform_approvals() {
        let guard = Arc::new(Guard::new(GuardPolicy::default()).expect("guard"));
        for (mode, expected) in [
            (PermissionMode::Strict, false),
            (PermissionMode::Guarded, false),
            (PermissionMode::Permissive, true),
            (PermissionMode::Yolo, false),
        ] {
            let policy = ToolPolicy::new(Mode::Act, ["bash"]).with_guard(mode, guard.clone());
            assert_eq!(policy.permission_mode(), Some(mode));
            assert_eq!(policy.uniform_approvals(), expected, "{mode:?}");
        }
    }
}
