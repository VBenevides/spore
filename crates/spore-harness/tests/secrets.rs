use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
};
use serde_json::json;
use spore_harness::secrets::{REPLACEMENT, RedactingProvider, SecretFilter, sensitive_name};
use spore_models::{
    Message, Request, ToolCall, ToolDefinition,
    scripted::{ScriptedProvider, Step},
};
use std::{path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

fn filter(work: &Path) -> Arc<SecretFilter> {
    SecretFilter::new(work.to_owned(), work.join("private-state"))
}
fn fixture() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}
fn request(text: &str) -> Request {
    Request {
        system: text.into(),
        messages: vec![Message::user(text)].into(),
        tools: vec![],
        max_output_tokens: 1024,
    }
}

#[test]
fn names_use_case_insensitive_alphanumeric_substrings() {
    for name in [
        "API_KEY",
        "Api-Key",
        "my_sEcReT_vAlUe",
        "ACCESS.TOKEN",
        "password",
        "DB_PASSWD",
        "SSH_PASSPHRASE",
        "CREDENTIALS",
        "HTTP_AUTHORIZATION",
        "DATABASE_URL",
        "CONNECTION_STRING",
        "SESSION_COOKIE",
        "MONKEY",
    ] {
        assert!(sensitive_name(name), "{name}");
    }
    for name in ["PATH", "PWD", "HOME", "PUBLIC_URL", "PORT", "USER"] {
        assert!(!sensitive_name(name), "{name}");
    }
}

#[test]
fn nested_dotenv_and_all_literal_variants_are_redacted_without_loading_the_environment() {
    let root = fixture();
    let value = "unique-sensitive-☃-42";
    let child = root.path().join("child/repository");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(
        child.join(".env.local"),
        format!("export Some_Api_Key = '{value}' # comment\nPUBLIC_NAME=visible\nEMPTY_SECRET=\n"),
    )
    .unwrap();
    let snapshot = filter(root.path()).refresh().unwrap();
    for variant in [
        value.into(),
        STANDARD.encode(value),
        STANDARD_NO_PAD.encode(value),
        URL_SAFE_NO_PAD.encode(value),
        value.chars().rev().collect(),
        value
            .chars()
            .map(|ch| ch.to_string())
            .collect::<Vec<_>>()
            .join(" "),
    ] {
        assert_eq!(
            snapshot.redact(&format!("before {variant} after")),
            format!("before {REPLACEMENT} after")
        );
    }
    assert_eq!(snapshot.redact("visible"), "visible");
    assert!(std::env::var_os("Some_Api_Key").is_none());
}

#[test]
fn dotenv_quotes_multiline_and_comments_are_not_shell_evaluated() {
    let root = fixture();
    std::fs::write(root.path().join(".env"), "TOKEN='first\nsecond'\nSECRET=literal#hash # comment\nAPI_KEY=\"quote\\\"and\\nline\"\nPASSWORD=$(never_execute_this)\nEXTRA_SECRET='keep spaces \n  second line  '\nSESSION_TOKEN=tab-comment-secret\t# ignored\nEMPTY_KEY= # not_a_value\n").unwrap();
    let snapshot = filter(root.path()).refresh().unwrap();
    for value in [
        "first\nsecond",
        "literal#hash",
        "quote\"and\nline",
        "quote\\\"and\\nline",
        "$(never_execute_this)",
        "keep spaces \n  second line  ",
        "tab-comment-secret",
    ] {
        assert_eq!(snapshot.redact(value), REPLACEMENT, "{value:?}");
    }
    assert_eq!(snapshot.redact("not_a_value"), "not_a_value");
}

#[test]
fn refresh_learns_new_files_and_preserves_rotated_values() {
    let root = fixture();
    let filter = filter(root.path());
    std::fs::write(root.path().join(".env"), "TOKEN=old-sensitive-value\n").unwrap();
    filter.refresh().unwrap();
    std::fs::remove_file(root.path().join(".env")).unwrap();
    std::fs::create_dir(root.path().join("child")).unwrap();
    std::fs::write(
        root.path().join("child/.env"),
        "SECRET=new-sensitive-value\n",
    )
    .unwrap();
    let snapshot = filter.refresh().unwrap();
    assert_eq!(
        snapshot.redact("old-sensitive-value new-sensitive-value"),
        format!("{REPLACEMENT} {REPLACEMENT}")
    );
}

