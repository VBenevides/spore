use spore_harness::{application::Application, attachments, config::Config};
use std::path::Path;
use std::time::{Duration, SystemTime};

const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01];
const JPEG: &[u8] = &[0xff, 0xd8, 0xff, 0xe0, 0x00];
const SESSION: &str = "session-one";

fn workspace() -> (tempfile::TempDir, Config) {
    let root = tempfile::tempdir().unwrap();
    let mut config = Config {
        workspace: root.path().to_path_buf(),
        state_dir: root.path().join("state"),
        ..Default::default()
    };
    config.read_only_roots = vec![root.path().join("reference")];
    (root, config)
}

fn write(root: &Path, relative: &str, bytes: &[u8]) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn private_directory(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn image_name() -> String {
    format!("{}.png", "a".repeat(64))
}

fn write_session_image(config: &Config, session: &str, name: &str, bytes: &[u8]) -> String {
    let directory = config.sessions_dir().join(session).join("images");
    private_directory(directory.parent().unwrap());
    private_directory(&directory);
    std::fs::write(directory.join(name), bytes).unwrap();
    format!("spore-session://{session}/{name}")
}

fn set_age(path: &Path, days: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60))
        .unwrap();
}

#[test]
fn a_workspace_image_loads_with_a_relative_label_and_matching_type() {
    let (root, config) = workspace();
    write(root.path(), "shots/screen.png", PNG);
    let part = attachments::load(&config, SESSION, "shots/screen.png").unwrap();
    assert_eq!(part.media_type, "image/png");
    assert_eq!(part.source.as_deref(), Some("shots/screen.png"));
    assert_eq!(part.bytes().unwrap(), PNG);
    let jpeg = attachments::load(
        &config,
        SESSION,
        root.path().join("shots/screen.png").to_str().unwrap(),
    );
    assert!(jpeg.is_ok());
}

#[test]
fn extension_and_payload_must_agree_and_only_images_are_accepted() {
    let (root, config) = workspace();
    write(root.path(), "wrong.png", JPEG);
    assert!(attachments::load(&config, SESSION, "wrong.png").is_err());
    write(root.path(), "notes.txt", b"hello");
    assert!(attachments::load(&config, SESSION, "notes.txt").is_err());
    write(root.path(), "no-extension", PNG);
    assert!(attachments::load(&config, SESSION, "no-extension").is_err());
    assert!(
        attachments::load(&config, SESSION, "")
            .unwrap_err()
            .to_string()
            .contains("invalid")
    );
    assert!(attachments::load(&config, SESSION, " shots/screen.png").is_err());
}

#[test]
fn escapes_symlinks_and_non_regular_files_are_refused() {
    let (root, config) = workspace();
    write(root.path(), "shots/screen.png", PNG);
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.png"), PNG).unwrap();
    for hostile in [
        "../../etc/passwd",
        "/etc/passwd",
        "../secret.png",
        "shots/../../outside.png",
    ] {
        assert!(
            attachments::load(&config, SESSION, hostile).is_err(),
            "{hostile} must be refused"
        );
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            outside.path().join("secret.png"),
            root.path().join("link.png"),
        )
        .unwrap();
        let result = attachments::load(&config, SESSION, "link.png");
        assert!(
            result.is_err() || result.unwrap().bytes().unwrap() == PNG,
            "a symlink must not read outside the workspace"
        );
    }
    assert!(attachments::load(&config, SESSION, ".").is_err());
}

#[test]
fn read_only_roots_are_allowed_and_the_size_limit_is_enforced() {
    let (root, config) = workspace();
    write(root.path(), "reference/figure.png", PNG);
    let part = attachments::load(&config, SESSION, "reference/figure.png").unwrap();
    assert_eq!(part.media_type, "image/png");
    let large = vec![0x89u8; spore_models::MAX_IMAGE_BYTES + 1];
    write(root.path(), "big.png", &large);
    assert!(attachments::load(&config, SESSION, "big.png").is_err());
}

