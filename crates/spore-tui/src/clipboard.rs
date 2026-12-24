//! Clipboard writes happen only after an explicit user key press.
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{io, process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MAX_URL_LENGTH: usize = 4096;

fn invalid_url() -> io::Error {
    io::Error::other("Invalid authorization URL.")
}

/// Only explicit authorization endpoints may reach a browser or clipboard.
/// Parsing is deliberately strict: HTTPS only, no userinfo, ports, fragments,
/// or control characters, and an exact host/path allowlist.
pub fn validate_authorization_url(url: &str) -> io::Result<()> {
    if url.len() > MAX_URL_LENGTH
        || url
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
        || url.as_bytes().windows(3).any(|window| {
            window[0] == b'%'
                && u8::from_str_radix(std::str::from_utf8(&window[1..]).unwrap_or(""), 16)
                    .is_ok_and(|byte| byte.is_ascii_control())
        })
    {
        return Err(invalid_url());
    }
    let rest = url.strip_prefix("https://").ok_or_else(invalid_url)?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains(['@', ':', '#']) {
        return Err(invalid_url());
    }
    let remainder = &rest[authority_end..];
    if remainder.contains('#') {
        return Err(invalid_url());
    }
    let (path, query) = match remainder.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (remainder, None),
    };
    let allowed = match authority.to_ascii_lowercase().as_str() {
        "opencode.ai" => matches!(path, "/console/device" | "/console/device/"),
        "commandcode.ai" => matches!(path, "/studio" | "/studio/") && query.is_none(),
        "auth.openai.com" | "claude.ai" => path == "/oauth/authorize" && query.is_some(),
        _ => false,
    };
    if allowed { Ok(()) } else { Err(invalid_url()) }
}
pub fn terminal_sequence(url: &str) -> io::Result<String> {
    validate_authorization_url(url)?;
    Ok(format!("\x1b]52;c;{}\x07", STANDARD.encode(url)))
}
/// Desktop helpers need display settings, never provider secrets or shell startup hooks.
pub fn desktop_command(program: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command.env_clear();
    for key in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "XAUTHORITY",
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "XDG_SESSION_TYPE",
        "XDG_CURRENT_DESKTOP",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}
async fn write_command(program: &str, args: &[&str], text: &str) -> io::Result<()> {
    write_clipboard_command(desktop_command(program).args(args), text).await
}

async fn write_clipboard_command(
    command: &mut tokio::process::Command,
    text: &str,
) -> io::Result<()> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("Clipboard input unavailable."))?;
    input.write_all(text.as_bytes()).await?;
    input.shutdown().await?;
    drop(input);
    if child.wait().await?.success() {
        Ok(())
    } else {
        Err(io::Error::other("Clipboard command failed."))
    }
}
fn validate_clipboard_text(text: &str) -> io::Result<()> {
    if text.is_empty()
        || text.len() > 65536
        || text
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(io::Error::other("Invalid clipboard text."));
    }
    Ok(())
}
pub fn text_sequence(text: &str) -> io::Result<String> {
    validate_clipboard_text(text)?;
    Ok(format!("\x1b]52;c;{}\x07", STANDARD.encode(text)))
}
/// Returns an OSC 52 request when no desktop clipboard command succeeds.
/// Unlike [`copy`], this helper accepts arbitrary non-control text such as a
/// device code; there is deliberately no URL allowlist here.
/// Desktop work that waits for another program. The event loop queues it, so
/// input stays responsive while that program is slow.
#[derive(Debug, PartialEq, Eq)]
pub enum DesktopRequest {
    CopySelection(String),
    /// Copy a value and report `done` when the desktop clipboard took it.
    CopyValue {
        text: String,
        done: &'static str,
    },
    OpenUrl(String),
    /// Read the clipboard for the question with this id.
    PasteQuestion(String),
}

pub async fn copy_text(text: &str) -> io::Result<Option<String>> {
    validate_clipboard_text(text)?;
    copy_value(text).await
}
async fn copy_value(text: &str) -> io::Result<Option<String>> {
    let desktop = async {
        let commands: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
            &[("pbcopy", &[])]
        } else {
            &[
                ("wl-copy", &[]),
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["--clipboard", "--input"]),
            ]
        };
        for (program, args) in commands {
            if write_command(program, args, text).await.is_ok() {
                return true;
            }
        }
        false
    };
    if matches!(
        tokio::time::timeout(Duration::from_secs(2), desktop).await,
        Ok(true)
    ) {
        Ok(None)
    } else {
        text_sequence(text).map(Some)
    }
}
fn validate_selection(text: &str) -> io::Result<()> {
    if text.is_empty()
        || text.len() > 256 * 1024
        || text
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(io::Error::other("Invalid selection text."));
    }
    Ok(())
}