#[test]
fn replacement_is_longest_first_and_idempotent_even_for_short_values() {
    let root = fixture();
    std::fs::write(
        root.path().join(".env"),
        "TOKEN=abc\nAPI_KEY=abcdef\nSECRET=SECRET\nOTHER_TOKEN=prefix[SECRET REDACTED]suffix\n",
    )
    .unwrap();
    let snapshot = filter(root.path()).refresh().unwrap();
    assert_eq!(
        snapshot.redact("abcdef abc"),
        format!("{REPLACEMENT} {REPLACEMENT}")
    );
    assert_eq!(snapshot.redact(REPLACEMENT), REPLACEMENT);
    assert_eq!(
        snapshot.redact("prefix[SECRET REDACTED]suffix"),
        REPLACEMENT
    );
    assert_eq!(
        snapshot.redact(&snapshot.redact("abcdef abc")),
        format!("{REPLACEMENT} {REPLACEMENT}")
    );
}

#[test]
fn json_values_are_filtered_without_changing_protocol_identifiers() {
    let root = fixture();
    std::fs::write(root.path().join(".env"), "SECRET=sample-private-value\n").unwrap();
    let snapshot = filter(root.path()).refresh().unwrap();
    let mut value = json!({"id":"sample-private-value", "result":{"output":{"stdout":"sample-private-value", "stderr":"eulav-etavirp-elpmas"},"messages":[{"text":"sample-private-value"}]}});
    snapshot.display(&mut value);
    assert_eq!(value["id"], "sample-private-value");
    assert_eq!(value["result"]["output"]["stdout"], REPLACEMENT);
    assert_eq!(value["result"]["output"]["stderr"], REPLACEMENT);
    assert_eq!(value["result"]["messages"][0]["text"], REPLACEMENT);
    let mut future =
        json!({"result":{"extension_text":"sample-private-value", "path":"sample-private-value"}});
    snapshot.display(&mut future);
    assert_eq!(future["result"]["extension_text"], REPLACEMENT);
    assert_eq!(future["result"]["path"], "sample-private-value");
    let mut scalar = json!({"result":"sample-private-value"});
    snapshot.display(&mut scalar);
    assert_eq!(scalar["result"], REPLACEMENT);
}