#[test]
fn a_set_of_attachments_is_bounded_and_deduplicated() {
    let (root, config) = workspace();
    write(root.path(), "a.png", PNG);
    write(root.path(), "b.png", PNG);
    let paths = vec![
        "a.png".to_string(),
        "b.png".to_string(),
        "a.png".to_string(),
    ];
    let parts = attachments::load_all(&config, SESSION, &paths).unwrap();
    assert_eq!(parts.len(), 2);
    let too_many: Vec<String> = (0..=spore_models::MAX_IMAGES_PER_MESSAGE)
        .map(|index| format!("{index}.png"))
        .collect();
    assert!(attachments::load_all(&config, SESSION, &too_many).is_err());
    assert!(
        attachments::load_all(&config, SESSION, &[])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_cached_attachment_is_reused_only_while_the_file_is_unchanged() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("image.png");
    let bytes = [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3];
    std::fs::write(&path, bytes).unwrap();
    let config = spore_harness::config::Config {
        workspace: root.path().into(),
        ..Default::default()
    };
    let mut cache = spore_harness::attachments::Cache::new();
    let first = cache.load(&config, SESSION, "image.png").unwrap();
    let second = cache.load(&config, SESSION, "image.png").unwrap();
    assert_eq!(first.digest(), second.digest());

    std::thread::sleep(std::time::Duration::from_millis(10));
    std::fs::write(&path, [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 9]).unwrap();
    let third = cache.load(&config, SESSION, "image.png").unwrap();
    assert_ne!(first.digest(), third.digest());
}

#[test]
fn session_images_load_only_for_the_current_session() {
    let (_root, config) = workspace();
    let name = image_name();
    let label = write_session_image(&config, SESSION, &name, PNG);
    let part = attachments::load(&config, SESSION, &label).unwrap();
    assert_eq!(part.media_type, "image/png");
    assert_eq!(part.source.as_deref(), Some(label.as_str()));
    assert_eq!(part.bytes().unwrap(), PNG);

    let other = write_session_image(&config, "other-session", &name, PNG);
    assert!(
        attachments::load(&config, SESSION, &other).is_err(),
        "a label for another session must be refused"
    );
    assert!(attachments::load(&config, "other-session", &other).is_ok());
    assert!(attachments::load(&config, "other-session", &label).is_err());

    let mut cache = attachments::Cache::new();
    assert!(cache.load(&config, SESSION, &label).is_ok());
    assert!(cache.load(&config, "other-session", &label).is_err());
}

#[test]
fn session_image_labels_reject_traversal_absolute_and_hostile_names() {
    let (_root, config) = workspace();
    let name = image_name();
    let _ = write_session_image(&config, SESSION, &name, PNG);
    let long = format!("{}.png", "a".repeat(129));
    for hostile in [
        format!("spore-session://{SESSION}/../secret.png"),
        format!("spore-session://{SESSION}/a/b.png"),
        format!("spore-session://{SESSION}//etc/passwd"),
        format!("spore-session://{SESSION}/.."),
        format!("spore-session://../{name}"),
        format!("spore-session://bad session/{name}"),
        format!("spore-session://{SESSION}/bad\nname.png"),
        format!("spore-session://{SESSION}/{long}"),
        format!("spore-session://{SESSION}/.hidden.png"),
        format!("spore-session://{SESSION}/script.txt"),
    ] {
        assert!(
            attachments::load(&config, SESSION, &hostile).is_err(),
            "{hostile:?} must be refused"
        );
    }
}

#[test]
fn session_images_reject_symlinks_public_directories_and_oversized_files() {
    let (_root, config) = workspace();
    let name = image_name();
    let label = write_session_image(&config, SESSION, &name, PNG);
    let images = config.sessions_dir().join(SESSION).join("images");

    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.png"), PNG).unwrap();
        let link = images.join("linked.png");
        std::os::unix::fs::symlink(outside.path().join("secret.png"), &link).unwrap();
        assert!(
            attachments::load(
                &config,
                SESSION,
                &format!("spore-session://{SESSION}/linked.png")
            )
            .is_err()
        );

        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&images, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(attachments::load(&config, SESSION, &label).is_err());
        std::fs::set_permissions(&images, std::fs::Permissions::from_mode(0o700)).unwrap();

        // A symlinked session directory must not redirect the images path.
        let outside_session = tempfile::tempdir().unwrap();
        let outside_images = outside_session.path().join("images");
        private_directory(&outside_images);
        std::fs::write(outside_images.join(&name), PNG).unwrap();
        let linked_session = config.sessions_dir().join("linked-session");
        std::os::unix::fs::symlink(outside_session.path(), &linked_session).unwrap();
        assert!(
            attachments::load(
                &config,
                "linked-session",
                &format!("spore-session://linked-session/{name}")
            )
            .is_err()
        );
    }

    let oversized = std::fs::File::create(images.join("large.png")).unwrap();
    oversized
        .set_len(spore_models::MAX_IMAGE_BYTES as u64 + 1)
        .unwrap();
    assert!(
        attachments::load(
            &config,
            SESSION,
            &format!("spore-session://{SESSION}/large.png")
        )
        .is_err()
    );
}

