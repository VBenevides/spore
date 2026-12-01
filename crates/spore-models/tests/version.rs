#[test]
fn package_version_matches_release_version() {
    assert_eq!(
        env!("CARGO_PKG_VERSION"),
        include_str!("../../../VERSION").trim(),
        "Update workspace.package.version in Cargo.toml when VERSION changes"
    );
}
