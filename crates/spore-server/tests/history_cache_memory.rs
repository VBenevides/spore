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
    let root = tempfile::tempdir().unwrap();
    let (config, journal) = large_journal(root.path(), 300);
    let size = std::fs::metadata(&journal).unwrap().len();
    assert!(size > 8 * 1024 * 1024, "the fixture must be large: {size}");
    let app = Application::open(config, std::env::current_exe().unwrap(), Some("Dup00001"))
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