#[test]
fn pruning_removes_old_images_keeps_recent_ones_and_never_follows_symlinks() {
    let root = tempfile::tempdir().unwrap();
    let sessions = root.path().join("sessions");
    let old = sessions.join("old").join("images");
    let recent = sessions.join("recent").join("images");
    let gone = sessions.join("gone").join("images");
    for directory in [&old, &recent, &gone] {
        private_directory(directory);
    }
    std::fs::write(old.join("old.png"), PNG).unwrap();
    std::fs::write(old.join("notes.txt"), b"keep").unwrap();
    set_age(&old.join("old.png"), 4);
    set_age(&old.join("notes.txt"), 4);
    std::fs::write(recent.join("recent.png"), PNG).unwrap();
    std::fs::write(gone.join("old.png"), PNG).unwrap();
    set_age(&gone.join("old.png"), 4);

    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("target.png");
    std::fs::write(&target, PNG).unwrap();
    set_age(&target, 4);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&target, old.join("link.png")).unwrap();
        let linked = sessions.join("linked").join("images");
        private_directory(linked.parent().unwrap());
        std::os::unix::fs::symlink(outside.path(), &linked).unwrap();
    }

    let removed = attachments::prune_session_images(&sessions);
    assert!(removed >= 2, "removed {removed}");
    assert!(!old.join("old.png").exists());
    assert!(old.join("notes.txt").is_file(), "non-images are kept");
    assert!(recent.join("recent.png").is_file(), "recent images stay");
    assert!(!gone.exists(), "an emptied images directory is removed");
    assert!(target.is_file(), "a symlink target is never deleted");
    #[cfg(unix)]
    {
        assert!(std::fs::symlink_metadata(old.join("link.png")).is_ok());
        assert!(std::fs::symlink_metadata(sessions.join("linked").join("images")).is_ok());
    }
}

#[test]
fn session_images_are_stripped_in_journals_and_rehydrated_on_history() {
    use serde_json::json;
    use spore_agent::SessionStore;
    use spore_harness::sessions::Session;
    use spore_models::{ImagePart, Message};

    let root = tempfile::tempdir().unwrap();
    let session_id = "canonical-one";
    let name = image_name();
    let label = format!("spore-session://{session_id}/{name}");
    let images = root.path().join("sessions").join(session_id).join("images");
    private_directory(images.parent().unwrap());
    private_directory(&images);
    std::fs::write(images.join(&name), PNG).unwrap();

    let path = root
        .path()
        .join("sessions")
        .join(format!("{session_id}.jsonl"));
    let mut session = Session::open(&path).unwrap();
    session
        .append(json!({"type":"session","workspace":root.path(),"page_context_version":1}))
        .unwrap();
    let image = ImagePart::new("image/png", PNG, Some(&label)).unwrap();
    let encoded = image.data.clone();
    let message = Message::user("look [Image 1]").with_image(image);
    session
        .append(json!({"type":"message","message":serde_json::to_value(&message).unwrap()}))
        .unwrap();

    let journal = std::fs::read_to_string(&path).unwrap();
    assert!(
        !journal.contains(&encoded),
        "base64 must not reach the journal"
    );
    assert!(journal.contains("\"data\":\"\""));
    assert!(journal.contains(&label));
    assert!(
        journal.len() < 4096,
        "record stays bounded: {}",
        journal.len()
    );

    let history = session.history().unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].text, "look [Image 1]");
    assert_eq!(history[0].images.len(), 1);
    assert_eq!(history[0].images[0].source.as_deref(), Some(label.as_str()));
    assert_eq!(history[0].images[0].bytes().unwrap(), PNG);

    std::fs::remove_file(images.join(&name)).unwrap();
    let pruned = session.history().unwrap();
    assert_eq!(pruned[0].text, "look [Image 1]");
    assert!(
        pruned[0].images.is_empty(),
        "a missing image part is dropped"
    );
}

