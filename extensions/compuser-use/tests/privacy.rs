use computer_use_core::{privacy::*, *};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    time::{Duration, Instant},
};

#[test]
fn e1_runtime_rejects_wrong_owner_permissions_symlinks_and_traversal() {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(PrivateDirectory::open(root.path()).is_ok());
    let owner = unsafe { libc::geteuid() };
    assert!(validate_owner(owner.wrapping_add(1), 0o700).is_err());
    for mode in [0o777, 0o755, 0o770, 0o000] {
        fs::set_permissions(root.path(), fs::Permissions::from_mode(mode)).unwrap();
        assert!(PrivateDirectory::open(root.path()).is_err());
    }
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let parent = tempfile::tempdir().unwrap();
    symlink(root.path(), parent.path().join("link")).unwrap();
    assert!(PrivateDirectory::open(&parent.path().join("link")).is_err());
    assert!(PrivateDirectory::open(&parent.path().join("link/.")).is_err());
    assert!(PrivateDirectory::open(&root.path().join("../")).is_err());
}

#[test]
fn e2_same_owner_peers_connect_and_other_owners_are_rejected() {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let private = PrivateDirectory::open(root.path()).unwrap();
    let listener = private.listen("engine.sock").unwrap();
    assert_eq!(
        fs::metadata(root.path().join("engine.sock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let client = private.connect("engine.sock").unwrap();
    let server = listener.accept().unwrap();
    assert!(server.peer_addr().is_ok());
    drop(client);
    let owner = unsafe { libc::geteuid() };
    assert!(validate_peer_uid(owner.wrapping_add(1), owner).is_err());
    fs::set_permissions(
        root.path().join("engine.sock"),
        fs::Permissions::from_mode(0o666),
    )
    .unwrap();
    assert!(private.connect("engine.sock").is_err());
    fs::set_permissions(
        root.path().join("engine.sock"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert!(
        private.listen("engine.sock").is_err(),
        "do not replace a live listener"
    );
}

#[test]
fn e3_private_payloads_and_error_messages_do_not_enter_audit_or_default_artifacts() {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let directory = PrivateDirectory::open(root.path()).unwrap();
    let now = Instant::now();
    let mut audit = Audit::new(16).unwrap();
    for source in [
        "AX_SECRET",
        "TYPED_SECRET",
        "SCREENSHOT_SECRET",
        "OCR_SECRET",
        "CLIPBOARD_SECRET",
        "ERROR_SECRET",
    ] {
        assert!(
            directory
                .retain(false, source.as_bytes(), now + Duration::from_secs(1), now)
                .unwrap()
                .is_none()
        );
        let mut error = EngineError::outcome_unknown(source.into(), 0);
        error.message = source.into();
        error.recovery = source.into();
        let result: Result<(), _> = audit.execute(source, source, true, || Err(error));
        assert!(result.is_err());
    }
    let records: Vec<_> = audit.drain().collect();
    let encoded = serde_json::to_string(&records).unwrap();
    for source in [
        "AX_SECRET",
        "TYPED_SECRET",
        "SCREENSHOT_SECRET",
        "OCR_SECRET",
        "CLIPBOARD_SECRET",
        "ERROR_SECRET",
    ] {
        assert!(!encoded.contains(source));
    }
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    assert_eq!(records.len(), 6);
    assert!(records.iter().all(|record| record.allowed
        && !record.request_hash.is_empty()
        && !record.target_hash.is_empty()));
}

fn capture_call() -> ValidatedCall {
    let now = Instant::now();
    let request = Request::Observe(serde_json::from_value(json!({"operation":"state","session_id":"ses_fixture","target":{"window_id":"win_fixture"},"include":{"screenshot":true}})).unwrap());
    validate(request, "1.0", now, now).unwrap()
}

#[test]
fn e4_capture_and_remote_export_are_separate_trusted_permissions() {
    let call = capture_call();
    let mut dispatched = 0;
    for (capture, export, remote, allowed) in [
        (false, false, false, false),
        (false, true, true, false),
        (true, false, false, true),
        (true, false, true, false),
        (true, true, true, true),
    ] {
        let policy = CapturePolicy {
            local_capture: capture,
            remote_image_export: export,
        };
        let previous = dispatched;
        if policy.check(&call, remote).is_ok() {
            dispatched += 1;
        }
        assert_eq!(dispatched - previous, usize::from(allowed));
    }
}

#[test]
fn e5_artifacts_expire_privately_cleanup_repeats_and_preserves_replacements() {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let directory = PrivateDirectory::open(root.path()).unwrap();
    let now = Instant::now();
    let artifact = directory
        .retain(true, b"private bytes", now + Duration::from_secs(1), now)
        .unwrap()
        .unwrap();
    let path = artifact.path();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!artifact.expire(now).unwrap());
    assert!(artifact.expire(now + Duration::from_secs(1)).unwrap());
    artifact.cleanup().unwrap();
    assert!(!path.exists());
    let artifact = directory
        .retain(true, b"x", now + Duration::from_secs(1), now)
        .unwrap()
        .unwrap();
    let path = artifact.path();
    fs::remove_file(&path).unwrap();
    symlink("/etc/passwd", &path).unwrap();
    assert!(artifact.cleanup().is_err());
    drop(artifact);
    assert!(
        fs::symlink_metadata(&path).is_err(),
        "descriptor closes after drop"
    );
    assert_eq!(
        fs::read_dir(root.path()).unwrap().count(),
        1,
        "replacement survives cleanup"
    );
    assert!(directory.retain(true, b"x", now, now).is_err());
    assert!(
        directory
            .retain(
                true,
                &vec![0; MAX_FRAME_BYTES + 1],
                now + Duration::from_secs(1),
                now
            )
            .is_err()
    );
    assert!(PrivateDirectory::open(&root.path().join("missing")).is_err());
    let moved = tempfile::tempdir().unwrap();
    // The existing descriptor still points to the owned directory after a rename.
    fs::rename(root.path(), moved.path().join("runtime")).unwrap();
    let artifact = directory
        .retain(true, b"x", now + Duration::from_secs(1), now)
        .unwrap()
        .unwrap();
    artifact.cleanup().unwrap();
}

#[test]
fn e5_listener_cleanup_is_idempotent_and_does_not_remove_replacements() {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let directory = PrivateDirectory::open(root.path()).unwrap();
    let listener = directory.listen("first.sock").unwrap();
    listener.cleanup().unwrap();
    listener.cleanup().unwrap();
    let listener = directory.listen("second.sock").unwrap();
    let path = root.path().join("second.sock");
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"replacement").unwrap();
    assert!(listener.cleanup().is_err());
    drop(listener);
    assert_eq!(fs::read(path).unwrap(), b"replacement");
}

#[test]
fn e6_full_audit_and_oversized_metadata_prevent_dispatch_without_an_external_sink() {
    assert!(Audit::new(0).is_err());
    assert!(Audit::new(257).is_err());
    let mut audit = Audit::new(1).unwrap();
    let mut dispatches = 0;
    audit
        .execute("req", "win", true, || {
            dispatches += 1;
            Ok(())
        })
        .unwrap();
    assert!(
        audit
            .execute("req2", "win", true, || {
                dispatches += 1;
                Ok(())
            })
            .is_err()
    );
    assert_eq!(dispatches, 1);
    // No external sink is invoked. Emergency-stop integration belongs to CU-S02.
    assert_eq!(audit.drain().count(), 1);
    let denied: Result<(), _> = audit.execute("req", "win", false, || {
        dispatches += 1;
        Ok(())
    });
    assert!(denied.is_err());
    assert_eq!(dispatches, 1);
    assert_eq!(audit.counters.policy_denied_total, 1);
    audit.drain().count();
    assert!(
        audit
            .execute(&"x".repeat(129), "win", true, || {
                dispatches += 1;
                Ok(())
            })
            .is_err()
    );
    assert_eq!(dispatches, 1);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _: Result<(), _> =
            audit.execute("panic_req", "win", true, || panic!("fixture backend panic"));
    }));
    assert!(outcome.is_err());
    let records: Vec<_> = audit.drain().collect();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].dispatched, Dispatched::Unknown(Unknown::Outcome));
    assert_eq!(records[0].status, Some(ErrorCode::OutcomeUnknown));
}

#[test]
fn e7_network_endpoints_traversal_and_foreign_socket_links_are_not_transport_options() {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let directory = PrivateDirectory::open(root.path()).unwrap();
    for name in [
        "tcp://0.0.0.0:9000",
        "../other.sock",
        "/tmp/other.sock",
        ".",
        "..",
        "",
    ] {
        assert!(directory.listen(name).is_err());
    }
    symlink("/tmp/foreign.sock", root.path().join("foreign.sock")).unwrap();
    assert!(directory.connect("foreign.sock").is_err());
    assert!(directory.listen("foreign.sock").is_err());
}
