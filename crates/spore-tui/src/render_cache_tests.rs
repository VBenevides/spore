use super::*;

fn key(id: &str, content: u64) -> RenderKey {
    RenderKey {
        id: id.into(),
        content,
        width: 80,
        expanded: true,
        colors: false,
        ascii: false,
        native: false,
        workspace: None,
        session_images: None,
    }
}

fn output(bytes: usize) -> Rc<RenderOutput> {
    Rc::new(RenderOutput {
        lines: vec![Line::raw("x".repeat(bytes))],
        attachments: Vec::new(),
        links: Vec::new(),
        header_rows: 0,
        pending_images: false,
        joins: Vec::new(),
        table_rows: Vec::new(),
    })
}

#[test]
fn cache_evicts_by_bytes_and_skips_oversized_outputs() {
    let cache = Blocks::default();
    let budget = 4096;
    for index in 0..100 {
        cache.cache_output(key(&index.to_string(), 0), output(1024), budget);
        assert!(cache.cache_usage().render_bytes <= budget);
    }
    assert!(cache.cache_usage().render_entries < 4);
    let before = cache.cache_usage().render_entries;
    cache.cache_output(key("too-large", 0), output(8192), budget);
    assert_eq!(cache.cache_usage().render_entries, before);
}

#[test]
fn streaming_revisions_replace_old_payloads_and_live_handles_remain_valid() {
    let cache = Blocks::default();
    let old = output(512);
    cache.cache_output(key("stream", 1), Rc::clone(&old), 4096);
    cache.cache_output(key("stream", 2), output(1024), 4096);
    assert_eq!(cache.cache_usage().render_entries, 1);
    assert_eq!(old.lines[0].to_string(), "x".repeat(512));
    // Image allocations and link targets are part of the same accounting.
    let image = RenderOutput {
        lines: Vec::new(),
        links: Vec::new(),
        header_rows: 0,
        pending_images: false,
        joins: Vec::new(),
        table_rows: Vec::new(),
        attachments: vec![NativeAttachment {
            key: "image".into(),
            line: 0,
            columns: 1,
            rows: 1,
            width: 1,
            height: 1,
            rgba: vec![0; 8192].into(),
        }],
    };
    assert!(image.retained_bytes() >= 8192);
    cache.cache_output(key("image", 0), Rc::new(image), 4096);
    assert_eq!(cache.cache_usage().render_entries, 1);
}
