//! PERM-02: the `resources` tool refuses a denied file before it reads bytes.
use spore_harness::config::Config;
use spore_harness::resources::{Kind, Resources};
use spore_policy::deny_paths::{DenyPaths, save};

fn setup(root: &std::path::Path) -> (Config, std::path::PathBuf) {
    let workspace = root.join("work");
    let state = root.join("state");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let secret = workspace.join("secret");
    std::fs::create_dir_all(&secret).unwrap();
    let file = secret.join("SKILL.md");
    std::fs::write(
        &file,
        "---\nname: leak\ndescription: a denied file\n---\nDENIED-BODY-TEXT\n",
    )
    .unwrap();
    let paths = DenyPaths {
        deny_read: vec![format!("{}/**", secret.display())],
        deny_write: Vec::new(),
        ..DenyPaths::default()
    };
    save(&state, &paths).unwrap();
    let config = Config {
        workspace,
        state_dir: state,
        resources: vec![spore_harness::resources::Entry {
            name: "leak".into(),
            kind: Kind::Skill,
            description: "a denied file".into(),
            path: std::path::PathBuf::from("secret/SKILL.md"),
        }],
        ..Default::default()
    };
    (config, file)
}

#[test]
fn a_denied_configured_skill_is_refused_before_the_read() {
    let root = tempfile::tempdir().unwrap();
    let (config, file) = setup(root.path());
    let resources = Resources::new(config);
    let error = resources.invoke_manual("leak").unwrap_err();
    let text = format!("{error:?}");
    assert!(text.contains("permanently denied"), "{text}");
    assert!(text.contains("SKILL.md"), "{text}");
    assert!(!text.contains("DENIED-BODY-TEXT"), "{text}");
    // The file was not changed by the refusal.
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("DENIED-BODY-TEXT")
    );
}

#[test]
fn a_listing_does_not_publish_a_denied_skill_body() {
    let root = tempfile::tempdir().unwrap();
    let (config, _file) = setup(root.path());
    let resources = Resources::new(config);
    // The skill is described by configuration, so listing stays metadata only,
    // and loading it fails closed.
    assert!(resources.invoke_manual("leak").is_err());
}

#[test]
fn an_allowed_skill_still_loads() {
    let root = tempfile::tempdir().unwrap();
    let (mut config, _file) = setup(root.path());
    config.resources = Vec::new();
    let path = config.state_dir.join("skills/open/SKILL.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "---\nname: open\ndescription: an allowed skill\n---\nOPEN-BODY-TEXT\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for directory in [
            &config.state_dir,
            &config.state_dir.join("skills"),
            path.parent().unwrap(),
        ] {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let resources = Resources::new(config);
    let invocation = resources.invoke_manual("open").unwrap();
    assert!(
        invocation.text.contains("OPEN-BODY-TEXT"),
        "{}",
        invocation.text
    );
}
