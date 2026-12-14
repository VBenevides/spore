//! Closed catalog of optional host executables. Installation is a trusted UI action.
use serde::{Deserialize, Serialize};

pub const NAMES: [&str; 2] = ["typst", "ouro"];

pub fn description(name: &str) -> &'static str {
    match name {
        "typst" => "Generate PDF documents from Typst templates.",
        "ouro" => "Run code analysis and quality checks.",
        _ => "",
    }
}

/// Enabled means Spore provisions the extension. It is not a shell permission.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    pub typst: bool,
    pub ouro: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            typst: true,
            ouro: true,
        }
    }
}
impl Preferences {
    pub fn enabled(&self, name: &str) -> bool {
        match name {
            "typst" => self.typst,
            "ouro" => self.ouro,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_catalog_is_closed_and_enabled_by_default() {
        let defaults: Preferences = serde_json::from_str("{}").unwrap();
        for name in NAMES {
            assert!(defaults.enabled(name));
            assert!(!description(name).is_empty());
            assert!(description(name).chars().count() <= 80);
        }
        assert!(!defaults.enabled("other"));
        assert!(serde_json::from_str::<Preferences>(r#"{"other":true}"#).is_err());
    }
}
