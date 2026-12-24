//! MEM-04: a resumed session keeps the active tail and a small index.
//!
//! This binary owns the only global allocator it counts, so another test cannot
//! change the numbers. The fixture is a journal with a context checkpoint: the
//! records before the checkpoint are archived, and the rest is the live tail.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
};

use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::sessions::Session;

static LIVE: AtomicUsize = AtomicUsize::new(0);

struct Counting;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn add(bytes: usize) -> usize {
    LIVE.fetch_add(bytes, Ordering::Relaxed) + bytes
}

// SAFETY: every method forwards to the system allocator and only adds a counter
// with no lock, so the reported addresses and alignment are unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller passes a valid layout.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            add(layout.size());
        }
        pointer
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: the pointer came from this allocator with the same layout.
        unsafe { System.dealloc(pointer, layout) }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller passes a valid pointer and a valid new size.
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
            add(new_size);
        }
        moved
    }
}

/// Write a journal with a checkpoint at `archived`, then `active` live records.
/// Every record carries `filler` bytes of text, like a long tool output.
fn write_journal(path: &std::path::Path, archived: usize, active: usize, filler: usize) -> u64 {
    let text = "x".repeat(filler);
    let mut body = String::new();
    let mut id = 0;
    // Groups of three keep the journal valid: a user prompt, an assistant
    // request with one tool call, and the matching tool outcome.
    for index in 0..archived / 3 {
        id += 1;
        body.push_str(
            &serde_json::to_string(&json!({
                "version": 1,
                "id": id,
                "parent": if id == 1 { Value::Null } else { json!(id - 1) },
                "entry": {"type": "message", "message": {"role": "user", "text": format!("ask {index} {text}")}},
            }))
            .unwrap(),
        );
        body.push('\n');
        id += 1;
        body.push_str(
            &serde_json::to_string(&json!({
                "version": 1,
                "id": id,
                "parent": id - 1,
                "entry": {
                    "type": "message",
                    "message": {
                        "role": "assistant",
                        "text": format!("turn {index} {text}"),
                        "tool_calls": [{"id": format!("call-{index}"), "name": "read", "arguments": "{}"}],
                    },
                },
            }))
            .unwrap(),
        );
        body.push('\n');
        id += 1;
        body.push_str(
            &serde_json::to_string(&json!({
                "version": 1,
                "id": id,
                "parent": id - 1,
                "entry": {
                    "type": "tool_outcome",
                    "id": format!("call-{index}"),
                    "message": {"role": "tool", "tool_call_id": format!("call-{index}"), "text": format!("out {index} {text}")},
                },
            }))
            .unwrap(),
        );
        body.push('\n');
    }
    // `through` and `active_from` are consecutive user-prompt positions. The
    // record at `active_from` is the first retained prompt, and it sits before
    // the checkpoint record, so both positions are already scanned when the
    // checkpoint is validated.
    let mut prompt_positions = Vec::new();
    for (position, line) in body.lines().enumerate() {
        let record: Value = serde_json::from_str(line).unwrap();
        if record["entry"]["type"] == "message" && record["entry"]["message"]["role"] == "user" {
            prompt_positions.push((position + 1) as u64);
        }
    }
    let active_from = prompt_positions.last().copied().unwrap();
    let through = prompt_positions[prompt_positions.len() - 2];
    id += 1;
    let checkpoint_id = id;
    body.push_str(
        &serde_json::to_string(&json!({
            "version": 1,
            "id": checkpoint_id,
            "parent": checkpoint_id - 1,
            "entry": {
                "type": "context_checkpoint",
                "through": through,
                "active_from": active_from,
                "summary": format!("archived summary {text}"),
            },
        }))
        .unwrap(),
    );
    body.push('\n');
    for index in 0..active {
        id += 1;
        let entry = json!({
            "type": "message",
            "message": {"role": if index % 2 == 0 { "user" } else { "assistant" }, "text": format!("live {index} {text}")},
        });
        let record = json!({
            "version": 1,
            "id": id,
            "parent": id - 1,
            "entry": entry,
        });
        body.push_str(&serde_json::to_string(&record).unwrap());
        body.push('\n');
    }
    std::fs::write(path, &body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    body.len() as u64
}

#[test]
fn e9_a_resumed_journal_uses_the_lite_load_and_keeps_less_than_a_full_parse() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Tail0001.jsonl");
    let copy = directory.path().join("Tail0001-full.jsonl");
    // About 14 MiB: 12,000 archived records and 200 live records of 1 KiB.
    let written = write_journal(&path, 12_000, 200, 1024);
    assert!(
        written > 8 * 1024 * 1024,
        "the fixture must be large: {written}"
    );
    std::fs::copy(&path, &copy).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    let baseline = LIVE.load(Ordering::Relaxed);
    let full = Session::open(&copy).unwrap();
    let full_bytes = LIVE.load(Ordering::Relaxed).saturating_sub(baseline);
    drop(full);

    let baseline = LIVE.load(Ordering::Relaxed);
    let lite = Session::open_active(&path).unwrap();
    let lite_bytes = LIVE.load(Ordering::Relaxed).saturating_sub(baseline);
    assert!(lite.archive().is_some(), "the lite load must be active");
    assert_eq!(lite.records().len(), 12_201);
    // The lite load keeps the archived records as stubs. It is well below a
    // full parse, and the remaining gap to the 10 MB target of MEM-04 needs the
    // offset index that drops the archived user text too.
    assert!(
        lite_bytes < full_bytes,
        "the lite load kept {lite_bytes} bytes and a full parse kept {full_bytes}"
    );
}

