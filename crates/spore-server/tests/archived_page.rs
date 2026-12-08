//! A server that resumed a large journal with a checkpoint holds its archived
//! records as stubs. A page that the user opens must still show the original
//! text, and the load must keep far less than the full parsed journal.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
};

use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::{application::Application, config::Config, sessions::Session};
use spore_models::{Message, ToolCall};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

/// The counters are process wide, so the tests that read them run one at a time.
/// A semaphore is awaited, so a guard never crosses an await point.
static SERIAL: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
    std::sync::OnceLock::new();

fn serial() -> std::sync::Arc<tokio::sync::Semaphore> {
    SERIAL
        .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(1)))
        .clone()
}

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

const INTERACTIONS: usize = 60;
const FILLER: usize = 32 * 1024;

fn journal(directory: &std::path::Path, workspace: &std::path::Path) {
    let sessions = spore_harness::state::sessions_dir(directory);
    std::fs::create_dir_all(&sessions).unwrap();
    let mut session = Session::create_new(&sessions.join("Arch0001.jsonl")).unwrap();
    session
        .append(json!({"type":"session","workspace":workspace,"page_context_version":1}))
        .unwrap();
    let mut users = Vec::new();
    for index in 0..INTERACTIONS {
        let prompt_id = session.records().len() + 1;
        let user = Message::user(format!("question {index}"));
        users.push(user.clone());
        session
            .append(json!({"type":"message","message":user}))
            .unwrap();
        let id = format!("call{index}");
        let mut call = Message::assistant_text("working");
        call.tool_calls.push(ToolCall {
            id: id.clone(),
            name: "bash".into(),
            arguments: json!({"command": format!("echo {index}")}),
        });
        session
            .append(json!({"type":"message","message":call}))
            .unwrap();
        session
            .append(json!({"type":"tool_intent","id":id,"name":"bash"}))
            .unwrap();
        session
            .append(json!({"type":"tool_outcome","id":id,
            "message":Message::tool(&id, format!("RESULT-{index} {}", "o".repeat(FILLER)), false)}))
            .unwrap();
        session
            .append(json!({"type":"message","message":Message::assistant_text(format!("answer {index}"))}))
            .unwrap();
        session.append(json!({"type":"interaction_timing","prompt_id":prompt_id,"elapsed_ms":5,"status":"completed"})).unwrap();
    }
    let history = session.history().unwrap();
    let mut next = vec![Message::assistant_text("Summary of the early work")];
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
        .append(json!({"type":"message","message":Message::user("live question")}))
        .unwrap();
}

