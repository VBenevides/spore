use spore_harness::{application::Application, config::Config, state::credential_store};
use spore_models::{
    auth::{Credential, Secret},
    http::Kind,
};
use spore_protocol::AccountKind;

async fn open(root: &std::path::Path) -> Application {
    let workspace = root.join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    Application::open(
        Config {
            workspace,
            state_dir: root.join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        None,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn accounts_list_select_and_remove_one_without_exposing_secrets() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    assert!(app.list_accounts(None).unwrap().is_empty());

    let store = credential_store(&root.path().join("state"));
    let provider = Kind::OpenAi.credential_id();
    let first = store
        .add_account(
            provider,
            Credential::ApiKey {
                key: Secret::new("secret-one"),
            },
            Some("primary".into()),
        )
        .unwrap();
    let second = store
        .add_account(
            provider,
            Credential::ApiKey {
                key: Secret::new("secret-two"),
            },
            None,
        )
        .unwrap();
    store
        .add_account(
            "claude",
            Credential::OAuth {
                access: Secret::new("access-secret"),
                refresh: Secret::new("refresh-secret"),
                expires_at: 1_700_000_000,
                account_id: None,
                org_id: None,
            },
            None,
        )
        .unwrap();

    let accounts = app.list_accounts(Some(provider)).unwrap();
    assert_eq!(accounts.len(), 2);
    assert_eq!(
        accounts.iter().filter(|account| account.active).count(),
        1,
        "exactly one account is active"
    );
    assert!(
        accounts[0].active,
        "the first usable account is active by default"
    );
    assert!(
        accounts
            .iter()
            .all(|account| account.kind == AccountKind::ApiKey)
    );
    assert!(accounts.iter().any(
        |account| account.account_id == first.id && account.label.as_deref() == Some("primary")
    ));

    let wire = serde_json::to_string(&accounts).unwrap();
    assert!(!wire.contains("secret-one"));
    assert!(!wire.contains("secret-two"));
    assert!(!wire.contains("access-secret"));
    assert!(!wire.contains("refresh-secret"));

    app.select_account(provider, &second.id).unwrap();
    let accounts = app.list_accounts(Some(provider)).unwrap();
    assert_eq!(accounts.iter().filter(|account| account.active).count(), 1);
    assert!(
        accounts
            .iter()
            .any(|account| account.account_id == second.id && account.active)
    );

    app.remove_account(provider, &second.id).unwrap();
    let accounts = app.list_accounts(Some(provider)).unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].account_id, first.id);
    assert!(
        accounts[0].active,
        "removal selects the remaining usable account"
    );

    let all = app.list_accounts(None).unwrap();
    assert_eq!(all.len(), 2);
    assert!(all.iter().any(|account| account.provider == "claude"
        && account.kind == AccountKind::OAuth
        && account.expires_at == Some(1_700_000_000)));

    assert!(app.remove_account(provider, "account-missing").is_err());
    assert!(app.select_account(provider, "account-missing").is_err());
    // The failed mutations changed nothing.
    assert_eq!(app.list_accounts(Some(provider)).unwrap().len(), 1);

    app.remove_account(provider, &first.id).unwrap();
    assert!(app.list_accounts(Some(provider)).unwrap().is_empty());
    assert_eq!(app.list_accounts(None).unwrap().len(), 1);

    let serialized = serde_json::to_string(&app.snapshot()).expect("snapshot remains serializable");
    assert!(!serialized.contains("secret-one"));
    assert!(!serialized.contains("access-secret"));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_stored_order_decides_the_first_account() {
    let root = tempfile::tempdir().unwrap();
    let mut app = open(root.path()).await;
    let store = credential_store(&root.path().join("state"));
    let provider = Kind::OpenAi.credential_id();
    let first = store
        .add_account(
            provider,
            Credential::ApiKey {
                key: Secret::new("order-one"),
            },
            Some("first".into()),
        )
        .unwrap();
    let second = store
        .add_account(
            provider,
            Credential::ApiKey {
                key: Secret::new("order-two"),
            },
            Some("second".into()),
        )
        .unwrap();

    let active = |app: &Application| {
        app.list_accounts(Some(provider))
            .unwrap()
            .into_iter()
            .find(|account| account.active)
            .map(|account| account.account_id)
    };
    assert_eq!(active(&app).as_deref(), Some(first.id.as_str()));

    app.move_account(provider, &second.id, -1).unwrap();
    let accounts = app.list_accounts(Some(provider)).unwrap();
    assert_eq!(accounts[0].account_id, second.id);
    assert_eq!(active(&app).as_deref(), Some(second.id.as_str()));

    // A move at the boundary changes nothing and an unknown id fails closed.
    app.move_account(provider, &second.id, -1).unwrap();
    assert_eq!(
        app.list_accounts(Some(provider)).unwrap()[0].account_id,
        second.id
    );
    assert!(app.move_account(provider, "account-missing", 1).is_err());

    app.move_account(provider, &second.id, 1).unwrap();
    let accounts = app.list_accounts(Some(provider)).unwrap();
    assert_eq!(accounts[0].account_id, first.id);
    assert_eq!(active(&app).as_deref(), Some(first.id.as_str()));

    let reloaded = credential_store(&root.path().join("state"))
        .accounts(provider)
        .unwrap();
    assert_eq!(reloaded[0].id, first.id, "the order is persisted");
    assert_eq!(reloaded[1].id, second.id);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn next_usable_follows_the_stored_order_after_a_quota_mark() {
    let root = tempfile::tempdir().unwrap();
    let store = credential_store(&root.path().join("state"));
    let provider = Kind::OpenAi.credential_id();
    let first = store
        .add_account(
            provider,
            Credential::ApiKey {
                key: Secret::new("rotate-one"),
            },
            Some("first".into()),
        )
        .unwrap();
    let second = store
        .add_account(
            provider,
            Credential::ApiKey {
                key: Secret::new("rotate-two"),
            },
            Some("second".into()),
        )
        .unwrap();
    let third = store
        .add_account(
            provider,
            Credential::ApiKey {
                key: Secret::new("rotate-three"),
            },
            Some("third".into()),
        )
        .unwrap();

    let now = spore_models::auth::now();
    store
        .record_remaining(provider, &first.id, 0, now + 3_600, now)
        .unwrap();
    assert_eq!(
        store.next_usable(provider, None, now).unwrap().unwrap().id,
        second.id,
        "the first selectable account in insertion order rotates next"
    );

    store.move_account(provider, &third.id, -1).unwrap();
    assert_eq!(
        store.next_usable(provider, None, now).unwrap().unwrap().id,
        third.id,
        "rotation follows the stored order, not insertion order"
    );
    assert_eq!(
        store
            .next_usable(provider, Some(&third.id), now)
            .unwrap()
            .unwrap()
            .id,
        second.id
    );
}

#[tokio::test]
async fn usage_dashboard_combines_quota_windows_and_local_history_without_secrets() {
    let root = tempfile::tempdir().unwrap();
    let app = open(root.path()).await;
    let store = credential_store(&root.path().join("state"));
    let provider = Kind::OpenAi.credential_id();
    let account = store
        .add_account(
            provider,
            Credential::ApiKey {
                key: Secret::new("dashboard-secret"),
            },
            Some("dashboard".into()),
        )
        .unwrap();
    let now = spore_models::auth::now();
    spore_harness::usage_history::UsageHistory::new(&root.path().join("state"))
        .record(now - 60, provider, Some(&account.id), 120, 30)
        .unwrap();
    spore_harness::usage_history::UsageHistory::new(&root.path().join("state"))
        .record(now - 8 * 24 * 60 * 60, provider, Some(&account.id), 900, 90)
        .unwrap();
    let rows = app.account_usage().await.unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.provider, provider);
    assert_eq!(row.account_id, account.id);
    assert_eq!(row.label.as_deref(), Some("dashboard"));
    assert!(row.active);
    assert_eq!(row.quota, spore_protocol::AccountQuota::default());
    assert_eq!(row.local.seven_days.interactions, 1);
    assert_eq!(row.local.seven_days.input_tokens, 120);
    assert_eq!(row.local.seven_days.output_tokens, 30);
    assert_eq!(row.local.thirty_days.interactions, 2);
    assert_eq!(row.local.thirty_days.input_tokens, 1_020);
    assert_eq!(row.local.thirty_days.output_tokens, 120);
    let text = serde_json::to_string(&rows).unwrap();
    assert!(!text.contains("dashboard-secret"), "{text}");
    assert!(!text.contains("secret-one"), "{text}");
}
