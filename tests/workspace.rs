const MANIFEST: &str = include_str!("../Cargo.toml");
const VERSION: &str = include_str!("../VERSION");

fn workspace_version() -> &'static str {
    MANIFEST
        .lines()
        .skip_while(|line| line.trim() != "[workspace.package]")
        .skip(1)
        .find_map(|line| line.strip_prefix("version = \""))
        .and_then(|value| value.strip_suffix('"'))
        .expect("workspace.package.version")
}

#[test]
fn workspace_version_matches_version_file() {
    assert_eq!(workspace_version(), VERSION.trim());
}

#[test]
fn workspace_manifest_includes_every_crate() {
    assert!(MANIFEST.contains("members = [\"crates/*\"]"));
}