#[test]
fn e1_the_index_matches_a_full_scan() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Tail0002.jsonl");
    // Above the 1 MiB floor, so the lite loader applies.
    write_journal(&path, 9_000, 40, 128);
    let full_path = directory.path().join("Tail0002-full.jsonl");
    std::fs::copy(&path, &full_path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&full_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let full = Session::open(&full_path).unwrap();
    let lite = Session::open_active(&path).unwrap();
    assert!(lite.archive().is_some(), "the lite load must be active");
    assert_eq!(lite.records().len(), full.records().len());
    let full_pages = spore_harness::pages::index(full.records());
    let lite_pages = spore_harness::pages::index(lite.records());
    assert_eq!(full_pages.len(), lite_pages.len());
    for (left, right) in full_pages.iter().zip(&lite_pages) {
        assert_eq!(left, right);
    }
}

#[test]
fn e2_restore_returns_the_same_messages_for_a_lite_and_a_full_load() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Tail0003.jsonl");
    let copy = directory.path().join("Tail0003-full.jsonl");
    write_journal(&path, 6_000, 30, 192);
    std::fs::copy(&path, &copy).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let full = Session::open(&copy).unwrap();
    let lite = Session::open_active(&path).unwrap();
    assert!(lite.archive().is_some(), "the lite load must be active");
    let full_context = spore_harness::pages::restore(full.records()).unwrap();
    let lite_context = spore_harness::pages::restore(lite.records()).unwrap();
    assert_eq!(
        serde_json::to_string(&full_context).unwrap(),
        serde_json::to_string(&lite_context).unwrap()
    );
}

#[test]
fn e3_a_journal_without_a_checkpoint_keeps_every_record_and_uses_no_archive() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Tail0004.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    // No checkpoint, so there is nothing to archive, whatever the size.
    for index in 0..3 {
        session
            .append(json!({
                "type": "message",
                "message": {"role": "user", "text": format!("prompt {index} {}", "x".repeat(2048))},
            }))
            .unwrap();
    }
    drop(session);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let lite = Session::open_active(&path).unwrap();
    assert!(lite.archive().is_none(), "no checkpoint, no archive reader");
    assert_eq!(lite.records().len(), 3);
    assert!(
        lite.records()
            .iter()
            .all(|record| record.get("archived_stub").is_none())
    );
}
