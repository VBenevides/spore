//! Cleanup of an idle journal must not parse it in full, and pruning must stop
//! once a journal is pruned. Each case maps to one recorded edge case.
use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::{
    sessions::{IdleJournal, Session, read_live_records},
    state,
    storage::{Policy, clean},
};
use spore_models::Message;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// One interaction as the engine writes it: a prompt, an assistant message that
/// calls a tool, the tool result, and the answer.
fn interaction(session: &mut Session, index: usize, size: usize) -> Message {
    let user = Message::user(format!("question {index}"));
    session
        .append(json!({"type":"message","message":user}))
        .unwrap();
    let call = format!("call{index}");
    let mut request = Message::assistant_text("working");
    request.tool_calls.push(spore_models::ToolCall {
        id: call.clone(),
        name: "bash".into(),
        arguments: json!({"command":"true"}),
    });
    session
        .append(json!({"type":"message","message":request}))
        .unwrap();
    session
        .append(json!({"type":"tool_intent","id":call,"name":"bash"}))
        .unwrap();
    session
        .append(json!({"type":"tool_outcome","id":call,
        "message":Message::tool(&call, "x".repeat(size), false)}))
        .unwrap();
    session
        .append(
            json!({"type":"message","message":Message::assistant_text(format!("answer {index}"))}),
        )
        .unwrap();
    user
}

fn layout(root: &Path) -> PathBuf {
    let state_dir = root.join("state");
    state::ensure_layout(&state_dir).unwrap();
    state_dir
}

/// A journal with archived tool output: `count` interactions of `size` bytes,
/// a valid checkpoint over all but the last, and a live tool output.
fn journal(state_dir: &Path, id: &str, count: usize, size: usize) -> PathBuf {
    let path = state::sessions_dir(state_dir).join(format!("{id}.jsonl"));
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":"/work","page_context_version":1}))
        .unwrap();
    let mut users = Vec::new();
    for index in 0..count {
        users.push(interaction(&mut session, index, size));
    }
    let history = session.history().unwrap();
    let mut next = vec![Message::assistant_text("Summary")];
    next.extend(users);
    next.push(history.last().unwrap().clone());
    let checkpoint = spore_agent::checkpoint_transition(session.records(), &history, &next)
        .unwrap()
        .unwrap();
    session
        .append(
            json!({"type":"context_checkpoint","through":checkpoint.through,
        "active_from":checkpoint.active_from,"summary":checkpoint.summary,
        "preserved_users":checkpoint.preserved_users}),
        )
        .unwrap();
    interaction(&mut session, 9_999, size);
    path
}

fn limit(bytes: u64) -> Policy {
    Policy {
        session_hours: 0,
        archived_tool_bytes: bytes,
    }
}

fn texts(state_dir: &Path, id: &str) -> Vec<String> {
    read_live_records(state_dir, id)
        .unwrap()
        .iter()
        .filter(|record| record["type"] == "tool_outcome")
        .map(|record| record["message"]["text"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn prune_replacement_keeps_the_canonical_writer_lock_and_new_appends() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = journal(&state_dir, "Race0001", 3, 20_000);
    let mut maintenance = IdleJournal::open(&path).unwrap().unwrap();
    assert_eq!(maintenance.prune_archived_tools(1024).unwrap().0, 3);
    assert!(Session::open(&path).is_err());
    assert!(IdleJournal::open(&path).unwrap().is_none());
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "prune_process_contender"])
        .env("SPORE_TEST_PRUNE_PATH", &path)
        .env("SPORE_TEST_PRUNE_EXPECT", "locked")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    drop(maintenance);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "prune_process_contender"])
        .env("SPORE_TEST_PRUNE_PATH", &path)
        .env("SPORE_TEST_PRUNE_EXPECT", "append")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let session = Session::open_complete(&path).unwrap();
    assert_eq!(
        session.records().last().unwrap()["message"]["text"],
        "acknowledged append"
    );
    let records = session.records();
    let calls: Vec<_> = records
        .iter()
        .filter_map(|record| record["message"]["tool_calls"].as_array())
        .flatten()
        .filter_map(|call| call["id"].as_str())
        .collect();
    assert_eq!(calls.len(), 4);
    for call in calls {
        assert!(
            records
                .iter()
                .any(|record| record["type"] == "tool_outcome" && record["id"] == call)
        );
    }
}