#[test]
fn legacy_journals_use_their_sibling_image_directory_and_keep_embedded_images() {
    use serde_json::json;
    use spore_agent::SessionStore;
    use spore_harness::sessions::Session;
    use spore_models::{ImagePart, Message};

    let root = tempfile::tempdir().unwrap();
    let session_id = "legacy-one";
    let name = image_name();
    let label = format!("spore-session://{session_id}/{name}");
    let images = root.path().join(session_id).join("images");
    private_directory(images.parent().unwrap());
    private_directory(&images);
    std::fs::write(images.join(&name), PNG).unwrap();

    let path = root.path().join(format!("{session_id}.jsonl"));
    let mut session = Session::open(&path).unwrap();
    let image = ImagePart::new("image/png", PNG, Some(&label)).unwrap();
    let encoded = image.data.clone();
    session
        .append(json!({
            "type":"message",
            "message":serde_json::to_value(Message::user("[Image 1]").with_image(image)).unwrap()
        }))
        .unwrap();
    assert!(!std::fs::read_to_string(&path).unwrap().contains(&encoded));
    assert_eq!(session.history().unwrap()[0].images.len(), 1);

    // A journal that still embeds payload bytes keeps working unchanged.
    let embedded = ImagePart::new("image/png", PNG, Some("shots/embedded.png")).unwrap();
    let embedded_data = embedded.data.clone();
    session
        .append(json!({
            "type":"message",
            "message":serde_json::to_value(Message::user("embedded").with_image(embedded)).unwrap()
        }))
        .unwrap();
    let journal = std::fs::read_to_string(&path).unwrap();
    assert!(journal.contains(&embedded_data));
    let history = session.history().unwrap();
    assert_eq!(history[1].images.len(), 1);
    assert_eq!(history[1].images[0].data, embedded_data);
}

#[test]
fn appending_cross_session_or_missing_session_images_is_refused() {
    use serde_json::json;
    use spore_agent::SessionStore;
    use spore_harness::sessions::Session;
    use spore_models::{ImagePart, Message};

    let root = tempfile::tempdir().unwrap();
    let session_id = "append-one";
    let name = image_name();
    let images = root.path().join("sessions").join(session_id).join("images");
    private_directory(images.parent().unwrap());
    private_directory(&images);
    let path = root
        .path()
        .join("sessions")
        .join(format!("{session_id}.jsonl"));
    let mut session = Session::open(&path).unwrap();

    let message = |label: &str| {
        let image = ImagePart::new("image/png", PNG, Some(label)).unwrap();
        json!({
            "type":"message",
            "message":serde_json::to_value(Message::user("[Image 1]").with_image(image)).unwrap()
        })
    };
    assert!(
        session
            .append(message(&format!("spore-session://other/{name}")))
            .is_err()
    );
    assert!(
        session
            .append(message(&format!("spore-session://{session_id}/{name}")))
            .is_err(),
        "the referenced file must exist"
    );
    assert!(
        session
            .append(message(&format!("spore-session://{session_id}/../{name}")))
            .is_err()
    );
    std::fs::write(images.join(&name), PNG).unwrap();
    session
        .append(message(&format!("spore-session://{session_id}/{name}")))
        .unwrap();
}

#[tokio::test]
async fn application_attaches_images_for_the_current_session_and_exposes_state_dir() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let state = root.path().join("state");
    let config = Config {
        workspace: work,
        state_dir: state.clone(),
        backend: "none".into(),
        delegation_enabled: false,
        ..Default::default()
    };
    let mut app = Application::open(config.clone(), std::env::current_exe().unwrap(), None)
        .await
        .unwrap();
    let id = app.snapshot()["session"].as_str().unwrap().to_owned();
    let name = format!("{}.png", "b".repeat(64));
    let label = write_session_image(&config, &id, &name, PNG);
    assert_eq!(app.attach_images(&[label]).unwrap(), 1);

    let other = write_session_image(&config, "other-session", &name, PNG);
    assert!(app.attach_images(&[other]).is_err());

    assert_eq!(
        app.snapshot()["state_dir"],
        serde_json::json!(state.canonicalize().unwrap())
    );
    app.shutdown().await.unwrap();
}
