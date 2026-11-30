//! Deterministic permission presets for tool execution.

use crate::Mode;
use serde::{Deserialize, Serialize};

/// Launch-level permission posture. A preset is resolved once from trusted
/// host configuration and never from model arguments.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Hard ASK: mutations and shell execution are refused without prompting.
    Strict,
    /// Deterministic guard: safe calls run, uncertain calls ask, dangerous
    /// calls are denied.
    Guarded,
    /// Current ACT behavior: enabled tools run without guard decisions.
    #[default]
    Permissive,
    /// Unattended ACT: no guard decisions and no approval prompts.
    Yolo,
}

impl PermissionMode {
    pub const INVALID: &'static str =
        "permission mode must be strict, guarded, permissive, or yolo";

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "strict" => Ok(Self::Strict),
            "guarded" => Ok(Self::Guarded),
            "permissive" => Ok(Self::Permissive),
            "yolo" => Ok(Self::Yolo),
            _ => Err(Self::INVALID.into()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Guarded => "guarded",
            Self::Permissive => "permissive",
            Self::Yolo => "yolo",
        }
    }

    /// Tool mode applied by this preset.
    pub fn mode(self) -> Mode {
        match self {
            Self::Strict => Mode::Ask,
            Self::Guarded | Self::Permissive | Self::Yolo => Mode::Act,
        }
    }

    /// Whether the deterministic guard decides tool calls in this preset.
    pub fn guard_enabled(self) -> bool {
        matches!(self, Self::Strict | Self::Guarded)
    }

    /// Whether uncertain guard decisions require an explicit approval.
    pub fn approvals_required(self) -> bool {
        matches!(self, Self::Guarded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_round_trips_and_invalid_values_use_the_fixed_error() {
        for (text, mode) in [
            ("strict", PermissionMode::Strict),
            ("guarded", PermissionMode::Guarded),
            ("permissive", PermissionMode::Permissive),
            ("yolo", PermissionMode::Yolo),
        ] {
            assert_eq!(PermissionMode::parse(text).unwrap(), mode);
            assert_eq!(mode.as_str(), text);
            assert_eq!(
                serde_json::to_value(mode).unwrap(),
                serde_json::Value::String(text.into())
            );
        }
        for text in ["", "Strict", "yolo ", "guarded!", "safe"] {
            assert_eq!(
                PermissionMode::parse(text).unwrap_err(),
                PermissionMode::INVALID
            );
        }
    }

    #[test]
    fn permissive_is_the_default() {
        assert_eq!(PermissionMode::default(), PermissionMode::Permissive);
        assert_eq!(
            serde_json::from_str::<PermissionMode>("\"permissive\"").unwrap(),
            PermissionMode::Permissive
        );
    }

    #[test]
    fn presets_select_mode_guard_and_approvals() {
        assert_eq!(PermissionMode::Strict.mode(), Mode::Ask);
        for mode in [
            PermissionMode::Guarded,
            PermissionMode::Permissive,
            PermissionMode::Yolo,
        ] {
            assert_eq!(mode.mode(), Mode::Act);
        }

        assert!(PermissionMode::Strict.guard_enabled());
        assert!(PermissionMode::Guarded.guard_enabled());
        assert!(!PermissionMode::Permissive.guard_enabled());
        assert!(!PermissionMode::Yolo.guard_enabled());

        assert!(!PermissionMode::Strict.approvals_required());
        assert!(PermissionMode::Guarded.approvals_required());
        assert!(!PermissionMode::Permissive.approvals_required());
        assert!(!PermissionMode::Yolo.approvals_required());
    }
}
