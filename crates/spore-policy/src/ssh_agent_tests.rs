use super::*;
use std::os::unix::{
    fs::{PermissionsExt, symlink},
    net::UnixListener,
};

fn fixture() -> (tempfile::TempDir, UnixListener, ExecutionProfile) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    let socket = temp.path().join("agent.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let profile = ExecutionProfile {
        ssh_agent: Some(socket),
        deny_home: Some(home),
        ..Default::default()
    };
    (temp, listener, profile)
}

#[test]
fn known_hosts_disabled_and_absent() {
    let (_temp, _listener, mut profile) = fixture();
    assert!(known_hosts(&profile).unwrap().is_none());
    profile.ssh_agent = None;
    profile.deny_home = Some(PathBuf::from("/does/not/exist"));
    assert!(known_hosts(&profile).unwrap().is_none());
}

#[test]
fn known_hosts_snapshots_only_public_entries_without_comments() {
    let (_temp, _listener, profile) = fixture();
    let path = profile.deny_home.as_ref().unwrap().join(".ssh/known_hosts");
    std::fs::write(&path, "# public keys\n\ngithub.com ssh-ed25519 YWJjZA==\n@cert-authority *.example.org ssh-rsa YWJjZA== comment\n@revoked host ecdsa-sha2-nistp256 YWJjZA==\nhost sk-ssh-ed25519-cert-v01@openssh.com YWJjZA==\n").unwrap();
    assert_eq!(
        known_hosts(&profile).unwrap(),
        Some(b"github.com ssh-ed25519 YWJjZA==\n@cert-authority *.example.org ssh-rsa YWJjZA==\n@revoked host ecdsa-sha2-nistp256 YWJjZA==\nhost sk-ssh-ed25519-cert-v01@openssh.com YWJjZA==\n".to_vec())
    );
}

#[test]
fn known_hosts_rejects_private_and_malformed_content() {
    let (_temp, _listener, profile) = fixture();
    let path = profile.deny_home.as_ref().unwrap().join(".ssh/known_hosts");
    for bytes in [
        b"-----BEGIN OPENSSH PRIVATE KEY-----\n".as_slice(),
        b"host ssh-ed25519\n",
        b"host unknown YWJj\n",
        b"@unknown host ssh-ed25519 YWJj\n",
        b"host ssh-ed25519 bad!\n",
        b"host ssh-ed25519 YWJj\0\n",
        b"host ssh-ed25519 \xff\n",
    ] {
        std::fs::write(&path, bytes).unwrap();
        assert!(known_hosts(&profile).is_err());
    }
    std::fs::write(&path, vec![b' '; 1024 * 1024 + 1]).unwrap();
    assert!(known_hosts(&profile).is_err());
}

#[test]
fn known_hosts_rejects_symlink_directory_and_writable_file() {
    let (temp, _listener, profile) = fixture();
    let path = profile.deny_home.as_ref().unwrap().join(".ssh/known_hosts");
    let target = temp.path().join("public");
    std::fs::write(&target, "host ssh-ed25519 YWJj\n").unwrap();
    symlink(&target, &path).unwrap();
    assert!(known_hosts(&profile).is_err());
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(known_hosts(&profile).is_err());
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, "host ssh-ed25519 YWJj\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(known_hosts(&profile).is_err());
}
