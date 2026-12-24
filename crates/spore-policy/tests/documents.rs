#[path = "../../spore-documents/tests/support/mod.rs"]
mod support;
use spore_policy::{ExecutionEnvironment, ExecutionProfile, Operation, select_backend_with_worker};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

async fn environment(backend: &str, workspace: &std::path::Path) -> Arc<dyn ExecutionEnvironment> {
    select_backend_with_worker(backend, env!("CARGO_BIN_EXE_spore-worker").into())
        .unwrap()
        .create(ExecutionProfile {
            workspace: workspace.into(),
            ..Default::default()
        })
        .await
        .unwrap()
}
fn pdf() -> Vec<u8> {
    let content = "BT /F1 12 Tf 20 200 Td (fixture text) Tj ET";
    let objects = ["<< /Type /Catalog /Pages 2 0 R >>".into(), "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(), "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".into(), "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(), format!("<< /Length {} >>\nstream\n{content}\nendstream",content.len())];
    let mut bytes = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![];
    for (index, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let xref = bytes.len();
    bytes.extend(b"xref\n0 6\n0000000000 65535 f \n");
    for offset in offsets {
        bytes.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    bytes.extend(format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").bytes());
    bytes
}
fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
    let docx = support::zip(&[("[Content_Types].xml",b"<Types/>"),("_rels/.rels",b"<Relationships/>"),("word/document.xml",b"<w:document xmlns:w='w'><w:body><w:p><w:r><w:t>fixture text</w:t></w:r></w:p></w:body></w:document>")]);
    let xlsx = support::xlsx(
        "<worksheet xmlns='http://schemas.openxmlformats.org/spreadsheetml/2006/main'><sheetData><row r='1'><c r='A1'><v>42</v></c></row></sheetData></worksheet>",
        &[("Data", "visible")],
        false,
    );
    vec![
        ("pdf", pdf()),
        ("docx", docx),
        ("xlsx", xlsx.clone()),
        ("xlsm", xlsx.clone()),
        ("xlam", xlsx),
        ("xls", support::xls(false)),
        ("xla", support::xls(false)),
        ("xlsb", support::xlsb()),
        (
            "ods",
            support::ods(
                "<table:table table:name='Data'><table:table-row><table:table-cell office:value-type='float' office:value='42'/></table:table-row></table:table>",
            ),
        ),
    ]
}
async fn read(env: &dyn ExecutionEnvironment, path: &str) -> spore_policy::ExecutionOutput {
    env.execute(
        Operation::Read {
            path: path.into(),
            offset: 1,
            limit: 2000,
        },
        CancellationToken::new(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn direct_document_reads_accept_authorized_unicode_absolute_and_relative_paths() {
    let root = tempfile::tempdir().unwrap();
    let env = environment("none", root.path()).await;
    for (extension, bytes) in fixtures() {
        let name = format!("é spaced ; literal.{extension}");
        let path = root.path().join(&name);
        std::fs::write(&path, &bytes).unwrap();
        let relative = read(env.as_ref(), &name).await;
        let absolute = read(env.as_ref(), path.to_str().unwrap()).await;
        assert_eq!(relative.stdout, absolute.stdout);
        assert!(relative.stdout.starts_with("Document-Format:"));
        assert!(!relative.stdout.starts_with("Version:"));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 9);
    env.shutdown().await.unwrap();
}

#[cfg(all(target_os = "linux", feature = "sandbox-tests"))]
#[tokio::test]
async fn real_docker_document_results_equal_direct_results() {
    use spore_policy::ExecutionBackend;
    let root = tempfile::tempdir().unwrap();
    let direct = environment("none", root.path()).await;
    let backend =
        spore_policy::bubblewrap::BubblewrapBackend::new(env!("CARGO_BIN_EXE_spore-worker").into())
            .with_container(
                spore_policy::container::Runtime::new("docker", "python:3.14-slim").unwrap(),
            );
    let sandbox = backend
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    for (extension, bytes) in fixtures() {
        let name = format!("fixture.{extension}");
        std::fs::write(root.path().join(&name), bytes).unwrap();
        let a = read(direct.as_ref(), &name).await;
        let b = read(sandbox.as_ref(), &name).await;
        assert_eq!(a.stdout, b.stdout, "{extension}");
        assert_eq!(a.truncated, b.truncated);
    }
    sandbox.shutdown().await.unwrap();
    direct.shutdown().await.unwrap();
}

#[cfg(all(target_os = "linux", feature = "sandbox-tests"))]
#[tokio::test]
async fn real_bubblewrap_document_results_equal_direct_results() {
    let root = tempfile::tempdir().unwrap();
    let direct = environment("none", root.path()).await;
    let sandbox = environment("bubblewrap", root.path()).await;
    for (extension, bytes) in fixtures() {
        let name = format!("fixture.{extension}");
        std::fs::write(root.path().join(&name), bytes).unwrap();
        let a = read(direct.as_ref(), &name).await;
        let b = read(sandbox.as_ref(), &name).await;
        assert_eq!(a.stdout, b.stdout, "{extension}");
        assert_eq!(a.truncated, b.truncated);
    }
    sandbox.shutdown().await.unwrap();
    direct.shutdown().await.unwrap();
}

#[tokio::test]
async fn real_extraction_tool_reads_never_authorize_edits_and_keep_text_workflows() {
    use serde_json::json;
    let root = tempfile::tempdir().unwrap();
    let env = environment("none", root.path()).await;
    let tools = spore_tools::builtins();
    let tool = |name: &str| tools.iter().find(|t| t.definition().name == name).unwrap();
    let cancel = CancellationToken::new();
    for (ext, bytes) in fixtures() {
        let path = format!("file.{ext}");
        std::fs::write(root.path().join(&path), &bytes).unwrap();
        let output = tool("read")
            .execute(json!({"path":path}), env.as_ref(), cancel.clone())
            .await
            .unwrap();
        assert!(output.contains("Document-Format:"));
        let error = tool("edit")
            .execute(
                json!({"path":path,"old_text":"fixture","new_text":"changed"}),
                env.as_ref(),
                cancel.clone(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("extracted documents do not authorize"),
            "{ext}: {error}"
        );
        assert_eq!(std::fs::read(root.path().join(&path)).unwrap(), bytes);
        tool("write")
            .execute(
                json!({"path":path,"content":"explicit"}),
                env.as_ref(),
                cancel.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.path().join(&path)).unwrap(),
            "explicit"
        );
    }
    std::fs::write(root.path().join("ordinary.txt"), "alpha\nbeta").unwrap();
    tool("read")
        .execute(json!({"path":"ordinary.txt"}), env.as_ref(), cancel.clone())
        .await
        .unwrap();
    tool("edit")
        .execute(
            json!({"path":"ordinary.txt","old_text":"beta","new_text":"BETA"}),
            env.as_ref(),
            cancel.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("ordinary.txt")).unwrap(),
        "alpha\nBETA"
    );
    env.shutdown().await.unwrap();
}

#[cfg(all(target_os = "linux", feature = "sandbox-tests"))]
#[tokio::test]
async fn sandbox_worker_startup_failure_never_falls_back_to_host_parsing() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("failed-worker");
    std::fs::write(&path, "#!/bin/sh\nexit 7\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let source = pdf();
    std::fs::write(root.path().join("file.pdf"), &source).unwrap();
    let result = select_backend_with_worker("bubblewrap", path)
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await;
    let Err(error) = result else {
        panic!("failed sandbox worker must prevent environment creation")
    };
    assert!(error.to_string().contains("sandbox worker failed"));
    assert_eq!(std::fs::read(root.path().join("file.pdf")).unwrap(), source);
}

#[tokio::test]
async fn missing_worker_fails_closed_without_affecting_text_reads() {
    let root = tempfile::tempdir().unwrap();
    let env = select_backend_with_worker("none", root.path().join("missing-worker"))
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    std::fs::write(root.path().join("text.txt"), "ordinary").unwrap();
    assert!(
        read(env.as_ref(), "text.txt")
            .await
            .stdout
            .starts_with("Version:")
    );
    let (_, bytes) = fixtures().remove(0);
    std::fs::write(root.path().join("file.docx"), bytes).unwrap();
    let error = env
        .execute(
            Operation::Read {
                path: "file.docx".into(),
                offset: 1,
                limit: 200,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("worker is unavailable"), "{error}");
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn concurrent_reads_cancel_at_host_admission_and_recover_independently() {
    let backends = if cfg!(all(target_os = "linux", feature = "sandbox-tests")) {
        vec!["none", "bubblewrap"]
    } else {
        vec!["none"]
    };
    for backend in backends {
        let root = tempfile::tempdir().unwrap();
        let env = environment(backend, root.path()).await;
        std::fs::write(root.path().join("file.pdf"), pdf()).unwrap();
        let capacity = CancellationToken::new();
        let first = spore_documents::worker::acquire(&capacity).await.unwrap();
        let second = spore_documents::worker::acquire(&capacity).await.unwrap();
        let cancel = CancellationToken::new();
        let pending = env.execute(
            Operation::Read {
                path: "file.pdf".into(),
                offset: 1,
                limit: 200,
            },
            cancel.clone(),
        );
        tokio::pin!(pending);
        tokio::select! { result = &mut pending => panic!("read escaped host admission: {result:?}"), _ = tokio::task::yield_now() => {} }
        cancel.cancel();
        assert!(matches!(
            pending.await,
            Err(spore_policy::ExecutionError::Cancelled)
        ));
        drop(first);
        drop(second);
        let (a, b) = tokio::join!(
            read(env.as_ref(), "file.pdf"),
            read(env.as_ref(), "file.pdf")
        );
        assert_eq!(a.stdout, b.stdout);
        assert!(a.stdout.contains("fixture text"));
        env.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn environment_shutdown_cancels_a_pending_document_read() {
    let root = tempfile::tempdir().unwrap();
    let env = environment("none", root.path()).await;
    std::fs::write(root.path().join("file.pdf"), pdf()).unwrap();
    let pending = env.execute(
        Operation::Read {
            path: "file.pdf".into(),
            offset: 1,
            limit: 200,
        },
        CancellationToken::new(),
    );
    tokio::pin!(pending);
    tokio::select! { result = &mut pending => panic!("read finished before shutdown: {result:?}"), _ = tokio::task::yield_now() => {} }
    env.shutdown().await.unwrap();
    assert!(matches!(
        pending.await,
        Err(spore_policy::ExecutionError::Cancelled)
    ));
}

#[tokio::test]
async fn long_unicode_document_output_survives_tool_rendering_and_continuation() {
    use serde_json::json;
    let root = tempfile::tempdir().unwrap();
    let env = environment("none", root.path()).await;
    let xml = format!(
        "<w:document xmlns:w='w'><w:body><w:p><w:r><w:t>{}</w:t></w:r></w:p></w:body></w:document>",
        "éΩ".repeat(30000)
    );
    let bytes = support::zip(&[
        ("[Content_Types].xml", b"<Types/>"),
        ("_rels/.rels", b"<Relationships/>"),
        ("word/document.xml", xml.as_bytes()),
    ]);
    std::fs::write(root.path().join("long.docx"), &bytes).unwrap();
    let tools = spore_tools::builtins();
    let tool = tools
        .iter()
        .find(|t| t.definition().name == "read")
        .unwrap();
    let backend = read(env.as_ref(), "long.docx").await;
    let output = tool
        .execute(
            json!({"path":"long.docx","limit":2000}),
            env.as_ref(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        output
            .strip_prefix("exit_code: 0\ntruncated: true\n")
            .unwrap(),
        backend.stdout
    );
    assert!(backend.stdout.len() <= 50 * 1024);
    assert!(backend.truncated);
    let next: usize = output
        .lines()
        .find_map(|line| line.strip_prefix("Next-Offset: "))
        .unwrap()
        .parse()
        .unwrap();
    let continuation = env
        .execute(
            Operation::Read {
                path: "long.docx".into(),
                offset: next,
                limit: 2000,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        continuation
            .stdout
            .contains(&format!("Extracted-Range: {next}-"))
    );
    assert!(!continuation.stdout.contains("Read-Range:"));
    for rendered in [&backend.stdout, &continuation.stdout] {
        assert!(rendered.contains("--- Section 1 ---"));
        assert!(!rendered.contains("[section "));
        assert!(!rendered.contains(&format!("\n{next}:")));
    }
    use sha2::{Digest, Sha256};
    assert!(output.contains(&format!("Source-SHA256: {:x}", Sha256::digest(&bytes))));
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn authorization_special_files_and_document_size_are_checked_before_parsing() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let env = environment("none", root.path()).await;
    let (_, bytes) = fixtures().remove(0);
    let forbidden = outside.path().join("outside.docx");
    std::fs::write(&forbidden, &bytes).unwrap();
    let call = |path: String| Operation::Read {
        path,
        offset: 1,
        limit: 200,
    };
    assert!(
        env.execute(
            call(forbidden.to_str().unwrap().into()),
            CancellationToken::new()
        )
        .await
        .is_err()
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&forbidden, root.path().join("alias.docx")).unwrap();
        assert!(
            env.execute(call("alias.docx".into()), CancellationToken::new())
                .await
                .is_err()
        );
        let socket =
            std::os::unix::net::UnixListener::bind(root.path().join("socket.docx")).unwrap();
        assert!(
            env.execute(call("socket.docx".into()), CancellationToken::new())
                .await
                .is_err()
        );
        drop(socket);
    }
    let huge = std::fs::File::create(root.path().join("huge.docx")).unwrap();
    huge.set_len(spore_documents::MAX_INPUT_BYTES + 1).unwrap();
    let error = env
        .execute(call("huge.docx".into()), CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("64 MiB"));
    assert!(
        read(env.as_ref(), ".")
            .await
            .stdout
            .contains("Directory listing")
    );
    env.shutdown().await.unwrap();
}

async fn pages_match_with_and_without_a_cache(backend: &str) {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.pdf"), pdf()).unwrap();
    let env = environment(backend, root.path()).await;
    let first = read(env.as_ref(), "a.pdf").await;
    let cached = read(env.as_ref(), "a.pdf").await;
    assert_eq!(first.stdout, cached.stdout);
    assert!(cached.stdout.contains("fixture text"));
    env.shutdown().await.unwrap();
}

#[tokio::test]
async fn direct_cached_reads_match_the_first_extraction() {
    pages_match_with_and_without_a_cache("none").await;
}

#[cfg(all(target_os = "linux", feature = "sandbox-tests"))]
#[tokio::test]
async fn sandbox_cached_reads_match_the_first_extraction() {
    pages_match_with_and_without_a_cache("bubblewrap").await;
}

#[tokio::test]
async fn the_real_parser_fills_the_cache_directory() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.pdf"), pdf()).unwrap();
    let env = select_backend_with_worker("none", env!("CARGO_BIN_EXE_spore-worker").into())
        .unwrap()
        .create(ExecutionProfile {
            workspace: root.path().into(),
            document_cache: spore_policy::DocumentCache::Directory(cache.path().into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let first = read(env.as_ref(), "a.pdf").await;
    assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 1);
    assert_eq!(first.stdout, read(env.as_ref(), "a.pdf").await.stdout);
    env.shutdown().await.unwrap();
}
