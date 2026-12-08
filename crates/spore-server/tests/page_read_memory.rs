//! Reading one page must not copy the whole record list. This binary owns the
//! only global allocator it counts, so another test cannot change the numbers.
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

fn add(bytes: usize) {
    let live = LIVE.fetch_add(bytes, Ordering::Relaxed) + bytes;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

fn take(bytes: usize) {
    LIVE.fetch_sub(bytes, Ordering::Relaxed);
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
        // SAFETY: the caller passes a pointer from `alloc` with this layout.
        unsafe { System.dealloc(pointer, layout) };
        take(layout.size());
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller passes a pointer from `alloc` with this layout.
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            take(layout.size());
            add(size);
        }
        moved
    }
}

/// A journal of many user pages with long text, so a copy of the list is large
/// and one page stays small.
fn write_journal(path: &std::path::Path, workspace: &std::path::Path, pages: usize) -> u64 {
    let text = "x".repeat(32 * 1024);
    let mut body = String::new();
    let mut entries = vec![json!({
        "type": "session", "workspace": workspace, "page_context_version": 1,
    })];
    for index in 0..pages {
        entries.push(json!({
            "type": "message",
            "message": {"role": "user", "text": format!("{index} {text}")},
        }));
        entries.push(json!({
            "type": "message",
            "message": {"role": "assistant", "text": format!("answer {index}")},
        }));
    }
    for (index, entry) in entries.into_iter().enumerate() {
        let id = index + 1;
        let record = json!({
            "version": 1,
            "id": id,
            "parent": if id == 1 { Value::Null } else { json!(id - 1) },
            "entry": entry,
        });
        body.push_str(&serde_json::to_string(&record).unwrap());
        body.push('\n');
    }
    std::fs::write(path, &body).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    body.len() as u64
}

#[tokio::test]
async fn reading_one_page_does_not_copy_the_record_list() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let state_dir = root.path().join("state");
    let sessions = spore_harness::state::sessions_dir(&state_dir);
    std::fs::create_dir_all(&sessions).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for directory in [&state_dir, &sessions] {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    // About 9 MiB of journal over 300 pages.
    let written = write_journal(&sessions.join("Page0001.jsonl"), &workspace, 300);
    assert!(written > 8 * 1024 * 1024, "the fixture must be large");

    let app = Application::open(
        Config {
            workspace,
            state_dir,
            backend: "none".into(),
            delegation_enabled: false,
            ..Default::default()
        },
        std::env::current_exe().unwrap(),
        Some("Page0001"),
    )
    .await
    .unwrap();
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

    let send = |id: &str, method: &str, params: Value| {
        format!(
            "{}\n",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
    };
    write
        .write_all(
            send(
                "init",
                "initialize",
                json!({"version":spore_protocol::VERSION}),
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    loop {
        let line = lines.next_line().await.unwrap().unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        if value["id"] == "init" {
            assert!(value["error"].is_null(), "{value}");
            break;
        }
    }

    // Measure only the page read. The idle application lends its records.
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    write
        .write_all(
            send(
                "page",
                "read_interaction",
                json!({"index":null,"direction":0,"offset":0,"tail":false}),
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let reply = loop {
        let line = lines.next_line().await.unwrap().unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        if value["id"] == "page" {
            break value;
        }
    };
    let growth = PEAK.load(Ordering::Relaxed).saturating_sub(baseline);

    assert!(reply["error"].is_null(), "{reply}");
    assert_eq!(reply["result"]["total"], 300, "{reply}");
    // The records hold about 9 MiB, so a copy of the list would add that much.
    assert!(
        growth < 2 * 1024 * 1024,
        "reading one page grew the heap by {growth} bytes, which means the records were copied"
    );
    drop(write);
    drop(lines);
    let _ = task.await;
}
