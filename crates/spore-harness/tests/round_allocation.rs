//! One model round must not copy the history several times.
use serde_json::{Value, json};
use spore_agent::{Agent, ContextPass, SessionStore, Turn};
use spore_harness::context::ContextManager;
use spore_models::{Message, ModelError, ModelEvent, ModelInfo, Provider, Reply, Request};
use spore_policy::ToolPolicy;
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
};

static TOTAL: AtomicU64 = AtomicU64::new(0);
struct Counting;
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        TOTAL.fetch_add(layout.size() as u64, SeqCst);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        TOTAL.fetch_add(size.saturating_sub(layout.size()) as u64, SeqCst);
        unsafe { System.realloc(pointer, layout, size) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

struct Marks(Arc<std::sync::Mutex<Vec<(u64, std::time::Instant)>>>);
#[async_trait::async_trait]
impl Provider for Marks {
    fn model(&self) -> ModelInfo {
        ModelInfo {
            id: "m".into(),
            context_tokens: 2_000_000,
            output_tokens: 1000,
            tools: true,
        }
    }
    async fn stream(
        &self,
        request: Request,
        _: tokio::sync::mpsc::Sender<ModelEvent>,
        _: tokio_util::sync::CancellationToken,
    ) -> Result<Reply, ModelError> {
        drop(request);
        self.0
            .lock()
            .unwrap()
            .push((TOTAL.load(SeqCst), std::time::Instant::now()));
        Ok(Reply {
            text: "ok".into(),
            ..Default::default()
        })
    }
}

#[derive(Default)]
struct Memory(Vec<Value>);
impl SessionStore for Memory {
    fn append(&mut self, entry: Value) -> std::io::Result<()> {
        self.0.push(entry);
        Ok(())
    }
    fn records(&self) -> &[Value] {
        &self.0
    }
}

#[tokio::test]
async fn a_round_allocates_less_than_twice_the_history_size() {
    let marks = Arc::new(std::sync::Mutex::new(Vec::new()));
    let provider = Arc::new(Marks(marks.clone()));
    let agent = Agent::new(
        provider.clone(),
        vec![],
        Arc::new(spore_policy::fake::FakeEnvironment::default()),
        ToolPolicy::new(spore_policy::Mode::Act, Vec::<String>::new()),
    )
    .unwrap()
    .with_context(Arc::new(ContextManager::new(provider)) as Arc<dyn ContextPass>);
    let mut history = Vec::new();
    for n in 0..200 {
        history.push(Message::user(format!("question {n} {}", "u".repeat(1000))));
        history.push(Message::assistant_text("a".repeat(9000)));
    }
    let mut png = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
    png.resize(100_000, 7);
    let image = spore_models::ImagePart::new("image/png", &png, None).unwrap();
    for n in 0..20 {
        history[n * 20].images.push(image.clone());
    }
    let size = serde_json::to_vec(&history).unwrap().len() as u64;
    let mut store = Memory::default();
    for message in &history {
        store
            .append(json!({"type":"message","message":message}))
            .unwrap();
    }
    for _ in 0..6 {
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let before = (TOTAL.load(SeqCst), std::time::Instant::now());
        agent
            .run(
                Turn {
                    system: "s",
                    prompt: "go",
                    history: &mut history,
                    store: &mut store,
                },
                tx,
                Default::default(),
            )
            .await
            .unwrap();
        drain.await.unwrap();
        let at = *marks.lock().unwrap().last().unwrap();
        let bytes = at.0 - before.0;
        let ms = at.1.duration_since(before.1).as_secs_f64() * 1000.0;
        println!("ALLOC history={size} bytes={bytes} ms={ms:.3}");
        assert!(bytes < size * 2, "{bytes} bytes for a history of {size}");
    }
}
