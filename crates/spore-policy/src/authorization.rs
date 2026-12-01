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
        }
    }
    pub fn with_guard(mut self, mode: PermissionMode, guard: Arc<Guard>) -> Self {
        self.permission_mode = Some(mode);
        self.guard = Some(guard);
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
        Some(if name == "bash" {
            match arguments.get("command").and_then(serde_json::Value::as_str) {
                Some(command) => guard.check_command(command),
                None => GuardDecision::Ask(GuardAsk {
                    risk: Risk::High,
                    reasons: vec!["bash command must be a string".into()],
                    operations: Vec::new(),
                    matched_rule: None,
                }),
            }
        } else {
            guard.check_file_tool(name, arguments)
        })
    }
    pub fn authorize_call(
        &self,
        name: &str,
        read_only: bool,
        arguments: &serde_json::Value,
        cancel: &CancellationToken,
    ) -> Result<(), ExecutionError> {
        let inspection = name == "bash"
            && arguments
                .get("command")
                .and_then(serde_json::Value::as_str)
                .and_then(crate::inspection::classify)
                .is_some();
        self.authorize(name, read_only || inspection, cancel)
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
                "ASK mode does not permit mutation or shell execution; choose ACT explicitly"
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
