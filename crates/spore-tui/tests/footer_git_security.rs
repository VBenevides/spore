#![cfg(unix)]
use spore_tui::footer;
use std::{fs, path::Path, process::Command};

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn footer_statistics_never_execute_configured_programs() {
    // A child isolates the inherited Git environment from other tests.
    if let Ok(root) = std::env::var("SPORE_TEST_FOOTER_GIT_ROOT") {
        let root = Path::new(&root);
        let counts = footer::git_changes_uncached(root).unwrap();
        assert_eq!((counts.added, counts.removed), (2, 1));
        assert!(!root.join("sentinel").exists());
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    git(root, &["init", "-q"]);
    fs::write(root.join(".gitignore"), "driver.sh\nsentinel\n").unwrap();
    fs::write(root.join(".gitattributes"), "tracked.txt diff=sentinel\n").unwrap();
    fs::write(root.join("tracked.txt"), "before\n").unwrap();
    fs::write(root.join("binary.bin"), [0, 1, 2]).unwrap();
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    );
    assert_eq!(footer::git_changes_uncached(root).unwrap().added, 0);
    fs::write(root.join("tracked.txt"), "after\n").unwrap();
    fs::write(root.join("binary.bin"), [0, 3, 4]).unwrap();
    fs::write(root.join("untracked.txt"), "new\n").unwrap();
    let driver = "sh ./driver.sh";
    fs::write(
        root.join("driver.sh"),
        "printf invoked >> sentinel\nprintf converted\n",
    )
    .unwrap();
    git(root, &["config", "diff.sentinel.textconv", driver]);
    // Confirm the fixture can execute harmless programs through Git.
    git(root, &["diff", "--textconv", "HEAD", "--", "tracked.txt"]);
    assert!(root.join("sentinel").exists());
    fs::remove_file(root.join("sentinel")).unwrap();
    git(root, &["diff", "--numstat", "HEAD", "--"]);
    eprintln!(
        "original numstat invokes textconv: {}",
        root.join("sentinel").exists()
    );
    if root.join("sentinel").exists() {
        fs::remove_file(root.join("sentinel")).unwrap();
    }
    git(root, &["config", "diff.external", driver]);
    git(root, &["diff", "--ext-diff", "HEAD", "--", "tracked.txt"]);
    assert!(root.join("sentinel").exists());
    fs::remove_file(root.join("sentinel")).unwrap();
    git(root, &["diff", "--numstat", "HEAD", "--"]);
    eprintln!(
        "original numstat invokes diff.external: {}",
        root.join("sentinel").exists()
    );
    if root.join("sentinel").exists() {
        fs::remove_file(root.join("sentinel")).unwrap();
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "footer_statistics_never_execute_configured_programs",
            "--nocapture",
        ])
        .env("SPORE_TEST_FOOTER_GIT_ROOT", root)
        .env("GIT_EXTERNAL_DIFF", driver)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!root.join("sentinel").exists());
}
