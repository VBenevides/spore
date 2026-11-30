use spore_harness::config::Config;

fn load(text: &str) -> Result<Config, String> {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yaml");
    std::fs::write(&path, text).unwrap();
    Config::load(&path)
}

#[test]
fn yaml_preserves_anchors_quoted_scalars_and_profile_overrides() {
    let config = load("---\n# existing YAML syntax\nprofile: minimal\nbackend: none\ndelegation_enabled: false\nmode: act\nworkspace: &root '/tmp/spore-quoted: workspace 界'\nread_only_roots: [*root]\nmodel: '00123'\ntools: [read, write]\n").unwrap();
    assert_eq!(
        config.workspace.to_str(),
        Some("/tmp/spore-quoted: workspace 界")
    );
    assert_eq!(
        config.read_only_roots.as_slice(),
        std::slice::from_ref(&config.workspace)
    );
    assert_eq!(config.model.as_deref(), Some("00123"));
    assert_eq!(config.tools, ["read", "write"]);
    assert_eq!(config.mode, spore_policy::Mode::Act);
}

#[test]
fn malformed_recursive_duplicate_or_unknown_yaml_fails_without_contents() {
    for text in [
        "backend: none\nbackend: bubblewrap\nsecret_marker: do-not-echo",
        "system: &recursive [*recursive]\nsecret_marker: do-not-echo",
        "---\nbackend: none\n---\nbackend: bubblewrap\nsecret_marker: do-not-echo",
        "unknown_setting: do-not-echo",
        "system: [unterminated\nsecret_marker: do-not-echo",
    ] {
        let error = load(text).unwrap_err();
        assert_eq!(error, "invalid configuration or unknown fields");
        assert!(!error.contains("do-not-echo"));
    }
}

#[test]
fn yaml_12_keeps_off_on_yes_and_no_as_strings() {
    for model in ["off", "on", "yes", "no"] {
        let config = load(&format!(
            "backend: none\ndelegation_enabled: false\nprewalk: off\nmodel: {model}\n"
        ))
        .unwrap();
        assert_eq!(config.model.as_deref(), Some(model));
        assert_eq!(config.prewalk, spore_harness::roles::Prewalk::Off);
    }
    assert!(
        load("backend: none\ndelegation_enabled: no\n").is_err(),
        "YAML 1.1 boolean aliases must not enable or disable security settings"
    );
}

#[test]
fn yaml_retains_the_configuration_size_limit() {
    let text = format!("system: '{}'", "x".repeat(65537));
    assert_eq!(load(&text).unwrap_err(), "configuration exceeds 64 KiB");
}