fn selection_sequence(text: &str) -> io::Result<String> {
    validate_selection(text)?;
    Ok(format!("\x1b]52;c;{}\x07", STANDARD.encode(text)))
}

fn tmux_clipboard_command(socket: &std::ffi::OsStr) -> tokio::process::Command {
    let mut command = desktop_command("tmux");
    // Keep only the socket identity, not the rest of the parent environment.
    command.env("TMUX", socket);
    command.args(["load-buffer", "-w", "-b", "spore-clipboard", "-"]);
    command
}

/// Copy selected terminal text. Unlike [`copy_text`], whitespace is expected.
pub async fn copy_selection(text: &str) -> io::Result<Option<String>> {
    validate_selection(text)?;
    let desktop = async {
        let commands: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
            &[("pbcopy", &[])]
        } else {
            &[
                ("wl-copy", &[]),
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["--clipboard", "--input"]),
            ]
        };
        for (program, args) in commands {
            if write_command(program, args, text).await.is_ok() {
                return true;
            }
        }
        false
    };
    if matches!(
        tokio::time::timeout(Duration::from_secs(2), desktop).await,
        Ok(true)
    ) {
        return Ok(None);
    }
    // tmux's normal `set-clipboard external` policy ignores application OSC 52.
    // An explicit copy can ask tmux itself to write the clipboard, without
    // changing that policy or enabling terminal passthrough.
    if let Some(socket) = std::env::var_os("TMUX") {
        let mut command = tmux_clipboard_command(&socket);
        if matches!(
            tokio::time::timeout(
                Duration::from_secs(2),
                write_clipboard_command(&mut command, text)
            )
            .await,
            Ok(Ok(()))
        ) {
            return Ok(None);
        }
    }
    selection_sequence(text).map(Some)
}

/// Clipboard image commands in preference order. The bytes are magic-sniffed
/// by the attachment path, so trying a JPEG/WebP MIME type does not require a
/// separate decoder here.
fn image_clipboard_commands() -> &'static [(&'static str, &'static [&'static str])] {
    if cfg!(target_os = "macos") {
        &[("pngpaste", &["-"])]
    } else {
        &[
            ("wl-paste", &["--type", "image/png"]),
            ("wl-paste", &["--type", "image/jpeg"]),
            ("wl-paste", &["--type", "image/webp"]),
            (
                "xclip",
                &["-selection", "clipboard", "-t", "image/png", "-o"],
            ),
            (
                "xclip",
                &["-selection", "clipboard", "-t", "image/jpeg", "-o"],
            ),
            (
                "xclip",
                &["-selection", "clipboard", "-t", "image/webp", "-o"],
            ),
        ]
    }
}

/// Largest clipboard bitmap this build will read. It is deliberately larger
/// than the 8 MiB attachment cap so the attachment path can downscale oversized
/// clipboard images; anything past this limit is reported instead of silently
/// falling back to pasting the raw bytes as text.
const MAX_CLIPBOARD_IMAGE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardImage {
    Image(Vec<u8>),
    TooLarge,
    Unsupported(String),
    None,
}

