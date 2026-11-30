use spore_harness::config::Config;
#[test]
fn scan_budget_is_explicit_bounded_and_not_a_settings_mutation() {
    let mut config = Config::default();
    assert_eq!(config.sandbox_scan_limit, 1_000_000);
    config.sandbox_scan_limit = 250_000;
    config.validate().unwrap();
    config.sandbox_scan_limit = 0;
    assert!(config.validate().is_err());
    config.sandbox_scan_limit = 1_000_001;
    assert!(config.validate().is_err());
    let update: spore_protocol::settings::Update = serde_json::from_value(
        serde_json::json!({"revision":0,"changes":{"sandbox_scan_limit":250000}}),
    )
    .unwrap();
    assert!(update.validate().is_err());
}
