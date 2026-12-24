use serde_json::json;
use spore_harness::pages;
use spore_models::{ImagePart, Message};

fn private_directory(path: &std::path::Path) {
    std::fs::create_dir_all(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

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

#[test]
fn nested_checkpoint_and_projection_images_use_canonical_session_references() {
    use spore_agent::SessionStore;
    use spore_harness::sessions::Session;

    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let root = tempfile::tempdir().unwrap();
    let session_id = "nested-images";
    let name = "screen.png";
    let label = format!("spore-session://{session_id}/{name}");
    let directory = root.path().join("sessions").join(session_id).join("images");
    private_directory(directory.parent().unwrap());
    private_directory(&directory);
    std::fs::write(directory.join(name), PNG).unwrap();
    let journal = root
        .path()
        .join("sessions")
        .join(format!("{session_id}.jsonl"));
    let mut session = Session::open(&journal).unwrap();

    let image = ImagePart::new("image/png", PNG, Some(&label)).unwrap();
    let encoded = image.data.clone();
    let hydrated = serde_json::to_value(Message::user("keep [Image 1]").with_image(image)).unwrap();

    session
        .append(json!({
            "type": "context_checkpoint",
            "through": 1,
            "active_from": 2,
            "summary": "Earlier work",
            "preserved_users": [hydrated.clone()]
        }))
        .unwrap();
    session
        .append(json!({
            "type": "pi_session",
            "identity": {"implementation": "rust-pi-v1"},
            "history_count": 1,
            "history_sha256": "00",
            "data": {"entries": [{"type": "compaction", "messages": [hydrated.clone()]}]}
        }))
        .unwrap();

    let text = std::fs::read_to_string(&journal).unwrap();
    assert!(
        !text.contains(&encoded),
        "nested image payload leaked into the journal"
    );
    assert_eq!(text.matches("\"data\":\"\"").count(), 2);
    assert_eq!(text.matches(&label).count(), 2);

    let records = session.records();
    assert_eq!(records[0]["preserved_users"][0]["images"][0]["data"], "");
    assert_eq!(
        records[1]["data"]["entries"][0]["messages"][0]["images"][0]["data"],
        ""
    );
}

#[test]
fn nested_image_stripping_keeps_workspace_images_and_refuses_foreign_sessions() {
    use spore_agent::SessionStore;
    use spore_harness::sessions::Session;

    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let root = tempfile::tempdir().unwrap();
    let session_id = "nested-validation";
    let name = "screen.png";
    let directory = root.path().join("sessions").join(session_id).join("images");
    private_directory(directory.parent().unwrap());
    private_directory(&directory);
    std::fs::write(directory.join(name), PNG).unwrap();
    let journal = root
        .path()
        .join("sessions")
        .join(format!("{session_id}.jsonl"));
    let mut session = Session::open(&journal).unwrap();

    let workspace = ImagePart::new("image/png", PNG, Some("shots/screen.png")).unwrap();
    let workspace_data = workspace.data.clone();
    session
        .append(json!({
            "type": "context_checkpoint",
            "through": 1,
            "active_from": 2,
            "summary": "Earlier work",
            "preserved_users": [Message::user("workspace").with_image(workspace)]
        }))
        .unwrap();
    assert_eq!(
        session.records()[0]["preserved_users"][0]["images"][0]["data"],
        workspace_data
    );

    let foreign = ImagePart::new(
        "image/png",
        PNG,
        Some(&format!("spore-session://other/{name}")),
    )
    .unwrap();
    assert!(
        session
            .append(json!({
                "type": "context_checkpoint",
                "through": 1,
                "active_from": 2,
                "summary": "Earlier work",
                "preserved_users": [Message::user("foreign").with_image(foreign)]
            }))
            .is_err()
    );
    let missing = ImagePart::new(
        "image/png",
        PNG,
        Some(&format!("spore-session://{session_id}/missing.png")),
    )
    .unwrap();
    assert!(
        session
            .append(json!({
                "type": "pi_session",
                "history_count": 1,
                "history_sha256": "00",
                "data": {"entries": [{"type": "compaction", "messages": [
                    Message::user("missing").with_image(missing)
                ]}]}
            }))
            .is_err()
    );
    assert_eq!(session.records().len(), 1);
}

#[test]
fn nested_image_canonicalization_keeps_large_records_below_the_write_limit() {
    use spore_agent::SessionStore;
    use spore_harness::sessions::Session;

    let root = tempfile::tempdir().unwrap();
    let session_id = "nested-large";
    let name = "large.png";
    let label = format!("spore-session://{session_id}/{name}");
    let directory = root.path().join("sessions").join(session_id).join("images");
    private_directory(directory.parent().unwrap());
    private_directory(&directory);
    let mut bytes = vec![0u8; 1_700_000];
    bytes[..8].copy_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    std::fs::write(directory.join(name), &bytes).unwrap();
    let journal = root
        .path()
        .join("sessions")
        .join(format!("{session_id}.jsonl"));
    let mut session = Session::open(&journal).unwrap();
    let image = ImagePart::new("image/png", &bytes, Some(&label)).unwrap();
    assert!(image.data.len() > 2 * 1024 * 1024);
    session
        .append(json!({
            "type": "pi_session",
            "history_count": 1,
            "history_sha256": "00",
            "data": {"entries": [{"type": "compaction", "messages": [
                Message::user("large [Image 1]").with_image(image)
            ]}]}
        }))
        .unwrap();
    assert!(std::fs::metadata(&journal).unwrap().len() < 2 * 1024 * 1024);
}