#[cfg(unix)]
#[test]
fn symlinks_fifos_and_private_state_are_not_followed() {
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    let root = fixture();
    let outside = fixture();
    std::fs::write(outside.path().join(".env"), "TOKEN=outside-secret-value\n").unwrap();
    symlink(outside.path().join(".env"), root.path().join(".env")).unwrap();
    symlink(outside.path(), root.path().join("child")).unwrap();
    std::fs::create_dir(root.path().join("private-state")).unwrap();
    std::fs::write(
        root.path().join("private-state/.env"),
        "KEY=private-state-value\n",
    )
    .unwrap();
    let fifo =
        std::ffi::CString::new(root.path().join(".env.fifo").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let snapshot = filter(root.path()).refresh().unwrap();
    assert_eq!(
        snapshot.redact("outside-secret-value private-state-value"),
        "outside-secret-value private-state-value"
    );
}

#[test]
fn private_state_root_is_excluded_but_explicit_child_workspaces_are_scanned() {
    let root = fixture();
    std::fs::write(root.path().join(".env"), "KEY=state-root-secret\n").unwrap();
    let private = SecretFilter::new(root.path().to_owned(), root.path().to_owned());
    assert_eq!(
        private.refresh().unwrap().redact("state-root-secret"),
        "state-root-secret"
    );
    let child = root.path().join("isolated-workspace");
    std::fs::create_dir(&child).unwrap();
    std::fs::write(child.join(".env"), "TOKEN=isolated-child-secret\n").unwrap();
    let isolated = SecretFilter::new(child, root.path().to_owned());
    assert_eq!(
        isolated.refresh().unwrap().redact("isolated-child-secret"),
        REPLACEMENT
    );
}

#[test]
fn malformed_or_oversized_dotenv_fails_closed_without_printing_values() {
    let root = fixture();
    for text in [
        "TOKEN='never-print-this-value".into(),
        format!("TOKEN={}\n", "x".repeat(33 * 1024)),
        "x".repeat(257 * 1024),
    ] {
        std::fs::write(root.path().join(".env"), text).unwrap();
        let error = filter(root.path())
            .refresh()
            .err()
            .expect("scan must fail")
            .to_string();
        assert!(!error.contains("never-print-this-value"));
        assert!(error.contains("secret discovery"));
    }
}

#[tokio::test]
async fn provider_boundary_filters_every_textual_request_source_but_not_local_inputs() {
    let root = fixture();
    let value = "provider-boundary-secret";
    std::fs::write(root.path().join(".env"), format!("API_KEY={value}\n")).unwrap();
    let inner = Arc::new(ScriptedProvider::new(vec![Step::default()]));
    let provider = RedactingProvider::wrap(inner.clone(), filter(root.path()));
    let mut original = request(value);
    original.messages[0].tool_calls.push(ToolCall {
        id: "id".into(),
        name: "tool".into(),
        arguments: json!({"nested":[value]}),
    });
    original.messages[0].provider_data = Some(json!({"reasoning":value}));
    original.tools.push(ToolDefinition {
        name: "tool".into(),
        description: value.into(),
        parameters: json!({"description":value}),
    });
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    provider
        .stream(original.clone(), tx, CancellationToken::new())
        .await
        .unwrap();
    let serialized = serde_json::to_string(&inner.requests()[0]).unwrap();
    assert!(!serialized.contains(value));
    assert!(serialized.contains(REPLACEMENT));
    assert_eq!(original.system, value);
    assert_eq!(original.messages[0].text, value);
}

// Standard Base64 of this value has `+` and `/`, so the alphabets differ.
const ENCODED_SECRET: &str = "Zq7+/=&?~>>>???fake-Value_93~~~";

fn encoded_snapshot() -> (tempfile::TempDir, spore_harness::secrets::Snapshot) {
    let root = fixture();
    std::fs::write(
        root.path().join(".env"),
        format!("API_KEY='{ENCODED_SECRET}'\nSHORT_KEY=zq\n"),
    )
    .unwrap();
    let snapshot = filter(root.path()).refresh().unwrap();
    (root, snapshot)
}

/// No window of this length from the secret's encoding may remain.
fn assert_hidden(output: &str, encoded: &str) {
    let joined: String = output.split(['\n', '\r']).collect();
    for window in encoded.as_bytes().windows(8) {
        let window = std::str::from_utf8(window).unwrap();
        assert!(!joined.contains(window), "{window} in {output}");
    }
}

#[test]
fn base64_of_surrounding_text_is_redacted_at_every_offset() {
    let (_root, snapshot) = encoded_snapshot();
    assert_ne!(
        STANDARD.encode(ENCODED_SECRET),
        URL_SAFE.encode(ENCODED_SECRET)
    );
    for prefix in ["", "a", "ab", "user:", "API_KEY="] {
        for engine in [STANDARD, URL_SAFE] {
            let encoded = engine.encode(format!("{prefix}{ENCODED_SECRET}\nOTHER=1\n"));
            let output = snapshot.redact(&encoded);
            assert!(output.contains(REPLACEMENT), "{prefix}: {output}");
            let skip = prefix.len() * 4 / 3 + 2;
            assert_hidden(&output, &encoded[skip..(prefix.len() + 31) * 4 / 3 - 1]);
            for width in [20, 76] {
                for newline in ["\n", "\r\n", "\\n"] {
                    let wrapped = encoded
                        .as_bytes()
                        .chunks(width)
                        .map(|line| std::str::from_utf8(line).unwrap())
                        .collect::<Vec<_>>()
                        .join(newline);
                    let output = snapshot.redact(&wrapped).replace("\\n", "");
                    assert_hidden(&output, &encoded[skip..(prefix.len() + 31) * 4 / 3 - 1]);
                }
            }
        }
    }
}

#[test]
fn hex_and_url_encoded_forms_are_redacted() {
    let (_root, snapshot) = encoded_snapshot();
    let mut forms = Vec::new();
    for separator in ["", ":", " "] {
        let pairs: Vec<_> = ENCODED_SECRET
            .bytes()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        forms.push(pairs.join(separator));
        forms.push(pairs.join(separator).to_ascii_uppercase());
    }
    let full: String = ENCODED_SECRET
        .bytes()
        .map(|byte| format!("%{byte:02x}"))
        .collect();
    // Like Python `quote`: `/` and unreserved characters stay plain.
    let quoted: String = ENCODED_SECRET
        .bytes()
        .map(|byte| match byte {
            b'/' | b'-' | b'_' | b'.' | b'~' => char::from(byte).to_string(),
            byte if byte.is_ascii_alphanumeric() => char::from(byte).to_string(),
            byte => format!("%{byte:02X}"),
        })
        .collect();
    assert_ne!(quoted, ENCODED_SECRET);
    forms.extend([full.to_ascii_uppercase(), full, quoted]);
    for form in forms {
        assert_eq!(
            snapshot.redact(&format!("é%20 {form} %zz%")),
            format!("é%20 {REPLACEMENT} %zz%")
        );
    }
    // Short values get no hex form, which would mask ordinary numbers.
    assert_eq!(snapshot.redact("7a71"), "7a71");
}

#[test]
fn a_large_value_still_compiles() {
    let root = fixture();
    let value = "abcdefgh+/".repeat(3_000);
    std::fs::write(root.path().join(".env"), format!("API_KEY={value}\n")).unwrap();
    let snapshot = filter(root.path()).refresh().unwrap();
    assert_eq!(snapshot.redact(&value), REPLACEMENT);
}

#[cfg(unix)]
#[test]
fn closed_directories_are_skipped_and_partial_access_names_the_path() {
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};
    let root = fixture();
    let closed = root.path().join("closed");
    std::fs::create_dir(&closed).unwrap();
    std::fs::set_permissions(&closed, Permissions::from_mode(0o000)).unwrap();
    assert!(filter(root.path()).refresh().is_ok());
    // SAFETY: geteuid has no preconditions. Root ignores the permission bits.
    if unsafe { libc::geteuid() } != 0 {
        std::fs::set_permissions(&closed, Permissions::from_mode(0o100)).unwrap();
        let error = filter(root.path()).refresh().err().unwrap().to_string();
        assert!(error.contains(closed.to_str().unwrap()), "{error}");
    }
    std::fs::set_permissions(&closed, Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn container_image_layers_are_not_discovery_sources() {
    let root = fixture();
    for (directory, value) in [
        (
            "data/io.containerd.snapshotter.v1.overlayfs/1",
            "containerd-layer",
        ),
        ("data/overlay2/abc", "docker-layer"),
        ("project/overlay2", "project-folder"),
    ] {
        let directory = root.path().join(directory);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(".env"), format!("API_KEY={value}\n")).unwrap();
    }
    std::fs::create_dir(root.path().join("data/overlay2/l")).unwrap();
    let snapshot = filter(root.path()).refresh().unwrap();
    assert_eq!(
        snapshot.redact("containerd-layer docker-layer project-folder"),
        format!("containerd-layer docker-layer {REPLACEMENT}")
    );
}

#[tokio::test]
async fn a_failed_scan_keeps_the_text_and_masks_known_values() {
    let root = fixture();
    let filter = filter(root.path());
    std::fs::write(root.path().join(".env"), "API_KEY=known-sensitive-value\n").unwrap();
    filter.refresh().unwrap();
    std::fs::write(root.path().join(".env"), "API_KEY='unclosed").unwrap();
    assert!(filter.refresh().is_err());
    let inner = Arc::new(ScriptedProvider::new(vec![Step::default()]));
    let provider = RedactingProvider::wrap(inner.clone(), filter);
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    provider
        .stream(
            request("keep this known-sensitive-value"),
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        inner.requests()[0].system,
        format!("keep this {REPLACEMENT}")
    );
}

#[test]
fn environment_source_is_checked_in_an_isolated_process() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "environment_helper", "--nocapture"])
        .env("SPORE_TEST_SECRET_ENV_CHILD", "1")
        .env("Mixed_Case_Api_Key", "isolated-environment-secret")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn environment_helper() {
    if std::env::var_os("SPORE_TEST_SECRET_ENV_CHILD").is_none() {
        return;
    }
    let root = fixture();
    let snapshot = filter(root.path()).refresh().unwrap();
    assert_eq!(snapshot.redact("isolated-environment-secret"), REPLACEMENT);
}