async fn open(root: &std::path::Path, workspace: std::path::PathBuf) -> Application {
    Application::open(
        Config {
            workspace,
            state_dir: root.join("state"),
            backend: "none".into(),
            delegation_enabled: false,
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        Some("Arch0001"),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn an_archived_page_shows_its_original_text_and_the_load_stays_small() {
    let _serial = serial().acquire_owned().await.unwrap();
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    journal(&state, &workspace);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let sessions = spore_harness::state::sessions_dir(&state);
        std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let journal_path = spore_harness::state::sessions_dir(&state).join("Arch0001.jsonl");
    let size = std::fs::metadata(&journal_path).unwrap().len();
    assert!(size > 1024 * 1024, "the journal must clear the size floor");

    // What a full parse would keep, measured on the same file.
    let before = LIVE.load(Ordering::Relaxed);
    let full = Session::open_complete(&journal_path).unwrap();
    let full_bytes = LIVE.load(Ordering::Relaxed).saturating_sub(before);
    assert!(full.archive().is_none());
    drop(full);

    let before = LIVE.load(Ordering::Relaxed);
    let app = open(root.path(), workspace).await;
    let kept = LIVE.load(Ordering::Relaxed).saturating_sub(before);
    assert!(app.display_archive().is_some(), "the archive must be lite");
    assert!(
        kept * 2 < full_bytes,
        "the resumed session kept {kept} bytes, a full parse keeps {full_bytes}"
    );

    let (client, server) = tokio::io::duplex(1 << 20);
    let (read, write) = tokio::io::split(server);
    let task = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let ask = |id: &str, method: &str, params: Value| {
        format!(
            "{}\n",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
    };
    let init = ask(
        "init",
        "initialize",
        json!({"version":spore_protocol::VERSION}),
    );
    write.write_all(init.as_bytes()).await.unwrap();
    loop {
        let value: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        if value["id"] == "init" {
            break;
        }
    }
    // Read an archived page. Its tool result carries the original marker.
    let request = ask(
        "page",
        "read_interaction",
        json!({"index":5,"direction":0,"offset":0,"tail":false}),
    );
    write.write_all(request.as_bytes()).await.unwrap();
    let reply = loop {
        let value: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        if value["id"] == "page" {
            break value;
        }
    };
    assert!(reply["error"].is_null(), "{reply}");
    let text = reply["result"]["text"].as_str().unwrap();
    assert!(text.contains("question 5"), "{text}");
    assert!(
        text.contains("RESULT-5 "),
        "the archived tool result lost its text"
    );
    assert!(
        text.contains("echo 5"),
        "the archived tool call lost its command"
    );
    assert_eq!(reply["result"]["archived"], true);
    // The 32 KiB tool result fills the first chunk, so the answer sits in the
    // next one. Read it by the offset the reply names.
    let next = reply["result"]["next_offset"]
        .as_u64()
        .expect("a second chunk");
    let request = ask(
        "more",
        "read_interaction",
        json!({"index":5,"direction":0,"offset":next,"tail":false}),
    );
    write.write_all(request.as_bytes()).await.unwrap();
    let more = loop {
        let value: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        if value["id"] == "more" {
            break value;
        }
    };
    let text = more["result"]["text"].as_str().unwrap();
    assert!(
        text.contains("answer 5"),
        "the archived answer lost its text"
    );

    drop(write);
    drop(lines);
    let _ = task.await;
}

#[tokio::test]
async fn fifty_archived_reads_leave_the_heap_flat() {
    let _serial = serial().acquire_owned().await.unwrap();
    // E8 for MEM-11: every archived read parses the journal for one reply and
    // drops it. Fifty reads must not add up.
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for directory in [&state, &spore_harness::state::sessions_dir(&state)] {
            std::fs::create_dir_all(directory).unwrap();
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    journal(&state, &workspace);
    let app = open(root.path(), workspace).await;
    let (client, server) = tokio::io::duplex(1 << 20);
    let (read, write) = tokio::io::split(server);
    let task = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let ask = |id: &str, params: Value| {
        format!(
            "{}\n",
            json!({"jsonrpc":"2.0","id":id,"method":"read_interaction","params":params})
        )
    };
    write
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":"init","method":"initialize",
                    "params":{"version":spore_protocol::VERSION}})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    loop {
        let value: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        if value["id"] == "init" {
            break;
        }
    }
    // Read one archived page twice to settle any one-time growth.
    for id in ["warm", "warm2"] {
        write
            .write_all(ask(id, json!({"index":1,"direction":0,"offset":0,"tail":false})).as_bytes())
            .await
            .unwrap();
        loop {
            let value: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            if value["id"] == id {
                assert!(value["error"].is_null(), "{value}");
                break;
            }
        }
    }
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    for index in 0..50 {
        let id = format!("r{index}");
        let page = 1 + index % 5;
        write
            .write_all(
                ask(
                    &id,
                    json!({"index":page,"direction":0,"offset":0,"tail":false}),
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        loop {
            let value: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            if value["id"] == id {
                assert!(value["error"].is_null(), "{value}");
                break;
            }
        }
    }
    let growth = LIVE.load(Ordering::Relaxed).saturating_sub(baseline);
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(baseline);
    // The journal is about 2 MB. A retained copy per read would grow by that
    // much fifty times over.
    assert!(
        growth < 4 * 1024 * 1024,
        "fifty archived reads kept {growth} bytes"
    );
    assert!(
        peak < 8 * 1024 * 1024,
        "one archived read peaked at {peak} bytes over the baseline"
    );
    drop(write);
    drop(lines);
    let _ = task.await;
}
