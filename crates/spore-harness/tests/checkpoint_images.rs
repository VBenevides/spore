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
