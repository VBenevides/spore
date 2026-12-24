//! Redaction of a large text must not build large temporary tables.
use base64::{Engine, engine::general_purpose::STANDARD};
use spore_harness::secrets::{REPLACEMENT, SecretFilter};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering::SeqCst},
};

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
struct Peak;
unsafe impl GlobalAlloc for Peak {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), SeqCst) + layout.size();
        PEAK.fetch_max(live, SeqCst);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), SeqCst);
        unsafe { System.dealloc(pointer, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Peak = Peak;

const SECRET: &str = "correct-horse-battery-staple";

// One test, so that no other test changes the counters.
#[test]
fn large_texts_are_redacted_with_little_extra_memory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(".env"), format!("API_KEY={SECRET}\n")).unwrap();
    let snapshot = SecretFilter::new(root.path().to_owned(), root.path().join("state"))
        .refresh()
        .unwrap();

    // Line breaks, backslashes and percent signs use both decoded forms.
    let clean = "plain text 100% sure\\n and a line\n".repeat(32_000);
    let encoded = STANDARD.encode(SECRET);
    let (head, tail) = encoded.split_at(10);
    let percent: String = SECRET.bytes().map(|byte| format!("%{byte:02x}")).collect();
    let secrets = format!("{clean}a {head}\n{tail} b {head}\\n{tail} c {percent} d {SECRET} e");
    let expected =
        format!("{clean}a {REPLACEMENT} b {REPLACEMENT} c {REPLACEMENT} d {REPLACEMENT} e");

    for (text, expected) in [(&clean, &clean), (&secrets, &expected)] {
        let before = LIVE.load(SeqCst);
        PEAK.store(before, SeqCst);
        let started = std::time::Instant::now();
        let output = snapshot.redact(text);
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        let extra = PEAK.load(SeqCst) - before;
        println!("REDACT input={} peak={extra} ms={elapsed:.3}", text.len());
        assert_eq!(&output, expected);
        assert!(extra < text.len() * 4, "{extra} bytes for {}", text.len());
    }
}
