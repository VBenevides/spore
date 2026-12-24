//! Provider catalog shared by settings validation and both binaries.

/// Login route that a provider supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginKind {
    Subscription,
    ApiKey,
    /// The provider offers a subscription route and an API-key route.
    Both,
}

impl LoginKind {
    pub fn is_subscription(self) -> bool {
        matches!(self, Self::Subscription | Self::Both)
    }

    pub fn is_api_key(self) -> bool {
        matches!(self, Self::ApiKey | Self::Both)
    }
}

/// One entry in the shared provider catalog.
pub struct Provider {
    pub name: &'static str,
    pub login: LoginKind,
}

/// Every provider name that Spore accepts, in menu order.
pub const PROVIDERS: [Provider; 9] = [
    Provider {
        name: "codex",
        login: LoginKind::Subscription,
    },
    Provider {
        name: "claude",
        login: LoginKind::Subscription,
    },
    Provider {
        name: "openai",
        login: LoginKind::ApiKey,
    },
    Provider {
        name: "openai-compatible",
        login: LoginKind::ApiKey,
    },
    Provider {
        name: "anthropic",
        login: LoginKind::ApiKey,
    },
    Provider {
        name: "commandcode",
        login: LoginKind::ApiKey,
    },
    Provider {
        name: "commandcode-sub",
        login: LoginKind::Subscription,
    },
    Provider {
        name: "opencode",
        login: LoginKind::ApiKey,
    },
    Provider {
        name: "opencode-go",
        login: LoginKind::Both,
    },
];

/// Provider names in menu order.
pub fn names() -> impl Iterator<Item = &'static str> {
    PROVIDERS.iter().map(|provider| provider.name)
}

/// Provider names for one login category.
pub fn login_names(subscription: bool) -> impl Iterator<Item = &'static str> {
    PROVIDERS
        .iter()
        .filter(move |provider| {
            if subscription {
                provider.login.is_subscription()
            } else {
                provider.login.is_api_key()
            }
        })
        .map(|provider| provider.name)
}

/// True when the name matches one catalog entry.
pub fn is_known(name: &str) -> bool {
    PROVIDERS.iter().any(|provider| provider.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_covers_every_login_category_once() {
        assert_eq!(names().count(), 9);
        assert!(is_known("opencode-go"));
        assert!(is_known("commandcode"));
        assert!(!is_known("opencode_go"));
        assert!(!is_known("command_code"));
        assert_eq!(
            login_names(true).collect::<Vec<_>>(),
            ["codex", "claude", "commandcode-sub", "opencode-go"]
        );
        assert_eq!(
            login_names(false).collect::<Vec<_>>(),
            [
                "openai",
                "openai-compatible",
                "anthropic",
                "commandcode",
                "opencode",
                "opencode-go"
            ]
        );
    }
}
