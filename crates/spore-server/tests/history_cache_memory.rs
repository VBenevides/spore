//! While a turn owns the application, the server keeps no second copy of the
//! records: it holds the page list and the record count, and a display read
//! loads the confirmed records from disk for one reply and drops them. This
//! binary counts the heap, so a permanent copy cannot come back unnoticed.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
};

use serde_json::{Value, json};
use spore_harness::{application::Application, config::Config};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

/// The heap counter is global to this binary, so tests that run together would
/// count each other's allocations. Each test holds this lock for its whole run.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
type Writer = tokio::io::WriteHalf<tokio::io::DuplexStream>;

async fn request(
    write: &mut Writer,
    lines: &mut Lines,
    id: &str,
    method: &str,
    params: Value,
) -> Value {
    write
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    loop {
        let value: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        if value["id"] == id {
            return value;
        }
    }
}

/// Run the server against `state_dir` and return its pipes.
async fn serve(
    root: &std::path::Path,
    config: Config,
    resume: Option<&str>,
) -> (
    Writer,
    Lines,
    tokio::task::JoinHandle<std::io::Result<Option<String>>>,
) {
    let app = Application::open(config, std::env::current_exe().unwrap(), resume)
        .await
        .unwrap();
    let (client, server) = tokio::io::duplex(1 << 16);
    let (read, write) = tokio::io::split(server);
    let task = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let init = request(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":spore_protocol::VERSION}),
    )
    .await;
    assert!(init["error"].is_null(), "{init}");
    let session = init["result"]["state"]["session"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let _ = (root, session);
    (write, lines, task)
}

/// A journal of `count` pages with a scripted turn that waits on the provider,
/// so the application is owned by the turn during the whole measurement.
fn large_journal(root: &std::path::Path, count: usize) -> (Config, std::path::PathBuf) {
    let workspace = root.join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    let path = root.join("source.jsonl");
    let mut session = spore_harness::sessions::Session::create_new(&path).unwrap();
    use spore_agent::SessionStore;
    session
        .append(json!({"type":"session","workspace":workspace,"page_context_version":1}))
        .unwrap();
    for index in 0..count {
        session
            .append(json!({"type":"message","message":{"role":"user","text":format!("{index} {}", "q".repeat(40 * 1024))}}))
            .unwrap();
        session
            .append(
                json!({"type":"message","message":{"role":"assistant","text":format!("a{index}")}}),
            )
            .unwrap();
    }
    drop(session);
    // Copy it under the session id the server will resume.
    let sessions = spore_harness::state::sessions_dir(&root.join("state"));
    std::fs::create_dir_all(&sessions).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.join("state"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let target = sessions.join("Dup00001.jsonl");
    std::fs::copy(&path, &target).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let script = root.join("script.json");
    let steps = vec![spore_models::scripted::Step {
        reply: spore_models::Reply {
            text: "done".into(),
            ..Default::default()
        },
        delay_ms: 30_000,
        ..Default::default()
    }];
    std::fs::write(&script, serde_json::to_vec(&steps).unwrap()).unwrap();
    let config = Config {
        workspace,
        state_dir: root.join("state"),
        script: Some(script),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    (config, target)
}

#[tokio::test]
async fn a_running_turn_keeps_no_second_record_copy() {
    let _serial = SERIAL.lock().await;
    let root = tempfile::tempdir().unwrap();
    let (config, journal) = large_journal(root.path(), 300);
    let size = std::fs::metadata(&journal).unwrap().len();
    assert!(size > 8 * 1024 * 1024, "the fixture must be large: {size}");
    let app = Application::open(config, std::env::current_exe().unwrap(), Some("Dup00001"))
        .await
        .unwrap();
    // The application holds one copy of its records. Measure that baseline so a
    // second copy in the server shows up against it.
    let loaded = LIVE.load(Ordering::Relaxed);
    let (client, server) = tokio::io::duplex(1 << 16);
    let (read, write) = tokio::io::split(server);
    let task = tokio::spawn(spore_server::serve(
        app,
        read,
        write,
        CancellationToken::new(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let init = request(
        &mut write,
        &mut lines,
        "init",
        "initialize",
        json!({"version":spore_protocol::VERSION}),
    )
    .await;
    assert!(init["error"].is_null(), "{init}");
    // The server built its display state from the loaded application. A second
    // record copy would cost about one serialized journal here. The page list
    // costs a small fraction of that.
    let after_init = LIVE.load(Ordering::Relaxed).saturating_sub(loaded);
    assert!(
        after_init < size as usize / 2,
        "the display state added {after_init} bytes for a {size} byte journal"
    );

    // Start a turn that waits on the provider, so the application is owned by
    // the task. The server now holds only the page list and the count.
    let started = request(
        &mut write,
        &mut lines,
        "start",
        "prompt",
        json!({"text":"go"}),
    )
    .await;
    assert!(started["error"].is_null(), "{started}");

    // A display read during the turn returns the journal, not a stub. The read
    // owns a copy for one reply. A server that kept its own copy would keep it
    // after the reply, so the retained size after the reply is the measure.
    let baseline = LIVE.load(Ordering::Relaxed);
    let mut peak = baseline;
    for (id, index) in [("page", 3usize), ("again", 5)] {
        PEAK.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
        let page = request(
            &mut write,
            &mut lines,
            id,
            "read_interaction",
            json!({"index":index,"direction":0,"offset":0,"tail":false}),
        )
        .await;
        assert!(page["error"].is_null(), "{page}");
        assert!(
            page["result"]["text"].as_str().unwrap().contains("qqqq"),
            "the display read lost its text"
        );
        peak = peak.max(PEAK.load(Ordering::Relaxed));
    }
    let retained = LIVE.load(Ordering::Relaxed).saturating_sub(baseline);
    let transient = peak.saturating_sub(baseline);
    // Two reads of one page each. A retained record copy would hold the whole
    // journal, which is far above this allowance.
    assert!(
        retained < 2 * 1024 * 1024,
        "two display reads kept {retained} bytes after they replied"
    );
    // Each read parses the confirmed journal once and drops it. The journal is
    // about 12 MB, so the transient copy stays near a few times that size.
    assert!(
        transient < 4 * size as usize,
        "a display read used {transient} bytes for a {size} byte journal"
    );

    drop(write);
    drop(lines);
    let _ = task.await;
}

#[tokio::test]
async fn a_record_appended_during_a_turn_is_visible_to_the_next_read() {
    let _serial = SERIAL.lock().await;
    // E1: the turn owns the application, so a read must see what the journal
    // already holds. The server reads the confirmed records from disk.
    let root = tempfile::tempdir().unwrap();
    let (config, journal) = large_journal(root.path(), 4);
    let expected =
        spore_harness::sessions::read_live_records(&config.state_dir, "Dup00001").unwrap();
    let (mut write, mut lines, task) = serve(root.path(), config.clone(), Some("Dup00001")).await;
    let started = request(
        &mut write,
        &mut lines,
        "start",
        "prompt",
        json!({"text":"go"}),
    )
    .await;
    assert!(started["error"].is_null(), "{started}");

    // The turn owns the journal lock, so a second session handle is refused. A
    // direct append writes the same bytes through the open file, which is how
    // the turn adds a record while it runs.
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&journal)
            .unwrap();
        // Every record carries its own id. Chain the new record after the last.
        let last = std::fs::read_to_string(&journal)
            .unwrap()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count() as u64;
        let next = last + 1;
        let record = json!({"version":1,"id":next,"parent":next - 1,
            "entry":{"type":"message","message":{"role":"user","text":"while the turn runs"}}});
        writeln!(file, "{record}").unwrap();
    }

    let page = request(
        &mut write,
        &mut lines,
        "page",
        "read_interaction",
        json!({"index":expected.len().div_ceil(2),"direction":0,"offset":0,"tail":false}),
    )
    .await;
    assert!(page["error"].is_null(), "{page}");
    let text = page["result"]["text"].as_str().unwrap().to_owned();
    assert!(
        text.contains("while the turn runs"),
        "the read did not see the appended record: {text}"
    );
    drop(write);
    drop(lines);
    let _ = task.await;
}

#[tokio::test]
async fn an_empty_journal_replies_without_a_panic() {
    let _serial = SERIAL.lock().await;
    // E4: no pages yet. The page list is empty, and a read says so.
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir_all(&workspace).unwrap();
    let script = root.path().join("script.json");
    std::fs::write(&script, b"[]").unwrap();
    let config = Config {
        workspace,
        state_dir: root.path().join("state"),
        script: Some(script),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    let app_dir = root.path().join("state");
    std::fs::create_dir_all(&app_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&app_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let (mut write, mut lines, task) = serve(root.path(), config, None).await;
    let page = request(
        &mut write,
        &mut lines,
        "page",
        "read_interaction",
        json!({"index":0,"direction":0,"offset":0,"tail":false}),
    )
    .await;
    assert!(
        page["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("no interactions"),
        "{page}"
    );
    // `session_tree` without a session field never replies, so this case covers
    // the page read only.
    drop(write);
    drop(lines);
    let _ = task.await;
}

/// Write one journal under `state/sessions` with the given session id and text.
fn write_journal(root: &std::path::Path, session: &str, text: &str) -> std::path::PathBuf {
    let state = root.join("state");
    let sessions = spore_harness::state::sessions_dir(&state);
    std::fs::create_dir_all(&sessions).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = sessions.join(format!("{session}.jsonl"));
    let mut journal = spore_harness::sessions::Session::create_new(&path).unwrap();
    use spore_agent::SessionStore;
    journal
        .append(json!({"type":"session","workspace":root.join("work"),"page_context_version":1}))
        .unwrap();
    journal
        .append(json!({"type":"message","message":{"role":"user","text":text}}))
        .unwrap();
    journal
        .append(json!({"type":"message","message":{"role":"assistant","text":"ack"}}))
        .unwrap();
    drop(journal);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    path
}

#[tokio::test]
async fn a_session_switch_leaves_no_page_from_the_old_session() {
    let _serial = SERIAL.lock().await;
    // E3: switching sessions must not leave the old session's pages behind. The
    // branch and delete halves of this case run in `branching.rs` and
    // `session_trash.rs`.
    let root = tempfile::tempdir().unwrap();
    write_journal(root.path(), "Old00001", "OLD-MARKER prompt");
    write_journal(root.path(), "New00002", "NEW-MARKER prompt");
    let script = root.path().join("script.json");
    std::fs::write(&script, b"[]").unwrap();
    let config = Config {
        workspace: root.path().join("work"),
        state_dir: root.path().join("state"),
        script: Some(script),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    std::fs::create_dir_all(root.path().join("work")).unwrap();
    let (mut write, mut lines, task) = serve(root.path(), config, Some("Old00001")).await;
    let page = request(
        &mut write,
        &mut lines,
        "old",
        "read_interaction",
        json!({"index":0,"direction":0,"offset":0,"tail":false}),
    )
    .await;
    assert!(
        page["result"]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("OLD-MARKER"),
        "{page}"
    );
    let switched = request(
        &mut write,
        &mut lines,
        "switch",
        "resume",
        json!({"session":"New00002"}),
    )
    .await;
    assert!(switched["error"].is_null(), "{switched}");
    let page = request(
        &mut write,
        &mut lines,
        "new",
        "read_interaction",
        json!({"index":0,"direction":0,"offset":0,"tail":false}),
    )
    .await;
    let text = page["result"]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(text.contains("NEW-MARKER"), "{page}");
    assert!(
        !text.contains("OLD-MARKER"),
        "the old session stayed: {text}"
    );
    let tree = request(
        &mut write,
        &mut lines,
        "tree",
        "session_tree",
        json!({"session":"New00002"}),
    )
    .await;
    assert!(
        !tree.to_string().contains("OLD-MARKER"),
        "the tree shows the old session: {tree}"
    );
    drop(write);
    drop(lines);
    let _ = task.await;
}

#[test]
fn a_read_during_an_append_never_sees_a_torn_record() {
    let _serial = SERIAL.blocking_lock();
    // E5: a reader parses the journal while another task appends. Every read
    // succeeds, so no reply carries a half-written record.
    let root = tempfile::tempdir().unwrap();
    let journal = write_journal(root.path(), "Live0001", "start");
    let state = root.path().join("state");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let stop = stop.clone();
        let journal = journal.clone();
        std::thread::spawn(move || {
            use std::io::Write;
            let mut next = std::fs::read_to_string(&journal).unwrap().lines().count() as u64 + 1;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&journal)
                .unwrap();
            // The journal stays far below the 64 MiB session limit even when
            // the reader is starved of CPU, so a slow read never fails on size.
            let mut budget: usize = 16 * 1024 * 1024;
            while !stop.load(Ordering::Relaxed) && budget > 0 {
                budget = budget.saturating_sub(8192);
                let record = json!({"version":1,"id":next,"parent":next - 1,
                    "entry":{"type":"message","message":{"role":"assistant","text":"r".repeat(8192)}}});
                writeln!(file, "{record}").unwrap();
                next += 1;
                std::thread::yield_now();
            }
        })
    };
    let mut reads = 0;
    for _ in 0..40 {
        let (records, _) = spore_harness::sessions::read_live_lite(&state, "Live0001")
            .expect("a read during an append must parse");
        assert!(!records.is_empty());
        reads += 1;
        std::thread::yield_now();
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
    assert_eq!(reads, 40);
}
