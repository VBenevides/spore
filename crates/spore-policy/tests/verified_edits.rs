use sha2::{Digest, Sha256};
use spore_policy::*;
use tokio_util::sync::CancellationToken;
fn edit(version: &str, start: usize, end: usize, old: &str) -> Operation {
    Operation::VerifiedEdit {
        path: "file".into(),
        old_text: old.into(),
        new_text: "changed".into(),
        expected_sha256: version.into(),
        read_start: start,
        read_end: end,
        read_ranges: vec![],
    }
}
fn batch_entry(old_text: impl Into<String>, new_text: impl Into<String>) -> VerifiedEditEntry {
    VerifiedEditEntry {
        old_text: old_text.into(),
        new_text: new_text.into(),
    }
}

fn batch(
    path: &str,
    version: &str,
    start: usize,
    end: usize,
    edits: Vec<VerifiedEditEntry>,
) -> Operation {
    Operation::VerifiedEditBatch {
        path: path.into(),
        edits,
        expected_sha256: version.into(),
        read_start: start,
        read_end: end,
        read_ranges: vec![],
    }
}

struct BatchFixture {
    _root: tempfile::TempDir,
    path: std::path::PathBuf,
    version: String,
    env: std::sync::Arc<dyn ExecutionEnvironment>,
}

async fn batch_fixture(content: &str) -> BatchFixture {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    std::fs::write(&path, content).unwrap();
    let version = format!("{:x}", Sha256::digest(content.as_bytes()));
    let env = select_backend("none")
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    BatchFixture {
        _root: root,
        path,
        version,
        env,
    }
}

fn denied_reason(error: ExecutionError) -> String {
    match error {
        ExecutionError::Denied(reason) => reason,
        other => panic!("expected a denial, got {other:?}"),
    }
}

