//! Startup cleanup of a 40 MB idle journal must not hold the parsed journal.
//! This binary owns the only global allocator it counts.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
};

use serde_json::json;
use spore_agent::SessionStore;
use spore_harness::{
    sessions::Session,
    state,
    storage::{Policy, clean},
};
use spore_models::Message;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

struct Counting;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

// SAFETY: every method forwards to the system allocator and only adds a counter
// with no lock, so the reported addresses and alignment are unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller passes a valid layout.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        pointer
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller passes a pointer from `alloc` with this layout.
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller passes a pointer from `alloc` with this layout.
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
            let live = LIVE.fetch_add(size, Ordering::Relaxed) + size;
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        moved
    }
}

#[test]
fn cleaning_a_forty_megabyte_idle_journal_stays_under_twenty_megabytes() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = root.path().join("state");
    state::ensure_layout(&state_dir).unwrap();
    let path = state::sessions_dir(&state_dir).join("Big00001.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":"/work","page_context_version":1}))
        .unwrap();
    let mut users = Vec::new();
    // 400 interactions with a 100 KB tool output: about 40 MB on disk.
    for index in 0..400 {
        let user = Message::user(format!("question {index}"));
        users.push(user.clone());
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
            "message":Message::tool(&call, "x".repeat(100_000), false)}))
            .unwrap();
        session
            .append(json!({"type":"message","message":Message::assistant_text("answer")}))
            .unwrap();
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
    session
        .append(json!({"type":"message","message":Message::user("live")}))
        .unwrap();
    drop(session);
    drop(history);
    let size = std::fs::metadata(&path).unwrap().len();
    assert!(
        size > 38 * 1024 * 1024,
        "the fixture must be about 40 MB: {size}"
    );

    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let report = clean(
        &state_dir,
        &Policy {
            session_hours: 0,
            archived_tool_bytes: 32 * 1024,
        },
        None,
    );
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(baseline);

    assert_eq!(report.tools_pruned, 400, "{report:?}");
    assert!(
        peak < 20 * 1024 * 1024,
        "cleanup of a {size} byte journal grew the heap by {peak} bytes"
    );
}