/// Read supported image bytes from the desktop clipboard, bounded to 32 MiB.
pub async fn read_image() -> io::Result<ClipboardImage> {
    let mut too_large = false;
    for (program, args) in image_clipboard_commands() {
        let Ok(mut child) = desktop_command(program)
            .args(*args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
        else {
            continue;
        };
        let Some(stdout) = child.stdout.take() else {
            continue;
        };
        let read = tokio::time::timeout(Duration::from_secs(2), async {
            let mut bytes = Vec::new();
            stdout
                .take(MAX_CLIPBOARD_IMAGE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .await?;
            Ok::<_, io::Error>(bytes)
        })
        .await;
        let Ok(Ok(bytes)) = read else {
            continue;
        };
        let status = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
        if bytes.is_empty() {
            continue;
        }
        if bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
            too_large = true;
            continue;
        }
        if matches!(status, Ok(Ok(status)) if !status.success()) {
            continue;
        }
        return Ok(ClipboardImage::Image(bytes));
    }
    if too_large {
        return Ok(ClipboardImage::TooLarge);
    }
    if let Some(mime) = advertised_image_mime().await {
        return Ok(ClipboardImage::Unsupported(mime));
    }
    Ok(ClipboardImage::None)
}

/// The first advertised image MIME type, so callers can tell an unsupported
/// image apart from an empty clipboard. macOS probing stays with pngpaste.
async fn advertised_image_mime() -> Option<String> {
    if cfg!(target_os = "macos") {
        return None;
    }
    let commands: &[(&str, &[&str])] = &[
        ("wl-paste", &["--list-types"]),
        ("xclip", &["-selection", "clipboard", "-t", "TARGETS", "-o"]),
    ];
    for (program, args) in commands {
        let Ok(mut child) = desktop_command(program)
            .args(*args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
        else {
            continue;
        };
        let Some(stdout) = child.stdout.take() else {
            continue;
        };
        let read = tokio::time::timeout(Duration::from_secs(2), async {
            let mut bytes = Vec::new();
            stdout.take(8192).read_to_end(&mut bytes).await?;
            Ok::<_, io::Error>(bytes)
        })
        .await;
        let Ok(Ok(bytes)) = read else {
            continue;
        };
        if let Some(mime) = first_image_mime(&String::from_utf8_lossy(&bytes)) {
            return Some(mime.to_owned());
        }
    }
    None
}

/// Pick the first usable image MIME type from `wl-paste --list-types` or
/// `xclip -t TARGETS -o`, ignoring text targets and malformed lines.
fn first_image_mime(output: &str) -> Option<&str> {
    output.lines().find(|line| {
        line.starts_with("image/")
            && !line.is_empty()
            && line.chars().count() <= 64
            && !line.chars().any(char::is_control)
    })
}

/// Desktop clipboard text readers in preference order. The Wayland reader drops
/// the trailing newline itself; every other reader is trimmed below so a pasted
/// line does not leave a blank row behind the cursor.
fn text_clipboard_commands() -> &'static [(&'static str, &'static [&'static str])] {
    if cfg!(target_os = "macos") {
        &[("pbpaste", &["-Prefer", "txt"])]
    } else {
        &[
            ("wl-paste", &["--no-newline"]),
            ("xclip", &["-selection", "clipboard", "-o"]),
            ("xsel", &["--clipboard", "--output"]),
        ]
    }
}

