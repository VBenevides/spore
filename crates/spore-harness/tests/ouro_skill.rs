use spore_harness::ouro_skill::sync;
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

const NEW: &str = "---\nname: ouro-quality\n---\nnew\n";

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

// One test keeps the script writes and the process starts in sequence.
#[tokio::test]
async fn only_a_different_local_skill_is_replaced_by_valid_output() {
    let root = tempfile::tempdir().unwrap();
    let ouro = root.path().join("ouro");
    script(&ouro, &format!("printf '%s' '{NEW}'"));
    let directory = root.path().join("skills/ouro-quality");
    let skill = directory.join("SKILL.md");

    assert!(!sync(&ouro, root.path()).await.unwrap());
    assert!(!skill.exists(), "a missing skill is not created");

    fs::create_dir_all(&directory).unwrap();
    fs::write(&skill, "old").unwrap();
    for (name, body) in [
        ("failing", "exit 2"),
        ("unrelated", "echo hello"),
        (
            "partial",
            "printf -- '---\\nname: ouro-quality\\n---\\n'; exit 1",
        ),
    ] {
        let bad = root.path().join(name);
        script(&bad, body);
        assert!(sync(&bad, root.path()).await.is_err(), "{name}");
        assert_eq!(fs::read_to_string(&skill).unwrap(), "old", "{name}");
    }

    assert!(sync(&ouro, root.path()).await.unwrap());
    assert_eq!(fs::read_to_string(&skill).unwrap(), NEW);
    let backup = directory.join("SKILL.md.bak");
    assert_eq!(fs::read_to_string(&backup).unwrap(), "old");
    assert!(!sync(&ouro, root.path()).await.unwrap());
    assert_eq!(fs::read_to_string(&backup).unwrap(), "old");

    let target = root.path().join("own.md");
    fs::write(&target, "mine").unwrap();
    fs::remove_file(&skill).unwrap();
    std::os::unix::fs::symlink(&target, &skill).unwrap();
    assert!(!sync(&ouro, root.path()).await.unwrap());
    assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
}