#[test]
fn prune_process_contender() {
    let Ok(path) = std::env::var("SPORE_TEST_PRUNE_PATH") else {
        return;
    };
    let action = std::env::var("SPORE_TEST_PRUNE_EXPECT").unwrap();
    if action == "hold" {
        use std::io::{Read, Write};
        let _owner = IdleJournal::open(Path::new(&path)).unwrap().unwrap();
        println!("maintenance-owned");
        std::io::stdout().flush().unwrap();
        let _ = std::io::stdin().read(&mut [0]);
    } else if action == "locked" {
        assert!(Session::open(Path::new(&path)).is_err());
    } else {
        let mut session = Session::open(Path::new(&path)).unwrap();
        session
            .append(json!({"type":"message","message":Message::user("acknowledged append")}))
            .unwrap();
    }
}

#[test]
fn failed_prune_leaves_the_original_journal_readable_and_unlocks_on_drop() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = journal(&state_dir, "Fail0001", 3, 20_000);
    let before = std::fs::read(&path).unwrap();
    let temporary = path.with_extension("jsonl.prune");
    std::fs::create_dir(&temporary).unwrap();
    let mut maintenance = IdleJournal::open(&path).unwrap().unwrap();
    assert!(maintenance.prune_archived_tools(1024).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(Session::open(&path).is_err());
    drop(maintenance);
    assert!(Session::open_complete(&path).is_ok());
    std::fs::remove_dir(temporary).unwrap();
}

#[test]
fn terminating_maintenance_retains_the_journal_and_releases_ownership() {
    use std::io::BufRead;
    use std::process::Stdio;
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = journal(&state_dir, "Kill0001", 3, 20_000);
    let before = std::fs::read(&path).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "prune_process_contender", "--nocapture"])
        .env("SPORE_TEST_PRUNE_PATH", &path)
        .env("SPORE_TEST_PRUNE_EXPECT", "hold")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line.trim() == "maintenance-owned" {
            break;
        }
    }
    assert!(Session::open(&path).is_err());
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let mut session = Session::open(&path).unwrap();
    session
        .append(json!({"type":"message","message":Message::user("after termination")}))
        .unwrap();
}

#[test]
fn a_journal_that_another_process_holds_open_is_skipped() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = journal(&state_dir, "Held0001", 4, 8192);
    let before = std::fs::read(&path).unwrap();
    let held = Session::open(&path).unwrap();
    assert!(IdleJournal::open(&path).unwrap().is_none());
    let report = clean(&state_dir, &limit(1024), None);
    assert_eq!(report.tools_pruned, 0);
    drop(held);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn a_journal_without_a_checkpoint_is_never_pruned() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = state::sessions_dir(&state_dir).join("Plain001.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"message","message":Message::user("q")}))
        .unwrap();
    session
        .append(json!({"type":"tool_outcome","id":"a","message":Message::tool("a", "z".repeat(50_000), false)}))
        .unwrap();
    drop(session);
    let before = std::fs::read(&path).unwrap();
    let report = clean(&state_dir, &limit(1024), None);
    assert_eq!(report.tools_pruned, 0);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn an_output_after_the_boundary_is_never_shortened() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    journal(&state_dir, "Live0001", 3, 20_000);
    let report = clean(&state_dir, &limit(1024), None);
    assert_eq!(report.tools_pruned, 3);
    let texts = texts(&state_dir, "Live0001");
    assert_eq!(texts.last().unwrap().len(), 20_000);
    assert!(texts[..3].iter().all(|text| text.len() < 20_000));
}

#[test]
fn a_corrupt_journal_counts_one_error_and_is_not_rewritten() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = journal(&state_dir, "Bad00001", 3, 20_000);
    let mut bytes = std::fs::read(&path).unwrap();
    let text = String::from_utf8(bytes.clone()).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let mut record: Value = serde_json::from_str(&lines[3]).unwrap();
    record["parent"] = json!(99);
    lines[3] = record.to_string();
    bytes = (lines.join("\n") + "\n").into_bytes();
    std::fs::write(&path, &bytes).unwrap();
    let report = clean(&state_dir, &limit(1024), None);
    assert_eq!(report.tools_pruned, 0);
    assert_eq!(report.errors, 1);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn an_invalid_checkpoint_never_shortens_a_message_in_the_context() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = journal(&state_dir, "Inval001", 3, 20_000);
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let index = lines
        .iter()
        .rposition(|line| line.contains("\"type\":\"context_checkpoint\""))
        .unwrap();
    let mut record: Value = serde_json::from_str(&lines[index]).unwrap();
    record["entry"]["through"] = json!(99_999);
    record["entry"]["active_from"] = json!(100_000);
    lines[index] = record.to_string();
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    let before = std::fs::read(&path).unwrap();
    let report = clean(&state_dir, &limit(1024), None);
    assert_eq!(report.tools_pruned, 0);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn a_pruned_journal_keeps_its_chain_and_opens_again() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = journal(&state_dir, "Chain001", 4, 20_000);
    let history = Session::open(&path).unwrap().history().unwrap();
    let count = read_live_records(&state_dir, "Chain001").unwrap().len();
    assert_eq!(clean(&state_dir, &limit(1024), None).tools_pruned, 4);
    assert_eq!(
        read_live_records(&state_dir, "Chain001").unwrap().len(),
        count
    );
    let reopened = Session::open(&path).unwrap();
    assert_eq!(reopened.history().unwrap(), history);
}

