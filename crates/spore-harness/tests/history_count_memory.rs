//! Counting the history size must not build the history text. This binary owns
//! the only global allocator it watches, so another test cannot change it.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
};

use spore_models::{ImagePart, Message};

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

fn history() -> Vec<Message> {
    let mut messages = Vec::new();
    for index in 0..40 {
        let mut message = Message::user(format!("{index} {}", "x".repeat(40 * 1024)));
        message.provider_data = Some(serde_json::json!([
            {"type": "reasoning", "encrypted_content": "e".repeat(8 * 1024)}
        ]));
        messages.push(message);
    }
    let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0];
    messages[0]
        .images
        .push(ImagePart::new("image/png", &png, None).unwrap());
    messages
}

#[test]
fn counting_a_two_megabyte_history_allocates_no_large_block() {
    let messages = history();
    let expected = serde_json::to_vec(&messages).unwrap().len();
    assert!(expected > 1_800_000, "the fixture must be about 2 MB");

    LARGEST.store(0, Ordering::Relaxed);
    let counted = spore_harness::memory::serialized_len(&messages);
    let largest = LARGEST.load(Ordering::Relaxed);

    assert_eq!(counted, expected);
    assert!(
        largest <= 64 * 1024,
        "counting allocated a block of {largest} bytes, which means the history text was built"
    );
}

#[test]
fn counting_an_empty_history_reports_the_bytes_of_an_empty_list() {
    let messages: Vec<Message> = Vec::new();
    assert_eq!(spore_harness::memory::serialized_len(&messages), 2);
}
