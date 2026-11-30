use serde_json::json;
use spore_harness::pages::{index, page_bounds, restore};
#[test]
fn prompt_identity_comes_from_the_durable_record_and_not_metadata_or_chunks() {
    let records = vec![
        json!({"type":"session","page_context_version":1}),
        json!({"type":"draft","message":{"role":"user"}}),
        json!({"type":"message","message":{"role":"user","text":"界".repeat(9000)}}),
        json!({"type":"usage"}),
        json!({"type":"message","message":{"role":"assistant","text":"done"}}),
        json!({"type":"message","message":{"role":"user","text":"next"}}),
    ];
    let pages = index(&records);
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].prompt_id, 3);
    assert_eq!(pages[1].prompt_id, 6);
    assert_eq!(pages[0].archived, Some(false));
    assert_eq!(index(&records[..4])[0].prompt_id, pages[0].prompt_id);
    assert_eq!(index(&records[..4]).len(), 1);
    assert!(index(&records[..2]).is_empty());
}
#[test]
fn legacy_records_do_not_claim_a_known_archive_state() {
    let records = vec![
        json!({"type":"session"}),
        json!({"type":"message","message":{"role":"user","text":"old"}}),
    ];
    assert_eq!(index(&records)[0].archived, None);
}

#[test]
fn detached_btw_records_are_pages_but_never_enter_model_context() {
    let records = vec![
        json!({"type":"session","page_context_version":1}),
        json!({"type":"message","message":{"role":"user","text":"first"}}),
        json!({"type":"message","message":{"role":"assistant","text":"answer"}}),
        json!({"type":"btw_message","prompt":"side question","reply":"side answer"}),
        json!({"type":"message","message":{"role":"user","text":"second"}}),
    ];
    assert_eq!(
        page_bounds(&records),
        vec![(1, 3, false), (3, 4, true), (4, 5, false)]
    );
    let pages = index(&records);
    assert_eq!(pages.len(), 3);
    assert_eq!(pages[1].prompt_id, 4);
    assert!(pages[1].detached);
    assert_eq!(pages[1].archived, Some(false));
    assert_eq!(pages[2].prompt_id, 5);
    let history = restore(&records).unwrap();
    assert_eq!(history.len(), 3);
    assert!(history.iter().all(|message| !message.text.contains("side")));
}

#[test]
fn checkpoints_ignore_detached_page_anchors() {
    let records = vec![
        json!({"type":"session","page_context_version":1}),
        json!({"type":"message","message":{"role":"user","text":"first"}}),
        json!({"type":"message","message":{"role":"assistant","text":"answer"}}),
        json!({"type":"btw_message","prompt":"side question","reply":"side answer"}),
        json!({"type":"message","message":{"role":"user","text":"second"}}),
        json!({"type":"context_checkpoint","through":2,"active_from":5,"summary":"retained facts"}),
    ];
    assert_eq!(index(&records)[0].archived, Some(true));
    assert_eq!(index(&records)[1].archived, Some(false));
    let history = restore(&records).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].role, "assistant");
    assert_eq!(history[1].text, "second");
}