#[tokio::test]
async fn batch_edits_apply_two_hunks_in_one_atomic_write() {
    let fixture = batch_fixture("alpha\nbeta\ngamma\ndelta\nepsilon\n").await;
    fixture
        .env
        .execute(
            batch(
                "file",
                &fixture.version,
                1,
                5,
                vec![batch_entry("gamma", "GAMMA"), batch_entry("alpha", "ALPHA")],
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&fixture.path).unwrap(),
        "ALPHA\nbeta\nGAMMA\ndelta\nepsilon\n"
    );
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_edits_report_out_of_range_hunks_without_writing() {
    let fixture = batch_fixture("alpha\nbeta\ngamma\ndelta\nepsilon\n").await;
    let before = std::fs::read(&fixture.path).unwrap();
    let error = fixture
        .env
        .execute(
            batch(
                "file",
                &fixture.version,
                1,
                2,
                vec![batch_entry("beta", "BETA"), batch_entry("delta", "DELTA")],
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let reason = denied_reason(error);
    assert!(reason.contains("edit 2 of 2"), "{reason}");
    assert!(reason.contains("match lines 4-4"), "{reason}");
    assert!(reason.contains("read 1-9"), "{reason}");
    assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_edits_reject_missing_matches() {
    let fixture = batch_fixture("alpha\nbeta\n").await;
    let before = std::fs::read(&fixture.path).unwrap();
    let error = fixture
        .env
        .execute(
            batch(
                "file",
                &fixture.version,
                1,
                2,
                vec![batch_entry("missing", "x")],
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let reason = denied_reason(error);
    assert!(
        reason.contains("edit 1 of 1 old_text was not found"),
        "{reason}"
    );
    assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_edits_reject_ambiguous_matches() {
    let fixture = batch_fixture("dup\nkeep\ndup\n").await;
    let before = std::fs::read(&fixture.path).unwrap();
    let error = fixture
        .env
        .execute(
            batch(
                "file",
                &fixture.version,
                1,
                3,
                vec![batch_entry("dup", "x")],
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let reason = denied_reason(error);
    assert!(
        reason.contains("edit 1 of 1 old_text matches 2 times"),
        "{reason}"
    );
    assert!(reason.contains("lines 1-1, 3-3"), "{reason}");
    assert!(
        reason.contains("include more surrounding context"),
        "{reason}"
    );
    assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_edits_reject_overlapping_and_nested_matches() {
    let fixture = batch_fixture("alpha\nbeta\ngamma\ndelta\n").await;
    let before = std::fs::read(&fixture.path).unwrap();
    let overlap = fixture
        .env
        .execute(
            batch(
                "file",
                &fixture.version,
                1,
                4,
                vec![
                    batch_entry("beta\ngamma", "B"),
                    batch_entry("gamma\ndelta", "D"),
                ],
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let reason = denied_reason(overlap);
    assert!(
        reason.contains("edit 2 of 2 overlaps edit 1 of 2"),
        "{reason}"
    );
    assert!(
        reason.contains("merge the overlapping edits into one"),
        "{reason}"
    );
    assert_eq!(std::fs::read(&fixture.path).unwrap(), before);

    let nested = fixture
        .env
        .execute(
            batch(
                "file",
                &fixture.version,
                1,
                4,
                vec![
                    batch_entry("beta\ngamma\ndelta", "B"),
                    batch_entry("gamma", "G"),
                ],
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let reason = denied_reason(nested);
    assert!(
        reason.contains("edit 2 of 2 overlaps edit 1 of 2"),
        "{reason}"
    );
    assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_edits_reject_stale_versions() {
    let fixture = batch_fixture("alpha\nbeta\n").await;
    let before = std::fs::read(&fixture.path).unwrap();
    let error = fixture
        .env
        .execute(
            batch(
                "file",
                &"0".repeat(64),
                1,
                2,
                vec![batch_entry("alpha", "A")],
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let reason = denied_reason(error);
    assert!(reason.contains("file version changed"), "{reason}");
    assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_edits_enforce_count_and_size_limits() {
    let fixture = batch_fixture("alpha\nbeta\n").await;
    let before = std::fs::read(&fixture.path).unwrap();

    let error = fixture
        .env
        .execute(
            batch("file", &fixture.version, 1, 2, Vec::new()),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let reason = denied_reason(error);
    assert!(reason.contains("at least one edit"), "{reason}");

    let too_many = (0..65)
        .map(|_| batch_entry("alpha", "A"))
        .collect::<Vec<_>>();
    let error = fixture
        .env
        .execute(
            batch("file", &fixture.version, 1, 2, too_many),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let reason = denied_reason(error);
    assert!(reason.contains("65 edits"), "{reason}");
    assert!(reason.contains("maximum is 64"), "{reason}");

    let error = fixture
        .env
        .execute(
            batch("file", &fixture.version, 1, 2, vec![batch_entry("", "x")]),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let reason = denied_reason(error);
    assert!(reason.contains("empty old_text"), "{reason}");

    let error = fixture
        .env
        .execute(
            batch(
                "file",
                &fixture.version,
                1,
                2,
                vec![batch_entry("alpha", "x".repeat(1_048_576))],
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let reason = denied_reason(error);
    assert!(
        reason.contains("total old and new text is limited to 1 MiB"),
        "{reason}"
    );
    assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_edits_reject_oversized_results() {
    let original = format!("{}needle{}", "x".repeat(1_048_550), "y".repeat(10));
    assert!(original.len() <= 1_048_576);
    let fixture = batch_fixture(&original).await;
    let before = std::fs::read(&fixture.path).unwrap();
    let error = fixture
        .env
        .execute(
            batch(
                "file",
                &fixture.version,
                1,
                1,
                vec![batch_entry("needle", "z".repeat(30))],
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let reason = denied_reason(error);
    assert!(reason.contains("edited file exceeds 1 MiB"), "{reason}");
    assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
    fixture.env.shutdown().await.unwrap();
}

async fn exercise(backend: Box<dyn ExecutionBackend>) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    let original = "first\r\nβ second\r\nthird\r\n";
    std::fs::write(&path, original).unwrap();
    let version = format!("{:x}", Sha256::digest(original.as_bytes()));
    let env = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    for operation in [
        edit(&"0".repeat(64), 1, 3, "first"),
        edit(&version, 1, 1, "second"),
        edit(&version, 1, 3, ""),
        Operation::Edit {
            path: "file".into(),
            old_text: "first".into(),
            new_text: "bad".into(),
        },
    ] {
        assert!(
            env.execute(operation, CancellationToken::new())
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }
    env.execute(edit(&version, 2, 2, "β second"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "first\r\nchanged\r\nthird\r\n"
    );
    assert!(
        env.execute(edit(&version, 1, 3, "third"), CancellationToken::new())
            .await
            .is_err()
    );

    let empty = root.path().join("empty");
    std::fs::write(&empty, "").unwrap();
    let empty_version = format!("{:x}", Sha256::digest(b""));
    let output = env
        .execute(
            Operation::Read {
                path: "empty".into(),
                offset: 1,
                limit: 200,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        output.stdout,
        format!("Version: {empty_version}\nRead-Range: 1-0\n")
    );
    assert!(
        env.execute(
            Operation::VerifiedEdit {
                path: "empty".into(),
                old_text: "".into(),
                new_text: "inserted\n".into(),
                expected_sha256: empty_version.clone(),
                read_start: 2,
                read_end: 1,
                read_ranges: vec![],
            },
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    assert_eq!(std::fs::read(&empty).unwrap(), b"");
    env.execute(
        Operation::VerifiedEdit {
            path: "empty".into(),
            old_text: "".into(),
            new_text: "inserted\n".into(),
            expected_sha256: empty_version.clone(),
            read_start: 1,
            read_end: 0,
            read_ranges: vec![],
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&empty).unwrap(), b"inserted\n");

    std::fs::write(&empty, "").unwrap();
    std::fs::write(&empty, "external\n").unwrap();
    assert!(
        env.execute(
            Operation::VerifiedEdit {
                path: "empty".into(),
                old_text: "".into(),
                new_text: "inserted\n".into(),
                expected_sha256: empty_version,
                read_start: 1,
                read_end: 0,
                read_ranges: vec![],
            },
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    assert_eq!(std::fs::read(&empty).unwrap(), b"external\n");
    let external_version = format!("{:x}", Sha256::digest(b"external\n"));
    assert!(
        env.execute(
            Operation::VerifiedEdit {
                path: "empty".into(),
                old_text: "".into(),
                new_text: "inserted\n".into(),
                expected_sha256: external_version,
                read_start: 1,
                read_end: 1,
                read_ranges: vec![],
            },
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    assert_eq!(std::fs::read(&empty).unwrap(), b"external\n");

    env.execute(
        Operation::Write {
            path: "write-target".into(),
            content: "content\n".into(),
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    env.execute(
        Operation::Write {
            path: "write-target".into(),
            content: "".into(),
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("write-target")).unwrap(),
        b""
    );
    env.execute(
        Operation::Write {
            path: "write-target".into(),
            content: "replacement\n".into(),
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("write-target")).unwrap(),
        b"replacement\n"
    );
    std::fs::write(root.path().join("already-empty"), "").unwrap();
    env.execute(
        Operation::Write {
            path: "already-empty".into(),
            content: "".into(),
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("already-empty")).unwrap(),
        b""
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let readonly = root.path().join("read-only");
        std::fs::write(&readonly, "").unwrap();
        std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o444)).unwrap();
        let readonly_version = format!("{:x}", Sha256::digest(b""));
        let output = env
            .execute(
                Operation::Read {
                    path: "read-only".into(),
                    offset: 1,
                    limit: 200,
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            output.stdout,
            format!("Version: {readonly_version}\nRead-Range: 1-0\n")
        );
        assert!(
            env.execute(
                Operation::VerifiedEdit {
                    path: "read-only".into(),
                    old_text: "".into(),
                    new_text: "inserted\n".into(),
                    expected_sha256: readonly_version,
                    read_start: 1,
                    read_end: 0,
                    read_ranges: vec![],
                },
                CancellationToken::new()
            )
            .await
            .is_err()
        );
        assert_eq!(std::fs::read(&readonly).unwrap(), b"");
        std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("file", root.path().join("alias")).unwrap();
        let current = format!("{:x}", Sha256::digest(std::fs::read(&path).unwrap()));
        let mut operation = edit(&current, 1, 3, "third");
        if let Operation::VerifiedEdit { path, .. } = &mut operation {
            *path = "alias".into();
        }
        assert!(
            env.execute(operation, CancellationToken::new())
                .await
                .is_err()
        );
    }
    env.shutdown().await.unwrap();
}
#[tokio::test]
async fn direct_edits_require_verified_versions_and_ranges() {
    exercise(select_backend("none").unwrap()).await;
}
#[cfg(all(target_os = "linux", feature = "sandbox-tests"))]
#[tokio::test]
async fn bubblewrap_worker_enforces_the_same_edit_contract() {
    exercise(Box::new(bubblewrap::BubblewrapBackend::new(
        env!("CARGO_BIN_EXE_spore-worker").into(),
    )))
    .await;
}

#[tokio::test]
async fn batch_edits_accept_matches_from_distinct_read_ranges() {
    let fixture = batch_fixture("alpha\nbeta\ngamma\ndelta\nepsilon\n").await;
    let mut operation = batch(
        "file",
        &fixture.version,
        1,
        5,
        vec![
            batch_entry("alpha", "ALPHA"),
            batch_entry("epsilon", "EPSILON"),
        ],
    );
    if let Operation::VerifiedEditBatch { read_ranges, .. } = &mut operation {
        *read_ranges = vec![
            ReadRange { start: 1, end: 2 },
            ReadRange { start: 4, end: 5 },
        ];
    }
    fixture
        .env
        .execute(operation, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&fixture.path).unwrap(),
        "ALPHA\nbeta\ngamma\ndelta\nEPSILON\n"
    );
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_edits_reject_a_match_outside_every_read_range() {
    let fixture = batch_fixture("alpha\nbeta\ngamma\ndelta\nepsilon\n").await;
    let before = std::fs::read(&fixture.path).unwrap();
    let mut operation = batch(
        "file",
        &fixture.version,
        1,
        5,
        vec![batch_entry("gamma", "GAMMA")],
    );
    if let Operation::VerifiedEditBatch { read_ranges, .. } = &mut operation {
        *read_ranges = vec![
            ReadRange { start: 1, end: 2 },
            ReadRange { start: 4, end: 5 },
        ];
    }
    let reason = denied_reason(
        fixture
            .env
            .execute(operation, CancellationToken::new())
            .await
            .unwrap_err(),
    );
    assert!(reason.contains("match lines 3-3"), "{reason}");
    assert!(reason.contains("Read-Ranges: 1-2, 4-5"), "{reason}");
    assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
    fixture.env.shutdown().await.unwrap();
}
