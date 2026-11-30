#![cfg(unix)]

use spore_models::auth::{Credential, CredentialStore};

#[test]
fn failed_token_write_preserves_previous_credentials() {
    const CHILD: &str = "SPORE_TEST_WRITE_LIMIT";
    if let Some(path) = std::env::var_os(CHILD) {
        let path = std::path::PathBuf::from(path);
        assert!(
            path.parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("spore-auth-write-test-")
        );
        // Change resource limits only inside this disposable test subprocess.
        unsafe {
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            let limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
        }
        let result =
            CredentialStore::new(path).put("claude", Credential::api_key("replacement-not-real"));
        assert!(result.is_err());
        return;
    }
    let root = tempfile::Builder::new()
        .prefix("spore-auth-write-test-")
        .tempdir()
        .unwrap();
    let path = root.path().join("auth.json");
    let store = CredentialStore::new(path.clone());
    store
        .put("claude", Credential::api_key("previous-not-real"))
        .unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "failed_token_write_preserves_previous_credentials",
        ])
        .env(CHILD, path)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        matches!(store.get("claude").unwrap(),Some(Credential::ApiKey{key}) if key.expose()=="previous-not-real")
    );
}
