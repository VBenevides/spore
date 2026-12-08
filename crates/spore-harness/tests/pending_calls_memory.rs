//! Checking for open tool calls must not copy the message payloads. This binary
//! owns the only global allocator it watches, so another test cannot change it.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
};

use serde_json::json;
use spore_agent::SessionStore;
use spore_harness::sessions::Session;
use spore_models::Message;

static LARGEST: AtomicUsize = AtomicUsize::new(0);

struct Watching;

#[global_allocator]
static ALLOCATOR: Watching = Watching;

// SAFETY: every method forwards to the system allocator and only records the
// largest request, so the reported addresses and alignment are unchanged.
unsafe impl GlobalAlloc for Watching {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LARGEST.fetch_max(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller passes a valid layout.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller passes a pointer from `alloc` with this layout.
        unsafe { System.dealloc(pointer, layout) }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        LARGEST.fetch_max(size, Ordering::Relaxed);
        // SAFETY: the caller passes a pointer from `alloc` with this layout.
        unsafe { System.realloc(pointer, layout, size) }
    }
}

#[test]
fn a_one_megabyte_provider_payload_is_not_copied_by_the_scan() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::open(&directory.path().join("session.jsonl")).unwrap();
    let mut message = Message::user("hello");
    message.provider_data = Some(json!([
        {"type": "reasoning", "encrypted_content": "e".repeat(1024 * 1024)}
    ]));
    session
        .append(json!({"type": "message", "message": message}))
        .unwrap();
    assert!(session.records()[0]["message"]["provider_data"].is_array());

    LARGEST.store(0, Ordering::Relaxed);
    session.require_complete_calls().unwrap();
    let largest = LARGEST.load(Ordering::Relaxed);

    assert!(
        largest < 64 * 1024,
        "the scan allocated a block of {largest} bytes, which means the payload was copied"
    );
}
