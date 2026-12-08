use serde_json::json;
use spore_harness::pages;
use spore_models::{ImagePart, Message};

#[test]
fn checkpoint_uses_canonical_session_image_references() {
    let mut original = Message::user("Keep this instruction and its image.");
    original.images.push(ImagePart {
        media_type: "image/png".into(),
        data: String::new(),
        source: Some("spore-session://fixture/image.png".into()),
    });
    let mut hydrated = original.clone();
    hydrated.images[0].data = "rehydrated payload".into();
    let active = Message::user("Continue");
    let records = vec![
        json!({"type":"message","message":original}),
        json!({"type":"message","message":Message::assistant_text("Done")}),
        json!({"type":"message","message":active}),
        json!({"type":"context_checkpoint","through":1,"active_from":3,
            "summary":"Earlier work", "preserved_users":[hydrated]}),
    ];
    let restored = pages::restore(&records).unwrap();
    assert_eq!(restored[1], original);
    assert_eq!(restored[2], active);
    for field in ["text", "source", "media_type"] {
        let mut invalid = records.clone();
        if field == "text" {
            invalid[3]["preserved_users"][0]["text"] = json!("Changed instructions");
        } else {
            invalid[3]["preserved_users"][0]["images"][0][field] = json!("changed");
        }
        assert!(pages::restore(&invalid).is_err(), "{field}");
    }
    let mut external = records.clone();
    external[0]["message"]["images"][0]["source"] = json!("workspace.png");
    external[3]["preserved_users"][0]["images"][0]["source"] = json!("workspace.png");
    assert!(pages::restore(&external).is_err());
}

#[test]
fn a_checkpoint_may_omit_an_image_the_journal_still_references() {
    let image = |source: &str| ImagePart {
        media_type: "image/png".into(),
        data: String::new(),
        source: Some(source.into()),
    };
    let mut original = Message::user("Keep this instruction and its images.");
    original
        .images
        .push(image("spore-session://fixture/pruned.png"));
    original
        .images
        .push(image("spore-session://fixture/kept.png"));
    // Retention deleted the first file, so the checkpoint could only rehydrate
    // the second image. The text still has to be preserved exactly.
    let mut kept_only = original.clone();
    kept_only.images.remove(0);
    let active = Message::user("Continue");
    let records = vec![
        json!({"type":"message","message":original}),
        json!({"type":"message","message":Message::assistant_text("Done")}),
        json!({"type":"message","message":active}),
        json!({"type":"context_checkpoint","through":1,"active_from":3,
            "summary":"Earlier work", "preserved_users":[kept_only]}),
    ];
    let restored = pages::restore(&records).unwrap();
    assert_eq!(restored[1].text, "Keep this instruction and its images.");
    assert_eq!(restored[1].images.len(), 1);
    assert_eq!(
        restored[1].images[0].source.as_deref(),
        Some("spore-session://fixture/kept.png")
    );

    // An image the journal never had, an altered one, or a new order stays
    // rejected.
    let mut added = records.clone();
    added[3]["preserved_users"][0]["images"] =
        json!([{"media_type":"image/png","data":"","source":"spore-session://fixture/other.png"}]);
    assert!(pages::restore(&added).is_err());
    let mut reordered = records.clone();
    reordered[3]["preserved_users"][0]["images"] = json!([
        {"media_type":"image/png","data":"","source":"spore-session://fixture/kept.png"},
        {"media_type":"image/png","data":"","source":"spore-session://fixture/pruned.png"}
    ]);
    assert!(pages::restore(&reordered).is_err());
    let mut changed = records.clone();
    changed[3]["preserved_users"][0]["images"][0]["media_type"] = json!("image/jpeg");
    assert!(pages::restore(&changed).is_err());
}
