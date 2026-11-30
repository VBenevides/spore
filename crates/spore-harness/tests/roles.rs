use serde_json::json;
use spore_harness::{
    config::Config,
    roles::{
        Advisor, INVALID_ADVISOR_ROLE, INVALID_PREWALK, INVALID_PREWALK_ROLE, INVALID_ROLE,
        INVALID_ROLE_COUNT, INVALID_ROLE_MODEL, INVALID_ROLE_ROUTE, Prewalk, Role, RoleRoute,
        RoleTable,
    },
};
use spore_models::http::Kind;

fn route(provider: Kind, model: &str) -> RoleRoute {
    RoleRoute {
        provider,
        model: model.into(),
    }
}

#[test]
fn roles_parse_fixed_names_routes_and_prewalk_modes() {
    for role in Role::ALL {
        assert_eq!(Role::parse(role.as_str()).unwrap(), role);
    }
    assert_eq!(Role::parse("watchdog").unwrap_err(), INVALID_ROLE);
    assert_eq!(Role::parse("Default").unwrap_err(), INVALID_ROLE);

    let route = RoleRoute::parse("openai/gpt-4.1-mini").unwrap();
    assert_eq!(route.provider, Kind::OpenAi);
    assert_eq!(route.model, "gpt-4.1-mini");
    assert_eq!(route.label(), "openai/gpt-4.1-mini");
    assert_eq!(
        RoleRoute::parse("opencode_go/kimi-k3").unwrap().provider,
        Kind::OpenCodeGo
    );

    let object: RoleRoute =
        serde_json::from_value(json!({"provider":"anthropic","model":"claude-sonnet-4-6"}))
            .unwrap();
    assert_eq!(object.provider, Kind::Anthropic);
    assert_eq!(object.model, "claude-sonnet-4-6");
    assert_eq!(
        serde_json::to_value(&object).unwrap(),
        json!({"provider":"anthropic","model":"claude-sonnet-4-6"})
    );
    let string: RoleRoute = serde_json::from_str(r#""claude/claude-opus-4-6""#).unwrap();
    assert_eq!(string.provider, Kind::Claude);

    assert_eq!(RoleRoute::parse("openai").unwrap_err(), INVALID_ROLE_ROUTE);
    assert_eq!(
        RoleRoute::parse("unknown/model").unwrap_err(),
        INVALID_ROLE_ROUTE
    );
    assert_eq!(RoleRoute::parse("openai/").unwrap_err(), INVALID_ROLE_MODEL);
    assert_eq!(
        RoleRoute::parse("openai/two words").unwrap_err(),
        INVALID_ROLE_MODEL
    );
    assert_eq!(
        RoleRoute::parse(&format!("openai/{}", "m".repeat(257))).unwrap_err(),
        INVALID_ROLE_MODEL
    );

    for mode in [Prewalk::Off, Prewalk::Auto, Prewalk::On] {
        assert_eq!(Prewalk::parse(mode.as_str()).unwrap(), mode);
    }
    assert_eq!(Prewalk::parse("always").unwrap_err(), INVALID_PREWALK);
    assert_eq!(Prewalk::default(), Prewalk::Off);
    assert!(!Advisor::default().enabled);
    assert_eq!(Advisor::default().role, Role::Default);
}

#[test]
fn role_table_resolves_documented_fallbacks() {
    let mut config = Config {
        provider: Some(Kind::Codex),
        ..Config::default()
    };
    config
        .roles
        .insert("smol".into(), route(Kind::OpenAi, "gpt-4.1-mini"));
    let table = RoleTable::from_config(&config);
    assert_eq!(
        table.resolve(Role::Default),
        route(Kind::Codex, config.model_id())
    );
    for role in [Role::Slow, Role::Plan, Role::Vision, Role::Advisor] {
        assert_eq!(table.resolve(role), table.resolve(Role::Default));
    }
    assert_eq!(
        table.resolve(Role::Smol),
        route(Kind::OpenAi, "gpt-4.1-mini")
    );
    assert_eq!(
        table.resolve(Role::Task),
        route(Kind::OpenAi, "gpt-4.1-mini")
    );
    assert_eq!(
        table.resolve(Role::Commit),
        route(Kind::OpenAi, "gpt-4.1-mini")
    );

    config
        .roles
        .insert("task".into(), route(Kind::OpenCode, "task-model"));
    config
        .roles
        .insert("commit".into(), route(Kind::Anthropic, "commit-model"));
    config
        .roles
        .insert("plan".into(), route(Kind::Claude, "plan-model"));
    config
        .roles
        .insert("vision".into(), route(Kind::OpenAi, "vision-model"));
    config
        .roles
        .insert("slow".into(), route(Kind::OpenAi, "slow-model"));
    let table = RoleTable::from_config(&config);
    assert_eq!(
        table.resolve(Role::Task),
        route(Kind::OpenCode, "task-model")
    );
    assert_eq!(
        table.resolve(Role::Commit),
        route(Kind::Anthropic, "commit-model")
    );
    assert_eq!(table.resolve(Role::Plan), route(Kind::Claude, "plan-model"));
    assert_eq!(
        table.resolve(Role::Vision),
        route(Kind::OpenAi, "vision-model")
    );
    assert_eq!(table.resolve(Role::Slow), route(Kind::OpenAi, "slow-model"));

    let mut without_commit = Config {
        provider: Some(Kind::Codex),
        ..Config::default()
    };
    without_commit
        .roles
        .insert("task".into(), route(Kind::OpenCode, "task-model"));
    without_commit
        .roles
        .insert("smol".into(), route(Kind::OpenAi, "small-model"));
    let table = RoleTable::from_config(&without_commit);
    assert_eq!(
        table.resolve(Role::Task),
        route(Kind::OpenCode, "task-model")
    );
    assert_eq!(
        table.resolve(Role::Commit),
        route(Kind::OpenAi, "small-model")
    );
}

#[test]
fn explicit_default_model_wins_the_default_role() {
    let mut config = Config {
        provider: Some(Kind::Anthropic),
        model: Some("explicit-model".into()),
        ..Config::default()
    };
    config
        .roles
        .insert("default".into(), route(Kind::OpenAi, "role-default"));
    let table = RoleTable::from_config(&config);
    assert_eq!(
        table.resolve(Role::Default),
        route(Kind::Anthropic, "explicit-model")
    );
    // Other roles may still select a different explicit route, but they never
    // silently borrow the explicit model's provider.
    config
        .roles
        .insert("smol".into(), route(Kind::OpenAi, "smol-model"));
    let table = RoleTable::from_config(&config);
    assert_eq!(table.resolve(Role::Smol), route(Kind::OpenAi, "smol-model"));
    assert_eq!(
        table.resolve(Role::Default).provider,
        Kind::Anthropic,
        "the explicit --model route stays the default"
    );

    let mut role_default = Config {
        provider: Some(Kind::Codex),
        ..Config::default()
    };
    role_default
        .roles
        .insert("default".into(), route(Kind::OpenAi, "role-default"));
    assert_eq!(
        RoleTable::from_config(&role_default).resolve(Role::Default),
        route(Kind::OpenAi, "role-default")
    );
}

#[test]
fn validation_rejects_unknown_roles_and_bad_models_with_fixed_errors() {
    let mut unknown = Config::default();
    unknown
        .roles
        .insert("watchdog".into(), route(Kind::OpenAi, "model"));
    assert_eq!(unknown.validate().unwrap_err(), INVALID_ROLE);

    let mut too_many = Config::default();
    for role in Role::ALL {
        too_many
            .roles
            .insert(role.as_str().into(), route(Kind::OpenAi, "model"));
    }
    too_many
        .roles
        .insert("extra".into(), route(Kind::OpenAi, "model"));
    assert_eq!(too_many.validate().unwrap_err(), INVALID_ROLE_COUNT);

    for model in ["", "two words", "trailing\nline"] {
        let mut bad = Config::default();
        bad.roles.insert("smol".into(), route(Kind::OpenAi, model));
        assert_eq!(bad.validate().unwrap_err(), INVALID_ROLE_MODEL, "{model:?}");
    }

    let mut prewalk = Config {
        prewalk: Prewalk::Auto,
        ..Config::default()
    };
    assert_eq!(prewalk.validate().unwrap_err(), INVALID_PREWALK_ROLE);
    prewalk
        .roles
        .insert("smol".into(), route(Kind::OpenAi, "small-model"));
    prewalk.validate().unwrap();

    let mut advisor = Config {
        advisor: Advisor {
            enabled: true,
            role: Role::Advisor,
        },
        ..Config::default()
    };
    assert_eq!(advisor.validate().unwrap_err(), INVALID_ADVISOR_ROLE);
    advisor
        .roles
        .insert("advisor".into(), route(Kind::OpenAi, "review-model"));
    advisor.validate().unwrap();

    let default_advisor = Config {
        advisor: Advisor {
            enabled: true,
            role: Role::Default,
        },
        ..Config::default()
    };
    default_advisor.validate().unwrap();
}

#[test]
fn config_file_role_precedence_and_validation_are_stable() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.json");
    std::fs::write(
        &path,
        r#"{
            "provider": "anthropic",
            "roles": {
                "default": "openai/role-default",
                "smol": {"provider":"openai","model":"small-model"},
                "plan": "claude/plan-model"
            },
            "prewalk": "auto",
            "prewalk_into": "smol",
            "advisor": {"enabled": true, "role": "default"}
        }"#,
    )
    .unwrap();
    let config = Config::load(&path).unwrap();
    assert_eq!(config.prewalk, Prewalk::Auto);
    assert_eq!(config.prewalk_into, Role::Smol);
    assert!(config.advisor.enabled);
    let table = RoleTable::from_config(&config);
    assert_eq!(
        table.resolve(Role::Default),
        route(Kind::OpenAi, "role-default")
    );
    assert_eq!(
        table.resolve(Role::Smol),
        route(Kind::OpenAi, "small-model")
    );
    assert_eq!(
        table.resolve(Role::Task),
        route(Kind::OpenAi, "small-model")
    );
    assert_eq!(table.resolve(Role::Plan), route(Kind::Claude, "plan-model"));

    // An explicitly selected model is the default role even when the file also
    // configures one.
    let mut explicit = config.clone();
    explicit.model = Some("explicit-model".into());
    let table = RoleTable::from_config(&explicit);
    assert_eq!(
        table.resolve(Role::Default),
        route(Kind::Anthropic, "explicit-model")
    );

    std::fs::write(&path, r#"{"roles":{"watchdog":"openai/model"}}"#).unwrap();
    assert_eq!(Config::load(&path).unwrap_err(), INVALID_ROLE);

    std::fs::write(&path, r#"{"roles":{"smol":"openai/"}}"#).unwrap();
    assert_eq!(Config::load(&path).unwrap_err(), INVALID_ROLE_MODEL);

    std::fs::write(&path, r#"{"roles":{"smol":"unknown/model"}}"#).unwrap();
    assert_eq!(Config::load(&path).unwrap_err(), INVALID_ROLE_ROUTE);

    std::fs::write(&path, r#"{"prewalk":"auto"}"#).unwrap();
    assert_eq!(Config::load(&path).unwrap_err(), INVALID_PREWALK_ROLE);
}
