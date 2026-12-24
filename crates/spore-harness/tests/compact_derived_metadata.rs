//! MEM-04 E1: derived metadata agrees with a full scan, including reset and side pages.
use serde_json::json;
use spore_agent::SessionStore;
use spore_harness::{pages, sessions::Session};

#[test]
fn checkpoint_favorites_timing_usage_and_detached_pages_match_full_records() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Derived1.jsonl");
    let mut session = Session::create_new(&path).unwrap();
    for entry in [
        json!({"type":"message","message":{"role":"user","text":"first"}}),
        json!({"type":"message","message":{"role":"assistant","text":"reply"}}),
        json!({"type":"message","message":{"role":"user","text":"second"}}),
        json!({"type":"context_checkpoint","through":1,"active_from":3,
            "summary":"summary","context_tokens":42}),
        json!({"type":"btw_message","prompt":"side question","reply":"side answer"}),
        json!({"type":"page_favorite","prompt_id":1,"favorite":true}),
        json!({"type":"interaction_timing","prompt_id":1,"elapsed_ms":27,"status":"completed"}),
        json!({"type":"usage","usage":{"input_tokens":20,"output_tokens":3,
            "cache_read_tokens":2,"cache_write_tokens":1}}),
    ] {
        session.append(entry).unwrap();
    }
    let full = session.records().to_vec();
    let bytes = std::fs::read(&path).unwrap();
    assert!(session.archive_idle().unwrap());
    let indexed = pages::index_with_archive(session.records(), session.archive());
    assert_eq!(indexed, pages::index(&full));
    assert_eq!(indexed.len(), 3);
    assert!(indexed[0].favorite);
    assert!(indexed[2].detached);
    assert_eq!(
        pages::page_bounds(session.records()),
        pages::page_bounds(&full)
    );
    assert_eq!(pages::elapsed_ms(session.records(), 1).unwrap(), Some(27));
    assert_eq!(session.usage_totals(), (20, 3, 2, 1));
    assert_eq!(session.last_context_size(), Some((23, false)));
    assert_eq!(session.history().unwrap(), pages::restore(&full).unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    let through = session.record_count();
    session
        .append(json!({"type":"context_checkpoint_reset","through":through}))
        .unwrap();
    let reset_full = session.full_records().unwrap().into_owned();
    drop(session);
    let reset = Session::open_active(&path).unwrap();
    assert!(
        reset.archive().is_none(),
        "the reset restores the original history"
    );
    assert_eq!(pages::index(reset.records()), pages::index(&reset_full));
    assert_eq!(
        reset.history().unwrap(),
        pages::restore(&reset_full).unwrap()
    );
    assert_eq!(reset.usage_totals(), (20, 3, 2, 1));
    assert_eq!(reset.last_context_size(), None);
}