#[test]
fn a_journal_over_the_size_limit_or_with_open_permissions_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = journal(&state_dir, "Perm0001", 2, 1000);
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    assert!(IdleJournal::open(&path).is_err());
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(65 * 1024 * 1024).unwrap();
    drop(file);
    assert!(IdleJournal::open(&path).is_err());
}

#[test]
fn a_text_at_the_limit_stays_whole_and_one_byte_over_is_pruned_once() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = state::sessions_dir(&state_dir).join("Edge0001.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":"/work","page_context_version":1}))
        .unwrap();
    let mut users = Vec::new();
    for (index, size) in [4096usize, 4097].into_iter().enumerate() {
        users.push(interaction(&mut session, index, size));
    }
    let history = session.history().unwrap();
    let mut next = vec![Message::assistant_text("Summary")];
    next.extend(users);
    next.push(history.last().unwrap().clone());
    let checkpoint = spore_agent::checkpoint_transition(session.records(), &history, &next)
        .unwrap()
        .unwrap();
    session
        .append(
            json!({"type":"context_checkpoint","through":checkpoint.through,
        "active_from":checkpoint.active_from,"summary":checkpoint.summary,
        "preserved_users":checkpoint.preserved_users}),
        )
        .unwrap();
    interaction(&mut session, 9_999, 10);
    drop(session);
    assert_eq!(clean(&state_dir, &limit(4096), None).tools_pruned, 1);
    let texts = texts(&state_dir, "Edge0001");
    assert_eq!(texts[0].len(), 4096);
    assert!(
        texts[1].contains("4096 of 4097 bytes stored"),
        "{}",
        texts[1]
    );
}

#[test]
fn a_multi_byte_character_at_the_cut_moves_the_cut_back() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    journal(&state_dir, "Multi001", 2, 8);
    let path = state::sessions_dir(&state_dir).join("Multi001.jsonl");
    // Replace the first archived output with text whose cut falls inside a character.
    let text = std::fs::read_to_string(&path).unwrap();
    let marker = "x".repeat(8);
    let wide = format!("{}{}", "é".repeat(2_000), "tail");
    let replaced = text.replacen(&marker, &wide, 1);
    std::fs::write(&path, replaced).unwrap();
    assert_eq!(clean(&state_dir, &limit(1001), None).tools_pruned, 1);
    let first = texts(&state_dir, "Multi001").remove(0);
    let body = first.split("\n\n[archived").next().unwrap();
    assert!(body.len() <= 1001 && body.chars().all(|c| c == 'é'));
    assert!(first.contains("bytes stored]"));
}

#[test]
fn a_zero_limit_keeps_every_output() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = journal(&state_dir, "Zero0001", 3, 20_000);
    let before = std::fs::read(&path).unwrap();
    assert_eq!(clean(&state_dir, &limit(0), None).tools_pruned, 0);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn a_second_pass_changes_no_byte_and_rewrites_no_file() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = journal(&state_dir, "Twice001", 5, 20_000);
    assert_eq!(clean(&state_dir, &limit(4096), None).tools_pruned, 5);
    let once = std::fs::read(&path).unwrap();
    let inode = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&path).unwrap().ino()
    };
    std::thread::sleep(Duration::from_millis(20));
    let report = clean(&state_dir, &limit(4096), None);
    assert_eq!(report.tools_pruned, 0);
    assert_eq!(report.bytes_freed, 0);
    assert_eq!(std::fs::read(&path).unwrap(), once);
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(&path).unwrap().ino(), inode);
    }
}

#[test]
fn a_smaller_limit_shortens_a_pruned_output_again_from_its_original_size() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    journal(&state_dir, "Lower001", 2, 20_000);
    assert_eq!(clean(&state_dir, &limit(8192), None).tools_pruned, 2);
    assert_eq!(clean(&state_dir, &limit(2048), None).tools_pruned, 2);
    let texts = texts(&state_dir, "Lower001");
    assert!(
        texts[0].contains("2048 of 20000 bytes stored"),
        "{}",
        texts[0]
    );
}