/// Read the clipboard as text, bounded to 256 KiB, for the Ctrl+V fallback when
/// the clipboard holds no image.
pub async fn read_text() -> io::Result<Option<String>> {
    const LIMIT: usize = 256 * 1024;
    for (program, args) in text_clipboard_commands() {
        let Ok(mut child) = desktop_command(program)
            .args(*args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
        else {
            continue;
        };
        let Some(stdout) = child.stdout.take() else {
            continue;
        };
        let read = tokio::time::timeout(Duration::from_secs(2), async {
            let mut bytes = Vec::new();
            stdout
                .take(LIMIT as u64 + 1)
                .read_to_end(&mut bytes)
                .await?;
            Ok::<_, io::Error>(bytes)
        })
        .await;
        let Ok(Ok(bytes)) = read else {
            continue;
        };
        let status = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
        if bytes.is_empty() {
            continue;
        }
        if matches!(status, Ok(Ok(status)) if !status.success()) {
            continue;
        }
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if text.len() > LIMIT {
            let mut end = LIMIT;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        let trimmed = text
            .strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(&text);
        return Ok(Some(trimmed.to_owned()));
    }
    Ok(None)
}

/// Returns an OSC 52 request when no desktop clipboard command succeeds.
pub async fn copy(url: &str) -> io::Result<Option<String>> {
    validate_authorization_url(url)?;
    copy_value(url).await
}
#[cfg(test)]
mod tests {
    use super::*;
    const OPENCODE_DEVICE_URL: &str =
        "https://opencode.ai/console/device?user_code=ABCD-EFGH&client_id=opencode-cli";

    #[test]
    fn clipboard_image_probes_common_png_jpeg_webp_targets() {
        let commands = image_clipboard_commands();
        if cfg!(target_os = "macos") {
            assert_eq!(commands, &[("pngpaste", &["-"][..])]);
        } else {
            for mime in ["image/png", "image/jpeg", "image/webp"] {
                assert!(
                    commands
                        .iter()
                        .any(|(_, args)| args.windows(2).any(|pair| pair == ["--type", mime])),
                    "missing Wayland target {mime}"
                );
                assert!(
                    commands
                        .iter()
                        .any(|(_, args)| args.windows(2).any(|pair| pair == ["-t", mime])),
                    "missing X11 target {mime}"
                );
            }
        }
    }

    #[test]
    fn first_image_mime_reports_advertised_images_and_ignores_text() {
        let targets = "TARGETS\nTIMESTAMP\nUTF8_STRING\ntext/plain\nimage/png\nimage/webp\n";
        assert_eq!(first_image_mime(targets), Some("image/png"));
        // An image type this build cannot decode is still reported so the
        // caller can explain why nothing was pasted.
        assert_eq!(
            first_image_mime("text/plain\nimage/svg+xml\nimage/png\n"),
            Some("image/svg+xml")
        );
        assert_eq!(first_image_mime("TARGETS\ntext/plain\nUTF8_STRING\n"), None);
        assert_eq!(first_image_mime(""), None);
    }

    #[test]
    fn first_image_mime_rejects_empty_control_and_overlong_lines() {
        assert_eq!(
            first_image_mime("image/svg\x1b[31m\nimage/png\n"),
            Some("image/png")
        );
        assert_eq!(first_image_mime("\n\nimage/webp\n"), Some("image/webp"));
        let too_long = format!("image/{}", "a".repeat(64));
        assert_eq!(first_image_mime(&too_long), None);
        let exact = format!("image/{}", "a".repeat(58));
        assert_eq!(first_image_mime(&exact), Some(exact.as_str()));
    }

    #[test]
    fn clipboard_text_probes_common_readers() {
        let commands = text_clipboard_commands();
        if cfg!(target_os = "macos") {
            assert_eq!(commands, &[("pbpaste", &["-Prefer", "txt"][..])]);
        } else {
            assert!(commands.iter().any(|(program, _)| *program == "wl-paste"));
            assert!(commands.iter().any(|(program, _)| *program == "xclip"));
        }
    }

    #[test]
    fn opencode_device_url_is_allowed() {
        validate_authorization_url(OPENCODE_DEVICE_URL).unwrap();
        validate_authorization_url("https://opencode.ai/console/device?user_code=ABCD-EFGH")
            .unwrap();
        validate_authorization_url("https://opencode.ai/console/device/").unwrap();
    }

    #[test]
    fn the_commandcode_studio_url_is_allowed_and_nothing_near_it() {
        validate_authorization_url("https://commandcode.ai/studio").unwrap();
        validate_authorization_url("https://commandcode.ai/studio/").unwrap();
        assert!(terminal_sequence("https://commandcode.ai/studio").is_ok());
        for url in [
            "http://commandcode.ai/studio",
            "https://commandcode.ai/other",
            "https://commandcode.ai/studio/x",
            "https://commandcode.ai/studio?next=https://evil.example",
            "https://commandcode.ai/",
            "https://api.commandcode.ai/studio",
            "https://commandcode.ai.evil.example/studio",
            "https://commandcode.ai:8443/studio",
            "https://user@commandcode.ai/studio",
            "https://commandcode.ai/studio#x",
        ] {
            assert!(validate_authorization_url(url).is_err(), "{url}");
        }
    }

    #[test]
    fn copy_and_open_helpers_accept_the_exact_device_url() {
        // `copy` and `open_browser` both start here; the exact screenshot URL
        // must pass before any clipboard command or browser launcher runs.
        validate_authorization_url(OPENCODE_DEVICE_URL).unwrap();
        assert_eq!(
            STANDARD
                .decode(
                    terminal_sequence(OPENCODE_DEVICE_URL)
                        .unwrap()
                        .trim_start_matches("\x1b]52;c;")
                        .trim_end_matches('\x07')
                )
                .unwrap(),
            OPENCODE_DEVICE_URL.as_bytes()
        );
    }

    #[test]
    fn authorization_url_allowlist_rejects_unsafe_urls() {
        for url in [
            "http://opencode.ai/console/device?user_code=ABCD-EFGH",
            "https://evil.example/console/device?user_code=ABCD-EFGH",
            "https://opencode.ai.evil.example/console/device?user_code=ABCD-EFGH",
            "https://opencode.ai/console/other?user_code=ABCD-EFGH",
            "https://opencode.ai/console/device/more?user_code=ABCD-EFGH",
            "https://user@opencode.ai/console/device?user_code=ABCD-EFGH",
            "https://opencode.ai:443/console/device?user_code=ABCD-EFGH",
            "https://opencode.ai/console/device?user_code=ABCD-EFGH#fragment",
            "https://opencode.ai/console/device?user_code=ABCD%0AEFGH",
            "https://evil.example/",
            " https://opencode.ai/console/device?user_code=ABCD-EFGH",
        ] {
            assert!(
                validate_authorization_url(url).is_err(),
                "URL should be rejected: {url:?}"
            );
        }
        let control = format!("{OPENCODE_DEVICE_URL}\x1b]52;c;evil\x07");
        assert!(validate_authorization_url(&control).is_err());
        assert!(terminal_sequence(&control).is_err());
    }

    #[test]
    fn text_copy_has_no_url_allowlist_and_rejects_control_text() {
        for text in [
            "ABCD-EFGH",
            "code#state",
            "https://example.test/not-an-auth-url",
        ] {
            let sequence = text_sequence(text).unwrap();
            assert_eq!(
                STANDARD
                    .decode(
                        sequence
                            .trim_start_matches("\x1b]52;c;")
                            .trim_end_matches('\x07')
                    )
                    .unwrap(),
                text.as_bytes()
            );
        }
        assert!(text_sequence("two words").is_err());
        assert!(text_sequence("line\nbreak").is_err());
        assert!(text_sequence("").is_err());
    }

    #[test]
    fn terminal_request_encodes_only_an_authorization_url() {
        for url in [
            OPENCODE_DEVICE_URL,
            "https://auth.openai.com/oauth/authorize?state=fixture",
            "https://claude.ai/oauth/authorize?state=fixture",
        ] {
            let sequence = terminal_sequence(url).unwrap();
            assert_eq!(
                STANDARD
                    .decode(
                        sequence
                            .trim_start_matches("\x1b]52;c;")
                            .trim_end_matches('\x07')
                    )
                    .unwrap(),
                url.as_bytes()
            );
        }
    }
    #[tokio::test]
    async fn desktop_command_receives_input_without_using_the_real_clipboard() {
        write_command("sh", &["-c", "test \"$(cat)\" = fixture && test -z \"$OPENAI_API_KEY$ANTHROPIC_API_KEY$BASH_ENV$NODE_OPTIONS\""], "fixture")
            .await
            .unwrap();
        assert!(
            write_command("sh", &["-c", "exit 1"], "fixture")
                .await
                .is_err()
        );
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    #[test]
    fn tmux_copy_uses_an_explicit_named_buffer_and_the_current_socket() {
        let command = tmux_clipboard_command(std::ffi::OsStr::new("/tmp/tmux-test,123,0"));
        let command = command.as_std();
        assert_eq!(command.get_program(), "tmux");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["load-buffer", "-w", "-b", "spore-clipboard", "-"].map(std::ffi::OsStr::new)
        );
        assert!(command.get_envs().any(|(key, value)| key == "TMUX"
            && value == Some(std::ffi::OsStr::new("/tmp/tmux-test,123,0"))));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn clipboard_command_receives_unicode_multiline_text_on_stdin_without_shell_expansion() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("clipboard");
        let payload = "héllo 世界\n\t$(not-a-command)\n";
        let mut command = desktop_command("sh");
        command
            .args(["-c", "cat > \"$1\"", "clipboard-test"])
            .arg(&target);
        write_clipboard_command(&mut command, payload)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(target).unwrap(), payload);
    }

    #[test]
    fn selection_copy_allows_whitespace_and_uses_osc52_fallback() {
        let sequence = selection_sequence("line one\nline two\tend").unwrap();
        assert!(sequence.starts_with("\x1b]52;c;"));
        let decoded = STANDARD
            .decode(
                sequence
                    .trim_start_matches("\x1b]52;c;")
                    .trim_end_matches('\x07'),
            )
            .unwrap();
        assert_eq!(decoded, b"line one\nline two\tend");
        assert!(selection_sequence("bad\0text").is_err());
    }
}
