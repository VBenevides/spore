//! MEM-04 E9: retained records and the index must fit in ten megabytes.
//! This binary has one test so other tests cannot change the allocator count.
use serde_json::{Value, json};
use spore_agent::SessionStore;
use spore_harness::sessions::Session;
use std::{
    alloc::{GlobalAlloc, Layout, System},
    io::{BufWriter, Write},
    sync::atomic::{AtomicUsize, Ordering},
};

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn allocated(bytes: usize) {
    let live = LIVE.fetch_add(bytes, Ordering::Relaxed) + bytes;
    PEAK.fetch_max(live, Ordering::Relaxed);
}
struct Counting;
#[global_allocator]
static ALLOCATOR: Counting = Counting;

// SAFETY: allocation and alignment are delegated unchanged to System.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller supplies a valid layout.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            allocated(layout.size());
        }
        pointer
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller supplies an allocation and its original layout.
        unsafe { System.dealloc(pointer, layout) };
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller supplies a live allocation and a valid new size.
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
            allocated(size);
        }
        moved
    }
}

fn fixture(path: &std::path::Path) {
    let file = std::fs::File::create(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .unwrap();
    }
    let mut writer = BufWriter::new(file);
    let text = "x".repeat(1024);
    let mut id = 0;
    let mut append = |entry: Value| {
        id += 1;
        serde_json::to_writer(
            &mut writer,
            &json!({
                "version": 1, "id": id,
                "parent": if id == 1 { Value::Null } else { json!(id - 1) },
                "entry": entry,
            }),
        )
        .unwrap();
        writer.write_all(b"\n").unwrap();
    };
    // Valid user/assistant pairs. The last user prompt remains active.
    for index in 0..18_000 {
        append(json!({"type":"message", "message": {
            "role":"user", "text":format!("prompt {index} {text}")
        }}));
        append(json!({"type":"message", "message": {
            "role":"assistant", "text":format!("reply {index} {text}")
        }}));
    }
    append(json!({"type":"context_checkpoint", "through":35_997,
        "active_from":35_999, "summary":"archived summary"}));
    for index in 0..100 {
        append(json!({"type":"message", "message": {
            "role": if index % 2 == 0 { "user" } else { "assistant" },
            "text":format!("active {index} {text}")
        }}));
    }
    writer.flush().unwrap();
}

#[test]
fn e9_a_forty_megabyte_journal_retains_less_than_ten_megabytes() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Compact1.jsonl");
    fixture(&path);
    let serialized = std::fs::metadata(&path).unwrap().len();
    assert!(
        (40_000_000..64 * 1024 * 1024).contains(&serialized),
        "fixture bytes: {serialized}"
    );
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let session = Session::open_active(&path).unwrap();
    let retained = LIVE.load(Ordering::Relaxed).saturating_sub(before);
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(before);
    assert!(
        session.archive().is_some(),
        "the archive reader must be active"
    );
    assert_eq!(session.records().len(), 36_101);
    eprintln!(
        "MEM-04 E9: journal={serialized} bytes, retained={retained} bytes, peak={peak} bytes"
    );
    assert!(
        peak < retained * 2 + 2 * 1024 * 1024,
        "load peak {peak} must stay near retained index and tail {retained}"
    );
    assert!(
        peak < serialized as usize,
        "load must not retain the whole journal"
    );
    assert!(
        retained < 10_000_000,
        "MEM-04 E9: journal={serialized} bytes, retained={retained} bytes, required<10000000 bytes"
    );
}