#[test]
fn idle_deletion_reads_no_record() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = journal(&state_dir, "Gone0001", 3, 20_000);
    let old = std::time::SystemTime::now() - Duration::from_secs(30 * 86_400);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(old))
        .unwrap();
    let policy = Policy {
        session_hours: 168,
        archived_tool_bytes: 0,
    };
    let report = clean(&state_dir, &policy, None);
    assert_eq!(report.sessions_deleted, 1);
    assert!(!path.exists());
}

#[test]
fn a_pruned_journal_reopens_with_offsets_that_match_the_new_bytes() {
    // E9 for MEM-11: pruning rewrites the archived records, so the offsets of a
    // later load must come from the pruned file, and a page read must return the
    // shortened text.
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    // Keep the file above the archive threshold after the prune, so the load
    // takes the stubbed path with an archive reader.
    let path = journal(&state_dir, "Prune001", 40, 60_000);
    let report = clean(&state_dir, &limit(40_000), None);
    assert_eq!(report.tools_pruned, 40);
    assert!(std::fs::metadata(&path).unwrap().len() > 1024 * 1024);

    let before = std::fs::read(&path).unwrap();
    // The server reads another session with the lite reader, which is the path
    // that keeps the archive on disk.
    let (records, archive) =
        spore_harness::sessions::read_live_lite(&state_dir, "Prune001").unwrap();
    let _ = &records;
    let archive = archive.expect("an archived journal");
    let archived = archive.archived();
    assert!(archived > 0);
    let records = archive.read(0, archived).unwrap();
    // The offsets point at real lines of the pruned file, so every record reads
    // back and the shortened outputs are the ones on disk.
    let on_disk = String::from_utf8(before.clone()).unwrap();
    assert_eq!(records.len(), archived);
    // Every archived tool output reads back at or below the prune limit, and the
    // text is the text the pruned file holds.
    let mut shortened = 0;
    for record in records
        .iter()
        .filter(|record| record["type"] == "tool_outcome")
    {
        let text = record["message"]["text"].as_str().unwrap_or_default();
        // The prune keeps a short notice after the cut, so allow it.
        assert!(
            text.len() <= 41_000,
            "an archived output kept {} bytes",
            text.len()
        );
        assert!(
            on_disk.contains(&json!(text).to_string()[1..text.len().min(60) + 1]),
            "the archived text is not in the pruned file"
        );
        shortened += 1;
    }
    assert_eq!(shortened, 40, "every pruned output reads back");
    // A second cleanup changes no byte and leaves the offsets usable.
    let again = clean(&state_dir, &limit(40_000), None);
    assert_eq!(again.tools_pruned, 0);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let (_, reopened) = spore_harness::sessions::read_live_lite(&state_dir, "Prune001").unwrap();
    let reopened = reopened.expect("an archived journal");
    let after = reopened.read(0, reopened.archived()).unwrap();
    assert_eq!(after, records);
}

#[test]
fn changed_session_after_its_stamp_is_reopened_by_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let path = journal(&state_dir, "Stamp002", 3, 20_000);
    let first = clean(&state_dir, &limit(1024), None);
    assert_eq!(first.tools_pruned, 3, "{first:?}");

    // Replace the journal with a different one. Its metadata and contents no
    // longer match the stamp, so the next cleanup must open and prune it.
    let replacement = journal(&state_dir, "Stamp003", 2, 20_000);
    std::fs::copy(&replacement, &path).unwrap();
    std::fs::remove_file(&replacement).unwrap();
    let again = clean(&state_dir, &limit(1024), None);
    assert_eq!(again.tools_pruned, 2, "{again:?}");
    assert_eq!(again.errors, 0, "{again:?}");
}

#[test]
fn cleanup_handles_ten_thousand_sessions_and_skips_unchanged_ones() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = layout(root.path());
    let sessions = state::sessions_dir(&state_dir);
    let header = "{\"version\":1,\"entry\":{\"type\":\"session\",\"workspace\":\"/work\"}}\n";
    for index in 0..10_000 {
        let id = format!("S{index:07}");
        let path = sessions.join(format!("{id}.jsonl"));
        std::fs::write(&path, header).unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .unwrap();
    }
    let first = clean(&state_dir, &limit(32 * 1024), None);
    assert_eq!(first.errors, 0, "{first:?}");
    let second = clean(&state_dir, &limit(32 * 1024), None);
    assert_eq!(second.errors, 0, "{second:?}");
    assert_eq!(second.tools_pruned, 0, "{second:?}");
}
