use serde_json::json;
use spore_agent::steering::validate_records;
use spore_harness::pages;

#[test]
fn steering_is_restored_with_its_prompt_without_creating_another_page() {
    let records = vec![
        json!({"type":"session","page_context_version":1}),
        json!({"type":"message","message":{"role":"user","text":"work"}}),
        json!({"type":"steering","prompt_id":2,"id":"one","text":"Preserve the interface"}),
        json!({"type":"message","message":{"role":"assistant","text":"done"}}),
    ];
    let history = pages::restore(&records).unwrap();
    assert_eq!(history.len(), 2);
    assert!(history[0].text.contains("Preserve the interface"));
    assert_eq!(pages::index(&records).len(), 1);
    let mut archived = records.clone();
    archived.push(json!({"type":"message","message":{"role":"user","text":"next interaction"}}));
    archived.push(json!({"type":"context_checkpoint","through":2,"active_from":5,"summary":"Keep the interface stable"}));
    let history = pages::restore(&archived).unwrap();
    assert!(
        !history
            .iter()
            .any(|message| message.text.contains("Preserve the interface"))
    );
    assert_eq!(pages::index(&archived).len(), 2);
    assert!(records[2]["text"].as_str().unwrap().contains("Preserve"));
}

#[test]
fn malformed_duplicate_cross_prompt_and_post_finish_records_fail_restore() {
    let first = json!({"type":"message","message":{"role":"user","text":"work"}});
    let steering = json!({"type":"steering","prompt_id":1,"id":"one","text":"Keep safe"});
    assert!(validate_records(&[first.clone(), steering.clone()]).is_ok());
    let mut forged = steering.clone();
    forged["approve"] = json!(true);
    assert!(pages::restore(&[first.clone(), forged]).is_err());
    assert!(pages::restore(&[first.clone(), steering.clone(), steering.clone()]).is_err());
    let mut wrong = steering.clone();
    wrong["prompt_id"] = json!(99);
    assert!(pages::restore(&[first.clone(), wrong]).is_err());
    assert!(
        pages::restore(&[
            first,
            json!({"type":"interaction_timing","prompt_id":1,"elapsed_ms":10}),
            steering
        ])
        .is_err()
    );
}
