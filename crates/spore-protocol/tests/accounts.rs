use serde_json::json;
use spore_protocol::{
    AccountKind, AccountStatus, AccountSummary, Command, Event, EventKind, decode_request,
};

fn decode(
    value: serde_json::Value,
) -> Result<spore_protocol::Request, spore_protocol::ProtocolError> {
    decode_request(&serde_json::to_vec(&value).unwrap())
}

#[test]
fn account_commands_round_trip_without_secrets() {
    let request = decode(json!({
        "jsonrpc": "2.0",
        "id": "1",
        "method": "list_accounts",
        "params": {}
    }))
    .unwrap();
    assert!(matches!(
        request.command,
        Command::ListAccounts { provider: None }
    ));

    let request = decode(json!({
        "jsonrpc": "2.0",
        "id": "2",
        "method": "list_accounts",
        "params": {"provider": "openai-api"}
    }))
    .unwrap();
    assert!(matches!(
        request.command,
        Command::ListAccounts { provider: Some(provider) } if provider == "openai-api"
    ));

    let request = decode(json!({
        "jsonrpc": "2.0",
        "id": "3",
        "method": "select_account",
        "params": {"provider": "claude", "account_id": "account-0000000000000001"}
    }))
    .unwrap();
    assert!(matches!(
        request.command,
        Command::SelectAccount { provider, account_id }
            if provider == "claude" && account_id == "account-0000000000000001"
    ));

    let request = decode(json!({
        "jsonrpc": "2.0",
        "id": "4",
        "method": "logout_account",
        "params": {"provider": "claude", "account_id": "account-0000000000000001"}
    }))
    .unwrap();
    assert!(matches!(
        request.command,
        Command::LogoutAccount { provider, account_id }
            if provider == "claude" && account_id == "account-0000000000000001"
    ));
}

#[test]
fn invalid_account_identities_fail_closed() {
    for command in [
        json!({"jsonrpc":"2.0","id":"1","method":"list_accounts","params":{"provider":""}}),
        json!({"jsonrpc":"2.0","id":"2","method":"list_accounts","params":{"provider":"bad provider"}}),
        json!({"jsonrpc":"2.0","id":"3","method":"select_account","params":{"provider":"claude","account_id":""}}),
        json!({"jsonrpc":"2.0","id":"4","method":"logout_account","params":{"provider":"claude","account_id":"bad id"}}),
        json!({"jsonrpc":"2.0","id":"5","method":"logout_account","params":{"provider":"bad/provider","account_id":"account-1"}}),
    ] {
        assert!(decode(command).is_err());
    }
}

#[test]
fn summaries_are_wire_safe_and_events_carry_only_metadata() {
    let summary = AccountSummary {
        provider: "claude".into(),
        account_id: "account-0000000000000001".into(),
        label: Some("work".into()),
        kind: AccountKind::OAuth,
        active: true,
        status: AccountStatus::Ok,
        remaining_percent: Some(80),
        cooldown_until: 0,
        expires_at: Some(1_700_000_000),
        last_used_at: None,
    };
    let event = Event {
        sequence: 7,
        turn_id: None,
        kind: EventKind::AccountsState {
            accounts: vec![summary],
        },
    };
    let text = serde_json::to_string(&event).unwrap();
    assert!(text.contains(r#""kind":"oauth""#));
    assert!(text.contains(r#""active":true"#));
    assert!(!text.contains("access"));
    assert!(!text.contains("refresh"));
    assert!(!text.contains("key"));
    let round_trip: Event = serde_json::from_str(&text).unwrap();
    assert!(matches!(
        round_trip.kind,
        EventKind::AccountsState { accounts } if accounts.len() == 1
    ));
}
