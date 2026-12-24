//! Resume ordering by accepted prompt activity. Journals are written by hand so
//! every timestamp is deterministic.

use serde_json::{Value, json};
use spore_harness::{application::interaction::list_sessions_at, config::Config};

fn config(root: &std::path::Path) -> Config {
    Config {
        workspace: root.join("work"),
        state_dir: root.join("state"),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    }
}

/// One canonical journal with a bounded number of user and assistant records.
fn journal(config: &Config, id: &str, messages: &[(Option<u64>, &str)]) {
    let directory = config.sessions_dir();
    spore_harness::state::ensure_private_dir(&directory).unwrap();
    let workspace = config.workspace.display().to_string();
    let mut text = format!(
        "{}\n",
        json!({"version":1,"id":1,"entry":{"type":"session","workspace":workspace,"page_context_version":1}})
    );
    for (index, (at, prompt)) in messages.iter().enumerate() {
        let mut entry = json!({"type":"message","message":{"role":"user","text":prompt}});
        if let Some(at) = at {
            entry["at"] = json!(at);
        }
        text.push_str(&format!(
            "{}\n",
            json!({"version":1,"id":index as u64 + 2,"entry":entry})
        ));
    }
    let path = directory.join(format!("{id}.jsonl"));
    std::fs::write(&path, text).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn rows(config: &Config, current: &str) -> Vec<Value> {
    std::fs::create_dir_all(&config.workspace).unwrap();
    list_sessions_at(config, current).unwrap()
}

fn ids(rows: &[Value]) -> Vec<String> {
    rows.iter()
        .map(|row| row["id"].as_str().unwrap_or("").to_owned())
        .collect()
}

#[test]
fn expected_rows_show_the_last_prompt_time_newest_first() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    journal(&config, "older", &[(Some(1_700_000_000), "older work")]);
    journal(&config, "newer", &[(Some(1_700_000_500), "newer work")]);
    let rows = rows(&config, "older");
    assert_eq!(ids(&rows), ["newer", "older"]);
    let newest = &rows[0];
    assert_eq!(newest["last_message_at"], json!(1_700_000_500));
    let local = newest["last_message_local"].as_str().unwrap();
    assert_eq!(local.len(), 19, "{local}");
    assert_eq!(&local[4..5], "-");
    assert_eq!(&local[10..11], " ");
    assert_eq!(&local[13..14], ":");
    assert_eq!(newest["current"], json!(false));
    assert_eq!(rows[1]["current"], json!(true));
}

#[test]
fn e1_a_single_session_lists_once_with_a_valid_time() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    journal(&config, "only", &[(Some(1_700_000_000), "one task")]);
    let rows = rows(&config, "only");
    assert_eq!(ids(&rows), ["only"]);
    assert!(rows[0]["last_message_local"].as_str().unwrap().len() == 19);
}

#[test]
fn e2_opening_or_resuming_never_changes_the_activity_time() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    journal(&config, "first", &[(Some(1_700_000_100), "first work")]);
    journal(&config, "second", &[(Some(1_700_000_200), "second work")]);
    let before = rows(&config, "first");
    // Listing from the other side is what resuming does: it reads the same
    // journals and writes nothing.
    let after = rows(&config, "second");
    assert_eq!(ids(&before), ids(&after));
    assert_eq!(before[0]["last_message_at"], after[0]["last_message_at"]);
    assert_eq!(before[1]["last_message_at"], after[1]["last_message_at"]);
    assert_eq!(after[0]["id"], json!("second"));
    assert_eq!(after[0]["current"], json!(true));
    assert_eq!(after[1]["current"], json!(false));
}

#[test]
fn e3_a_new_prompt_moves_a_session_ahead() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    journal(&config, "quiet", &[(Some(1_700_000_100), "quiet work")]);
    journal(&config, "busy", &[(Some(1_700_000_050), "old work")]);
    assert_eq!(ids(&rows(&config, "quiet")), ["quiet", "busy"]);
    // The same journal gains a newer accepted prompt, as a turn would write it.
    journal(
        &config,
        "busy",
        &[
            (Some(1_700_000_050), "old work"),
            (Some(1_700_000_900), "fresh work"),
        ],
    );
    assert_eq!(ids(&rows(&config, "quiet")), ["busy", "quiet"]);
}

