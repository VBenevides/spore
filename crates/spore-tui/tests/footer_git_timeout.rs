//! A git command that hangs is stopped. This file holds one test, because the
//! test replaces `PATH` for its whole process.
#![cfg(unix)]
use std::{
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};

#[test]
fn a_hung_git_command_is_stopped_by_the_timeout() {
    let root = tempfile::tempdir().unwrap();
    let git = root.path().join("git");
    // The child of the script keeps the output pipe open after the kill.
    std::fs::write(&git, "#!/bin/sh\n/bin/sleep 20\n").unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o700)).unwrap();
    // SAFETY: this process runs only this test.
    unsafe { std::env::set_var("PATH", root.path()) };
    let started = Instant::now();
    assert!(spore_tui::footer::git_changes_uncached(root.path()).is_none());
    assert!(started.elapsed() < Duration::from_secs(10));
}
