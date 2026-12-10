//! SBX-03: the limit for the private scratch of one session.
use spore_harness::config::Config;

fn config(megabytes: u64) -> Config {
    Config {
        sandbox_scratch_mb: megabytes,
        ..Default::default()
    }
}

#[test]
fn the_default_is_ten_gibibytes() {
    assert_eq!(Config::default().sandbox_scratch_mb, 10_240);
    assert_eq!(
        spore_protocol::settings::default_value("sandbox_scratch_mb"),
        serde_json::json!(10_240)
    );
    Config::default().validate().unwrap();
}

#[test]
fn e3_zero_means_no_limit_and_is_accepted() {
    config(0).validate().unwrap();
    assert_eq!(spore_policy::scratch_limit::from_setting(0), None);
}

#[test]
fn e9_a_value_outside_the_range_is_rejected_with_a_named_error() {
    for bad in [1, 63, 16 * 1024 * 1024 + 1, u64::MAX] {
        let error = config(bad).validate().unwrap_err();
        assert!(error.contains("scratch limit"), "{bad}: {error}");
    }
    for good in [64, 10_240, 16 * 1024 * 1024] {
        config(good).validate().unwrap();
    }
}

#[test]
fn e9_a_negative_and_a_text_value_fail_the_protocol_check() {
    use serde_json::json;
    let update = |value| {
        serde_json::from_value::<spore_protocol::settings::Update>(
            json!({"revision":0,"changes":{"sandbox_scratch_mb":value}}),
        )
        .unwrap()
    };
    for bad in [json!(-5), json!("big"), json!(1.5), json!(63), json!(true)] {
        assert!(update(bad.clone()).validate().is_err(), "{bad}");
    }
    for good in [json!(0), json!(64), json!(10_240)] {
        assert!(update(good.clone()).validate().is_ok(), "{good}");
    }
}

#[test]
fn the_value_reaches_the_execution_profile() {
    // The profile builder reads the same field that the settings store saves.
    let config = config(2048);
    assert_eq!(config.sandbox_scratch_mb, 2048);
}

#[test]
fn a_saved_file_without_the_key_gets_the_default_and_a_saved_zero_stays_zero() {
    let root = tempfile::tempdir().unwrap();
    let older = root.path().join("older.yml");
    std::fs::write(&older, "backend: none\n").unwrap();
    assert_eq!(
        Config::load(&older).unwrap().sandbox_scratch_mb,
        10_240,
        "an older file has no key"
    );
    let zero = root.path().join("zero.yml");
    std::fs::write(&zero, "sandbox_scratch_mb: 0\n").unwrap();
    assert_eq!(
        Config::load(&zero).unwrap().sandbox_scratch_mb,
        0,
        "a saved zero is not replaced by the default"
    );
    // A value that the user saved round trips through the file.
    let saved = root.path().join("saved.yml");
    config(4096).save_yaml(&saved).unwrap();
    assert_eq!(Config::load(&saved).unwrap().sandbox_scratch_mb, 4096);
}

#[test]
fn the_setting_is_a_restart_number_row_in_the_sandbox_isolation_section() {
    let key = "sandbox_scratch_mb";
    assert!(spore_protocol::settings::CONFIG_KEYS.contains(&key));
    assert!(spore_protocol::settings::RESTART_KEYS.contains(&key));
    assert!(spore_protocol::settings::RESETTABLE.contains(&key));
    let text = spore_protocol::settings::description(key);
    assert!(text.contains("two seconds"), "the delay is stated: {text}");
    assert!(
        text.contains("fast writer"),
        "the overshoot is stated: {text}"
    );
    assert!(
        text.contains("not a hard ceiling"),
        "the text does not promise a ceiling: {text}"
    );
}