#[test]
fn e4_equal_times_break_ties_by_session_identity() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    for id in ["alpha", "beta", "gamma"] {
        journal(&config, id, &[(Some(1_700_000_000), "same time")]);
    }
    assert_eq!(ids(&rows(&config, "alpha")), ["gamma", "beta", "alpha"]);
}

#[test]
fn e5_legacy_journals_report_unknown_without_using_file_time() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    journal(&config, "legacy", &[(None, "no timestamp")]);
    journal(&config, "timed", &[(Some(1_700_000_000), "timed work")]);
    let rows = rows(&config, "legacy");
    // A missing prompt time sorts last even though the legacy file is newer.
    assert_eq!(ids(&rows), ["timed", "legacy"]);
    assert!(rows[1]["last_message_at"].is_null());
    assert!(rows[1]["last_message_local"].is_null());
    assert!(rows[1]["modified"].as_u64().is_some());
}

#[test]
fn e7_a_prompt_written_elsewhere_appears_on_the_next_listing() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    journal(&config, "here", &[(Some(1_700_000_100), "local work")]);
    journal(&config, "there", &[(Some(1_700_000_050), "remote work")]);
    assert_eq!(ids(&rows(&config, "here")), ["here", "there"]);
    journal(
        &config,
        "there",
        &[
            (Some(1_700_000_050), "remote work"),
            (Some(1_700_000_400), "sent by another instance"),
        ],
    );
    let rows = rows(&config, "here");
    assert_eq!(ids(&rows), ["there", "here"]);
    assert_eq!(rows[0]["last_message_at"], json!(1_700_000_400));
}

#[test]
fn e7_an_unreadable_journal_is_skipped_without_an_invented_time() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    journal(&config, "good", &[(Some(1_700_000_100), "good work")]);
    let broken = config.sessions_dir().join("broken.jsonl");
    std::fs::write(&broken, b"not a journal\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o600)).unwrap();
    let rows = rows(&config, "good");
    assert_eq!(ids(&rows), ["good"]);
    assert!(
        rows.iter().all(|row| row["id"] != json!("broken")),
        "an unreadable journal must not appear with a guessed time"
    );
}

#[test]
fn a_prompt_past_the_prefix_window_still_reports_its_time() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    // A long journal puts the accepted prompt far past the 64 KiB prefix.
    let filler = "x".repeat(48 * 1024);
    let directory = config.sessions_dir();
    spore_harness::state::ensure_private_dir(&directory).unwrap();
    let workspace = config.workspace.display().to_string();
    let mut text = format!(
        "{}\n",
        json!({"version":1,"id":1,"entry":{"type":"session","workspace":workspace,"page_context_version":1}})
    );
    text.push_str(&format!(
        "{}\n",
        json!({"version":1,"id":2,"entry":{"type":"message","at":1_700_000_000,"message":{"role":"user","text":"first"}}})
    ));
    for index in 0..4 {
        text.push_str(&format!(
            "{}\n",
            json!({"version":1,"id":index + 3,"entry":{"type":"tool_outcome","output":filler}})
        ));
    }
    text.push_str(&format!(
        "{}\n",
        json!({"version":1,"id":99,"entry":{"type":"message","at":1_700_009_999,"message":{"role":"user","text":"newest"}}})
    ));
    let path = directory.join("long.jsonl");
    std::fs::write(&path, &text).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        text.len() as u64 > 64 * 1024,
        "the journal must exceed the prefix"
    );
    let rows = rows(&config, "long");
    assert_eq!(rows.len(), 1);
    // The newest prompt is at the end, so only a tail read can find it.
    assert_eq!(rows[0]["last_message_at"], json!(1_700_009_999));
    assert_eq!(
        rows[0]["last_message_local"].as_str().map(str::len),
        Some(19)
    );
}

#[test]
fn a_session_whose_first_prompt_exceeds_the_list_prefix_still_lists() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let big = "x".repeat(200 * 1024);
    journal(
        &config,
        "big",
        &[(Some(1_700_000_000), &big), (Some(1_700_000_100), "later")],
    );
    let rows = rows(&config, "other");
    assert_eq!(ids(&rows), ["big"]);
    assert_eq!(rows[0]["last_message_at"], json!(1_700_000_100));
}
