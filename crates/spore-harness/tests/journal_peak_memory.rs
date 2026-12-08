//! A large journal must not need a second copy of the whole file in memory.
//! The reader parses one line at a time, so its peak stays close to the size of
//! the records it keeps. This binary owns the only global allocator it counts,
//! so another test cannot change the numbers.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
};

use spore_agent::SessionStore;
use spore_harness::sessions::Session;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

struct Counting;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn add(bytes: usize) -> usize {
    let live = LIVE.fetch_add(bytes, Ordering::Relaxed) + bytes;
    PEAK.fetch_max(live, Ordering::Relaxed);
    live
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
        take(layout.size());
        // SAFETY: the pointer came from this allocator with the same layout.
        unsafe { System.dealloc(pointer, layout) }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller passes a valid pointer and a valid new size.
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            take(layout.size());
            add(new_size);
        }
        moved
    }
}

/// Write a journal of `records` valid records. Each record holds `filler` bytes
/// of text, so the file grows past any buffer the reader could keep.
fn write_journal(path: &std::path::Path, records: usize, filler: usize) -> u64 {
    let text = "x".repeat(filler);
    let mut body = String::new();
    for index in 1..=records {
        let entry = serde_json::json!({
            "type": "message",
            "message": {"role": "user", "text": format!("{index} {text}")},
        });
        let record = serde_json::json!({
            "version": 1,
            "id": index,
            "parent": if index == 1 { serde_json::Value::Null } else { serde_json::json!(index - 1) },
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
fn a_large_journal_never_needs_a_second_copy_of_the_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Peak0001.jsonl");
    // About 12 MiB of journal, split over 1200 records with long text.
    let written = write_journal(&path, 1200, 10 * 1024);
    assert!(written > 8 * 1024 * 1024, "the fixture must be large");

    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let session = Session::open(&path).unwrap();
    let retained = LIVE.load(Ordering::Relaxed).saturating_sub(baseline);
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(baseline);

    assert_eq!(session.records().len(), 1200);
    // Buffering the file adds its full size to the peak. One line at a time
    // keeps the extra allocation near the largest record instead.
    let extra = peak.saturating_sub(retained);
    assert!(
        extra < 1_048_576,
        "loading added {extra} bytes above the {retained} bytes it keeps, which means the journal was copied"
    );
}
