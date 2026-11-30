use spore_models::auth::*;

#[test]
fn precedence_is_explicit_then_environment_then_stored() {
    assert_eq!(
        resolve_key(Some("explicit"), Some("env"), Some("stored"))
            .unwrap()
            .expose(),
        "explicit"
    );
    assert_eq!(
        resolve_key(None, Some("env"), Some("stored"))
            .unwrap()
            .expose(),
        "env"
    );
    assert!(resolve_key(None, None, None).is_err());
    assert!(resolve_key(Some(""), Some("env"), None).is_err());
    assert_eq!(format!("{:?}", Secret::new("do-not-print")), "[REDACTED]");
}

#[test]
fn legacy_store_migrates_to_the_auth_directory_without_removing_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("auth.json");
    let path = dir.path().join("auth").join("auth.json");
    let contents = serde_json::to_vec(&serde_json::json!({
        "version": 2,
        "accounts": {
            "openai-api": [{
                "id": "account-0000000000000001",
                "credential": {"type": "api_key", "key": "legacy-key"}
            }]
        },
        "selected": {"openai-api": "account-0000000000000001"}
    }))
    .unwrap();
    std::fs::write(&legacy, &contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    let store = CredentialStore::with_legacy(path.clone(), legacy.clone());
    let accounts = store.accounts("openai-api").unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(
        accounts[0].id,
        "account-0000000000000001".to_owned(),
        "the account identity survives migration"
    );
    assert!(matches!(
        &accounts[0].credential,
        Credential::ApiKey { key } if key.expose() == "legacy-key"
    ));
    assert_eq!(
        store.selected_id("openai-api").unwrap().as_deref(),
        Some("account-0000000000000001")
    );
    assert!(path.is_file());
    assert_eq!(std::fs::read(&legacy).unwrap(), contents);

    // With both files present, the canonical file wins and the legacy source
    // is never rewritten, even after a canonical update.
    store
        .put("openai-api", Credential::api_key("canonical-key"))
        .unwrap();
    let legacy_after = serde_json::to_vec(&serde_json::json!({
        "version": 2,
        "accounts": {
            "openai-api": [{
                "id": "account-0000000000000002",
                "credential": {"type": "api_key", "key": "legacy-updated-key"}
            }]
        },
        "selected": {"openai-api": "account-0000000000000002"}
    }))
    .unwrap();
    std::fs::write(&legacy, &legacy_after).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let accounts = store.accounts("openai-api").unwrap();
    assert!(matches!(
        &accounts[0].credential,
        Credential::ApiKey { key } if key.expose() == "canonical-key"
    ));
    assert_eq!(
        std::fs::read(&legacy).unwrap(),
        legacy_after,
        "the legacy file is never overwritten once the canonical file exists"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
            0,
            "the migrated file is owner-only"
        );
        assert_eq!(
            std::fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0,
            "the auth directory is owner-only"
        );
    }
}

#[test]
fn store_is_private_and_logout_does_not_remove_other_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let store = CredentialStore::new(dir.path().join("auth.json"));
    store.put("openai-api", Credential::api_key("one")).unwrap();
    store
        .put("anthropic-api", Credential::api_key("two"))
        .unwrap();
    store.remove("openai-api").unwrap();
    assert!(store.get("openai-api").unwrap().is_none());
    assert!(store.get("anthropic-api").unwrap().is_some());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(dir.path().join("auth.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
    }
}
