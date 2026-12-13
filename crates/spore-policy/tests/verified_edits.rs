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
async fn batch_edits_reject_empty_batches_and_empty_old_text() {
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

    assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_edits_accept_results_over_16_mib() {
    let original = format!(
        "{}needle{}",
        "x".repeat(16 * 1024 * 1024 - 26),
        "y".repeat(10)
    );
    assert!(original.len() <= 16 * 1024 * 1024);
    let fixture = batch_fixture(&original).await;
    let replacement = "z".repeat(30);
    fixture
        .env
        .execute(
            batch(
                "file",
                &fixture.version,
                1,
                1,
                vec![batch_entry("needle", &replacement)],
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let expected = original.replacen("needle", &replacement, 1);
    assert!(expected.len() > 16 * 1024 * 1024);
    assert_eq!(std::fs::read_to_string(&fixture.path).unwrap(), expected);
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn verified_edits_accept_large_files_without_a_fixed_cap() {
    for size in [1024 * 1024 + 1, 16 * 1024 * 1024, 17 * 1024 * 1024] {
        for is_batch in [false, true] {
            let original = format!("needle!{}tail!", "x".repeat(size - 12));
            assert_eq!(original.len(), size);
            let fixture = batch_fixture(&original).await;
            let operation = if is_batch {
                batch(
                    "file",
                    &fixture.version,
                    1,
                    1,
                    vec![
                        batch_entry("needle!", "changed"),
                        batch_entry("tail!", "TAIL!"),
                    ],
                )
            } else {
                edit(&fixture.version, 1, 1, "needle!")
            };
            fixture
                .env
                .execute(operation, CancellationToken::new())
                .await
                .unwrap();
            let expected = original.replacen("needle!", "changed", 1);
            let expected = if is_batch {
                expected.replacen("tail!", "TAIL!", 1)
            } else {
                expected
            };
            assert_eq!(std::fs::read_to_string(&fixture.path).unwrap(), expected);
            fixture.env.shutdown().await.unwrap();
        }
    }
}

#[tokio::test]
async fn verified_edits_accept_inputs_straddling_the_former_utf8_byte_cap() {
    // The final UTF-8 character straddles the former 16 MiB byte cap.
    let original = format!("needle{}é", "x".repeat(16 * 1024 * 1024 - 7));
    assert_eq!(original.len(), 16 * 1024 * 1024 + 1);
    for is_batch in [false, true] {
        let fixture = batch_fixture(&original).await;
        let operation = if is_batch {
            batch(
                "file",
                &fixture.version,
                1,
                1,
                vec![batch_entry("needle", "changed")],
            )
        } else {
            edit(&fixture.version, 1, 1, "needle")
        };
        fixture
            .env
            .execute(operation, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&fixture.path).unwrap(),
            original.replacen("needle", "changed", 1)
        );
        fixture.env.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn verified_edits_accept_outputs_at_and_beyond_the_former_utf8_byte_cap() {
    let cap = 16 * 1024 * 1024;
    let original = format!("needle{}tail", "x".repeat(cap - 11));
    assert_eq!(original.len(), cap - 1);
    for is_batch in [false, true] {
        for exceeds_cap in [false, true] {
            let fixture = batch_fixture(&original).await;
            let replacement = if exceeds_cap { "needlé!" } else { "needlé" };
            let operation = if is_batch {
                batch(
                    "file",
                    &fixture.version,
                    1,
                    1,
                    vec![
                        batch_entry("needle", replacement),
                        batch_entry("tail", "TAIL"),
                    ],
                )
            } else {
                let mut operation = edit(&fixture.version, 1, 1, "needle");
                if let Operation::VerifiedEdit { new_text, .. } = &mut operation {
                    *new_text = replacement.into();
                }
                operation
            };
            fixture
                .env
                .execute(operation, CancellationToken::new())
                .await
                .unwrap();
            let expected = original.replacen("needle", replacement, 1);
            let expected = if is_batch {
                expected.replacen("tail", "TAIL", 1)
            } else {
                expected
            };
            assert_eq!(expected.len(), cap + usize::from(exceeds_cap));
            assert_eq!(std::fs::read_to_string(&fixture.path).unwrap(), expected);
            fixture.env.shutdown().await.unwrap();
        }
    }
}

#[tokio::test]
async fn batch_edits_accept_more_than_64_unique_hunks() {
    let original = (0..65)
        .map(|index| format!("entry-{index:03}\n"))
        .collect::<String>();
    let expected = original.replace("entry-", "changed-");
    let fixture = batch_fixture(&original).await;
    let edits = (0..65)
        .map(|index| batch_entry(format!("entry-{index:03}"), format!("changed-{index:03}")))
        .collect();
    fixture
        .env
        .execute(
            batch("file", &fixture.version, 1, 65, edits),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&fixture.path).unwrap(), expected);
    fixture.env.shutdown().await.unwrap();
}

#[tokio::test]
async fn verified_edits_accept_old_and_new_text_over_1_mib() {
    let original = "x".repeat(1024 * 1024 + 1);
    let replacement = format!("{}é", "y".repeat(1024 * 1024));
    for is_batch in [false, true] {
        let fixture = batch_fixture(&original).await;
        let operation = if is_batch {
            batch(
                "file",
                &fixture.version,
                1,
                1,
                vec![batch_entry(&original, &replacement)],
            )
        } else {
            Operation::VerifiedEdit {
                path: "file".into(),
                old_text: original.clone(),
                new_text: replacement.clone(),
                expected_sha256: fixture.version.clone(),
                read_start: 1,
                read_end: 1,
                read_ranges: vec![],
            }
        };
        fixture
            .env
            .execute(operation, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&fixture.path).unwrap(), replacement);
        fixture.env.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn writes_accept_content_over_1_mib() {
    let fixture = batch_fixture("").await;
    let content = format!("{}é", "x".repeat(1024 * 1024));
    fixture
        .env
        .execute(
            Operation::Write {
                path: "file".into(),
                content: content.clone(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&fixture.path).unwrap(), content);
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
