mod help;

use crossterm::event::{
    Event as InputEvent, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton,
    MouseEventKind,
};
use ratatui::layout::Rect;
use spore_protocol::{Command, VERSION};
use spore_tui::{
    CancelGuard, ClientState, Editor, Entry, QueuedPrompt, QuitAction, QuitGuard,
    clipboard::DesktopRequest,
    commands::{Action, Interaction, LoginAction, LoginShortcut, Mode, PickerKind, tab_completion},
    completion::Completion,
    components::picker_mouse_index,
    connection::{Connection, ServerMessage},
    draft_writer::{DraftDebounce, DraftSnapshot, DraftWriter},
    persistable_composer,
    persistence::{Persistence, StateSearch},
    profiling::{self, Outcome, Startup},
    sanitize,
    terminal_events::typed_char,
};
use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
    time::Duration,
};
use tokio::{io::AsyncReadExt, sync::mpsc};

const AUTO_RESUME: &str = "--auto-resume";
const AUTO_RESUME_FLAGS: [&str; 3] = [AUTO_RESUME, "--no-auto-resume", "--resume"];

/// Jump to the response end, loading the tail when only an earlier chunk is held.
fn scroll_page_end(state: &mut ClientState) -> Option<Action> {
    state.scroll_page_bottom();
    if !state.page_selected() || state.pages.next_offset.is_none() {
        return None;
    }
    let index = state.pages.index?;
    state.pages.top_pending = false;
    let session = state.pages.session.clone();
    Some(Action {
        command: Command::ReadInteraction {
            index: Some(index),
            direction: 0,
            offset: 0,
            tail: true,
            session: session.clone(),
        },
        pending: spore_tui::commands::Pending::Page {
            latest: state.pages.follow_latest,
            submission: state.submissions,
            detached: session.is_some(),
        },
    })
}

fn is_auth_command(argument: &str) -> bool {
    matches!(argument, "login" | "logout" | "key")
}

fn version_requested(args: &[String]) -> bool {
    args.iter()
        .any(|argument| argument == "-V" || argument == "--version")
}

/// Interactive launches opt into per-workspace auto-resume. An explicit
/// session choice, an opt-out, plain output, or an authentication command
/// keeps the caller's launch policy unchanged.
fn apply_auto_resume(mut forwarded: Vec<String>, plain: bool) -> Vec<String> {
    let explicit = forwarded
        .iter()
        .any(|argument| AUTO_RESUME_FLAGS.contains(&argument.as_str()));
    let auth = forwarded
        .first()
        .is_some_and(|argument| is_auth_command(argument));
    if !plain && !auth && !explicit {
        forwarded.push(AUTO_RESUME.into());
    }
    forwarded
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("spore-tui: {error}");
        std::process::exit(1);
    }
}
async fn run() -> io::Result<()> {
    let started = std::time::Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if version_requested(&args) {
        println!("spore {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{}", help::TEXT);
        return Ok(());
    }
    let mut server = std::env::current_exe()?.with_file_name("spore-server");
    let mut forwarded = vec![];
    let mut ssh = None;
    let mut remote_server = None;
    let mut local_server_explicit = false;
    let mut plain = !std::io::stdin().is_terminal();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--ssh" => {
                index += 1;
                ssh = Some(
                    args.get(index)
                        .ok_or_else(|| io::Error::other("--ssh needs a host"))?
                        .clone(),
                );
            }
            "--remote-server" => {
                index += 1;
                remote_server =
                    Some(PathBuf::from(args.get(index).ok_or_else(|| {
                        io::Error::other("--remote-server needs an absolute path")
                    })?));
            }
            "--server" => {
                local_server_explicit = true;
                index += 1;
                server = PathBuf::from(
                    args.get(index)
                        .ok_or_else(|| io::Error::other("--server needs a path"))?,
                );
            }
            "--plain" => plain = true,
            _ => forwarded.push(args[index].clone()),
        }
        index += 1;
    }
    if forwarded
        .first()
        .is_some_and(|argument| is_auth_command(argument))
    {
        return Err(io::Error::other(
            "run authentication commands with spore-server, outside the conversation",
        ));
    }
    forwarded = apply_auto_resume(forwarded, plain);
    let mut startup =
        (!plain).then(|| Startup::new(started, StateSearch::from_environment().resolve()));
    let (mut connection, mut events) = match (ssh, remote_server) {
        (Some(host), Some(program)) if !local_server_explicit => {
            Connection::spawn_ssh(&host, &program, &forwarded)?
        }
        (None, None) => Connection::spawn(&server, &forwarded)?,
        _ => {
            return Err(io::Error::other(
                "use --ssh and --remote-server together, without --server",
            ));
        }
    };
    let workspace = forwarded
        .windows(2)
        .rfind(|pair| pair[0] == "--workspace")
        .map(|pair| PathBuf::from(&pair[1]))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let outcome = if plain {
        batch(&mut connection, &mut events).await
    } else {
        let startup = startup.as_mut().expect("interactive startup profile");
        startup.launched();
        let outcome = interactive(&mut connection, &mut events, &workspace, startup).await;
        startup.save_outcome(if outcome.is_ok() {
            Outcome::Cancelled
        } else {
            Outcome::Failed
        });
        outcome
    };
    let shutdown = connection.close().await;
    match (outcome, shutdown) {
        (Err(error), Err(shutdown)) => Err(io::Error::other(format!("{error}; {shutdown}"))),
        (Err(error), _) => Err(error),
        (Ok(()), shutdown) => shutdown,
    }
}
enum BatchStep {
    Continue,
    Finish(io::Result<()>),
}

/// Read the plain-mode prompt from stdin and reject empty or oversized input.
async fn read_batch_prompt() -> io::Result<String> {
    let mut bytes = vec![];
    tokio::io::stdin()
        .take(262145)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > 262144 {
        return Err(io::Error::other("prompt exceeds size limit"));
    }
    let prompt = String::from_utf8(bytes).map_err(|_| io::Error::other("prompt is not UTF-8"))?;
    if prompt.trim().is_empty() {
        return Err(io::Error::other("plain mode needs a prompt on stdin"));
    }
    Ok(prompt)
}

/// Map the final turn status to the process result.
fn turn_result(status: &str) -> io::Result<()> {
    if status == "completed" {
        Ok(())
    } else {
        Err(io::Error::other(format!("turn {status}")))
    }
}

/// Handle one server frame in plain mode. The first frame that carries the
/// final answer ends the batch; a ready client submits the prompt once.
async fn apply_batch_frame(
    connection: &mut Connection,
    state: &mut ClientState,
    submitted: &mut bool,
    prompt: &str,
    value: serde_json::Value,
) -> io::Result<BatchStep> {
    if value.get("error").is_some() {
        return Err(io::Error::other(sanitize(
            value["error"]["message"]
                .as_str()
                .unwrap_or("protocol error"),
        )));
    }
    if let Some((text, status)) = state.handle(value).map_err(io::Error::other)? {
        println!("{}", sanitize(&text));
        return Ok(BatchStep::Finish(turn_result(&status)));
    }
    if state.ready && !*submitted {
        connection
            .send(Command::Prompt {
                text: prompt.to_owned(),
                attachments: Vec::new(),
            })
            .await?;
        state.submitted(prompt);
        *submitted = true;
    }
    Ok(BatchStep::Continue)
}

async fn batch(
    connection: &mut Connection,
    events: &mut mpsc::Receiver<ServerMessage>,
) -> io::Result<()> {
    let prompt = read_batch_prompt().await?;
    connection
        .send(Command::Initialize { version: VERSION })
        .await?;
    let mut state = ClientState::default();
    let mut submitted = false;
    while let Some(message) = events.recv().await {
        match message {
            ServerMessage::Frame(value) => {
                if let BatchStep::Finish(result) =
                    apply_batch_frame(connection, &mut state, &mut submitted, &prompt, value)
                        .await?
                {
                    return result;
                }
            }
            ServerMessage::Diagnostic(text) => eprintln!("{}", sanitize(text.trim())),
            ServerMessage::Closed(message) => return Err(io::Error::other(message)),
        }
    }
    Err(io::Error::other(
        "server disconnected before the final result",
    ))
}
/// `spore — <last folder name>`; falls back to plain `spore` at a root.
fn window_title(workspace: &std::path::Path) -> String {
    let path = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    match path.file_name().and_then(|name| name.to_str()) {
        Some(name) => {
            let name: String = name.chars().filter(|c| !c.is_control()).collect();
            format!("spore \u{2014} {name}")
        }
        None => "spore".into(),
    }
}
struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        // Pop the title saved at startup (xterm title stack; ignored elsewhere).
        let _ = crossterm::execute!(std::io::stdout(), crossterm::style::Print("\x1b[23;0t"));
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::event::PopKeyboardEnhancementFlags,
            crossterm::style::Print("\x1b[>4;0m"),
            crossterm::event::DisableBracketedPaste,
            crossterm::event::DisableMouseCapture
        );
        ratatui::restore();
    }
}
async fn dispatch(
    action: Action,
    state: &mut ClientState,
    interaction: &mut Interaction,
    connection: &mut Connection,
) -> io::Result<()> {
    if let Command::Prompt { text, attachments } = &action.command {
        interaction.prompt_submitted(text.clone(), attachments.clone());
    }
    // Snapshot the local echo before the command moves into the connection.
    let submitted = match &action.command {
        Command::Prompt { text, attachments } => Some((text.clone(), attachments.clone(), false)),
        Command::Btw { text, session } => {
            if session.is_some() {
                // A continuation keeps the detached page and its context on
                // screen; the answer is followed when its own page is saved.
                if state.busy {
                    state.note("Continuing detached context...");
                } else {
                    state.continuing_detached();
                }
                None
            } else {
                Some((text.clone(), Vec::new(), true))
            }
        }
        _ => None,
    };
    let id = connection.send(action.command).await?;
    // A side question asked during a turn keeps the live transcript, because the
    // active turn is still streaming into it. The server never stores a side
    // question, so nothing enters context either way.
    if let Some((text, attachments, detached)) = submitted
        && !(detached && state.busy)
    {
        state.submitted_with(&text, &attachments);
        if detached {
            state.mark_detached();
        }
    }
    interaction.track(id, action.pending);
    Ok(())
}
fn tab_complete_or_insert(editor: &mut Editor) {
    let text = editor.text();
    if text.starts_with('/')
        && let Some(completed) = tab_completion(&text)
    {
        editor.clear();
        for character in completed.chars() {
            editor.insert(character);
        }
    } else {
        editor.insert('\t');
    }
}

async fn submit(
    text: &str,
    state: &mut ClientState,
    interaction: &mut Interaction,
    connection: &mut Connection,
) -> io::Result<bool> {
    if !state.ready {
        state.note("Wait for server initialization. Input was retained.");
        return Ok(false);
    }
    match interaction.submit(text, state) {
        Ok(Some(action)) => dispatch(action, state, interaction, connection).await?,
        Ok(None) => {}
        Err(error) => {
            state.note(error);
            return Ok(false);
        }
    }
    Ok(true)
}
/// Send an automatic queued main follow-up. It stays on the main session even
/// when the reader happens to be viewing a detached page.
async fn submit_queued(
    queued: &QueuedPrompt,
    state: &mut ClientState,
    interaction: &mut Interaction,
    connection: &mut Connection,
) -> io::Result<bool> {
    if !state.ready {
        state.note("Wait for server initialization. Input was retained.");
        return Ok(false);
    }
    match interaction.submit_queued(queued, state) {
        Ok(Some(action)) => dispatch(action, state, interaction, connection).await?,
        Ok(None) => {}
        Err(error) => {
            state.note(error);
            return Ok(false);
        }
    }
    Ok(true)
}
/// One-shot Alt+Enter submission: steer the active turn, otherwise act
/// exactly like [`submit`]. The persistent send mode is left untouched.
async fn submit_steer(
    text: &str,
    state: &mut ClientState,
    interaction: &mut Interaction,
    connection: &mut Connection,
) -> io::Result<bool> {
    if !state.ready {
        state.note("Wait for server initialization. Input was retained.");
        return Ok(false);
    }
    match interaction.submit_steer(text, state) {
        Ok(Some(action)) => dispatch(action, state, interaction, connection).await?,
        Ok(None) => {}
        Err(error) => {
            state.note(error);
            return Ok(false);
        }
    }
    Ok(true)
}
async fn open_browser(url: &str) -> io::Result<()> {
    spore_tui::clipboard::validate_authorization_url(url)?;
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut child = spore_tui::clipboard::desktop_command(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .map_err(|_| io::Error::other("browser launcher timed out"))??;
    if !status.success() {
        return Err(io::Error::other(
            "browser launcher failed; open the displayed URL manually",
        ));
    }
    Ok(())
}
/// Run a click or keyboard login action without submitting hidden login input.
fn apply_login_action(action: LoginAction, interaction: &Interaction, state: &mut ClientState) {
    let Some(value) = interaction.login_action_value(action).map(str::to_owned) else {
        return;
    };
    state.desktop_requests.push(match action {
        LoginAction::Open => DesktopRequest::OpenUrl(value),
        LoginAction::CopyCode => {
            let done = if matches!(
                interaction.mode,
                Mode::Login {
                    user_code: Some(_),
                    ..
                }
            ) {
                "Device code copied."
            } else {
                "Authorization URL copied."
            };
            DesktopRequest::CopyValue { text: value, done }
        }
    });
}
/// Flush the composer once more on every normal exit path. Masked login input
/// and non-chat editors are never written, even when they still hold text.
fn save_before_exit(
    persistence: &mut DraftWriter,
    editor: &Editor,
    interaction: &Interaction,
    snapshot: &mut DraftSnapshot,
) -> io::Result<()> {
    if persistable_composer(interaction) {
        let text = snapshot.text(editor).to_owned();
        if text != snapshot.saved() {
            persistence.save_draft(&text)?;
            snapshot.mark_saved();
        }
    }
    persistence.flush(Duration::from_secs(2))
}
/// Trace unmasked keys only. Diagnostics are optional and fail closed.
fn trace_key(key: &KeyEvent, masked: bool) {
    if masked {
        return;
    }
    let Some(path) = std::env::var_os("SPORE_KEY_TRACE") else {
        return;
    };
    let _ = trace_key_to(std::path::Path::new(&path), key, masked);
}

const MAX_KEY_TRACE_BYTES: u64 = 1024 * 1024;

fn trace_key_to(path: &std::path::Path, key: &KeyEvent, masked: bool) -> io::Result<()> {
    if masked {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::{
            fd::AsRawFd,
            unix::fs::{MetadataExt, OpenOptionsExt},
        };
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let metadata = file.metadata()?;
        // SAFETY: geteuid has no preconditions. The descriptor stays live while locked.
        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
            || metadata.nlink() != 1
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unsafe key trace file",
            ));
        }
        // SAFETY: flock operates on the live descriptor. Closing it releases the lock.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let record = format!("{:?} {:?} {:?}\n", key.code, key.modifiers, key.kind);
        if file.metadata()?.len().saturating_add(record.len() as u64) > MAX_KEY_TRACE_BYTES {
            return Err(io::Error::other("key trace size limit reached"));
        }
        file.write_all(record.as_bytes())
    }
    #[cfg(not(unix))]
    {
        let _ = (path, key);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "safe key tracing is unavailable",
        ))
    }
}
/// Session image destination derived from the client snapshot. The session id
/// is owned so callers can borrow it alongside the directory path.
fn session_image_target(state: &ClientState) -> (Option<PathBuf>, String) {
    (
        state.session_images_dir(),
        state.snapshot["session"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    )
}
/// Insert clipboard text at the composer cursor, attaching it as an image first
/// when the text names one the workspace allows. Bracketed paste and the Ctrl+V
/// fallback share this so both behave the same. Returns whether the paste was
/// handled as an attachment or an attachment error.
fn paste_clipboard_text(
    state: &mut ClientState,
    interaction: &mut Interaction,
    editor: &mut Editor,
    text: &str,
) -> bool {
    if matches!(interaction.mode, Mode::Chat)
        && !interaction.masked()
        && let Some(workspace) = state.snapshot["workspace"].as_str()
    {
        let (session_images, session) = session_image_target(state);
        let target = session_images
            .as_deref()
            .map(|directory| (directory, session.as_str()));
        let before = interaction.pending_attachments().len();
        match interaction.attach_pasted_path(text, std::path::Path::new(workspace), target) {
            Ok(Some(label)) => {
                let count = interaction.pending_attachments().len();
                if count > before {
                    editor.insert_attachment_marker(count);
                }
                state.note(format!("Image attached: {label}"));
                return true;
            }
            Ok(None) => {}
            Err(error) => {
                state.note(error);
                return true;
            }
        }
    }
    let clean: String = spore_tui::normalize_newlines(text)
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .collect();
    if matches!(interaction.mode, Mode::Chat) && !interaction.masked() {
        editor.insert_paste(&clean);
    } else {
        for character in clean.chars() {
            editor.insert(character);
        }
    }
    false
}
/// Ask the terminal for the modes the interactive UI needs. Unsupported
/// sequences are ignored, so plain terminals keep working.
fn setup_terminal(
    workspace: &std::path::Path,
) -> io::Result<ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>> {
    let terminal = ratatui::try_init()?;
    crossterm::execute!(std::io::stdout(), crossterm::event::EnableBracketedPaste)?;
    let _ = crossterm::execute!(
        std::io::stdout(),
        crossterm::style::Print("\x1b[22;0t"),
        crossterm::terminal::SetTitle(window_title(workspace))
    );
    // Ctrl+Backspace reaches us as a bare 0x08 (indistinguishable from Backspace)
    // unless the terminal reports keys with modifiers. Ask supporting terminals
    // (kitty, ghostty, wezterm, foot, kitty-aware tmux) to disambiguate; others
    // ignore the sequence. Alternate keys carry the shifted character, so Kitty
    // does not have to send `a` plus Shift for a capital `A`.
    let _ = crossterm::execute!(
        std::io::stdout(),
        // tmux/xterm negotiate modified keys with modifyOtherKeys, not Kitty flags.
        crossterm::style::Print("\x1b[>4;2m"),
        crossterm::event::PushKeyboardEnhancementFlags(
            crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | crossterm::event::KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
                | crossterm::event::KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
        )
    );
    Ok(terminal)
}

async fn refresh_requests(
    state: &mut ClientState,
    interaction: &mut Interaction,
    connection: &mut Connection,
) -> io::Result<()> {
    if let Some(action) = interaction.history_request(state) {
        dispatch(action, state, interaction, connection).await?;
    }
    if let Some(action) = interaction.detached_request(state) {
        dispatch(action, state, interaction, connection).await?;
    }
    if let Some(action) = interaction.job_refresh() {
        dispatch(action, state, interaction, connection).await?;
    }
    if let Some(url) = interaction.take_login_open() {
        state.desktop_requests.push(DesktopRequest::OpenUrl(url));
    }
    if let Some(action) = interaction.refresh_settings() {
        dispatch(action, state, interaction, connection).await?;
    }
    if let Some(action) = interaction.goal_sync_request(state) {
        dispatch(action, state, interaction, connection).await?;
    }
    if let Some(action) = interaction.settings_retry_request() {
        dispatch(action, state, interaction, connection).await?;
    }
    if let Some(action) = interaction.quota_refresh(state) {
        dispatch(action, state, interaction, connection).await?;
    }
    if let Some(action) = interaction.refresh_goal_completions(state) {
        dispatch(action, state, interaction, connection).await?;
    }
    if state.ready
        && !state.busy
        && interaction.can_send_queued()
        && let Some(queued) = state.queued.pop_front()
    {
        submit_queued(&queued, state, interaction, connection).await?;
    }
    Ok(())
}

fn finish_startup(state: &ClientState, interaction: &mut Interaction, startup: &mut Startup) {
    if !state.ready {
        return;
    }
    let Some(profile) = startup.finish(Outcome::Ready, &state.snapshot) else {
        return;
    };
    interaction.latest_startup = Some(profile.clone());
    if let Some(directory) = startup.directory().map(ToOwned::to_owned) {
        tokio::task::spawn_blocking(move || {
            let _ = profiling::save(&directory, &profile);
        });
    }
}

async fn send_after_frame(
    finished: bool,
    state: &mut ClientState,
    interaction: &mut Interaction,
    connection: &mut Connection,
) -> io::Result<()> {
    if finished
        && interaction.is_chat()
        && let Some(queued) = state.queued.pop_front()
    {
        submit_queued(&queued, state, interaction, connection).await?;
    }
    if interaction.is_chat()
        && state.ready
        && !state.busy
        && let Some(text) = interaction.take_deferred_prompt()
    {
        submit(&text, state, interaction, connection).await?;
    }
    Ok(())
}

/// Keep the composer history on the open session. A resume, a new chat, or a
/// branch changes the identity, so `Up` must browse that session's prompts only.
fn sync_history_session(persistence: &mut DraftWriter, editor: &mut Editor, state: &ClientState) {
    let Some(session) = state.snapshot["session"].as_str() else {
        return;
    };
    if let Some(history) = persistence.select_session(session) {
        let history = seed_history_from_chat(history, &state.entries);
        editor.load_history(history);
    }
}

/// Fill an empty per-session history from the open chat, so `Up` reaches the
/// prompts that this build did not store when they were sent. A stored list is
/// returned unchanged.
fn seed_history_from_chat(history: Vec<String>, entries: &[Entry]) -> Vec<String> {
    if !history.is_empty() {
        return history;
    }
    let mut seeded = Vec::new();
    for entry in entries.iter().filter(|entry| entry.role == "user") {
        spore_tui::persistence::remember_history(&mut seeded, &entry.text);
    }
    seeded
}

async fn receive_frame(
    value: serde_json::Value,
    state: &mut ClientState,
    interaction: &mut Interaction,
    editor: &mut Editor,
    startup: &mut Startup,
    connection: &mut Connection,
) -> io::Result<()> {
    let was_login = interaction.masked();
    if interaction.consume_login_notification(&value, state) {
        if was_login && !interaction.masked() {
            editor.clear();
        }
        return Ok(());
    }
    let accounts_state = value["method"] == "event" && value["params"]["event"] == "accounts_state";
    let goal_reply = interaction.pending_is_goal();
    let goal_fallback = goal_reply
        .then(|| spore_tui::commands::goal_result_note(&value))
        .flatten();
    interaction.receive(&value, state);
    if let Some(text) = interaction.take_pending_composer() {
        editor.clear();
        for character in text.chars() {
            editor.insert(character);
        }
    }
    let observed = interaction.ops_panel.is_some().then(|| value.clone());
    let finished = state.handle(value).map_err(io::Error::other)?.is_some();
    if let Some(note) = goal_fallback {
        let shown = state.command_note.is_some()
            || state
                .entries
                .last()
                .is_some_and(|entry| entry.role == "command");
        if !shown {
            state.command_block(note);
        }
    }
    finish_startup(state, interaction, startup);
    if state.reinitialize && !state.ready {
        state.reinitialize = false;
        let _ = connection
            .send(Command::Initialize { version: VERSION })
            .await?;
    }
    if let Some(value) = observed {
        interaction.observe_event(&value, state);
    }
    if accounts_state {
        let accounts = state.accounts.clone();
        interaction.accounts_changed(&accounts, state);
    }
    send_after_frame(finished, state, interaction, connection).await
}

fn save_draft_when_due(
    persistence: &mut DraftWriter,
    editor: &Editor,
    interaction: &Interaction,
    snapshot: &mut DraftSnapshot,
    save_at: &mut Option<std::time::Instant>,
    debounce: &mut DraftDebounce,
) {
    if !persistable_composer(interaction) {
        *save_at = None;
        debounce.reset();
        return;
    }
    let now = std::time::Instant::now();
    // Cursor movement and server frames do not rebuild the expanded text.
    let saved = snapshot.saved().to_owned();
    let due = debounce.deadline(snapshot.text(editor), &saved, now);
    *save_at = due;
    if due.is_some_and(|due| now >= due) {
        let text = snapshot.text(editor).to_owned();
        let _ = persistence.save_draft(&text);
        snapshot.mark_saved();
        *save_at = None;
        debounce.reset();
    }
}

fn session_id(state: &ClientState) -> String {
    state.snapshot["session"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// One clipboard read started by a paste key and applied when it returns.
struct PendingPaste {
    revision: u64,
    session: String,
    menu: bool,
}

enum ClipboardResult {
    Text(Result<Option<String>, String>),
    Image(Result<spore_tui::clipboard::ClipboardImage, String>),
}

/// A clipboard result may only enter the editor, menu, or session that asked
/// for it. Typing or a session switch between request and delivery discards it.
fn paste_still_applies(request: &PendingPaste, editor: &Editor, state: &ClientState) -> bool {
    request.revision == editor.revision() && request.session == session_id(state)
}

struct FramePainter<'a> {
    terminal: &'a mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    graphics: &'a mut spore_tui::graphics::Graphics,
    attachments: &'a mut spore_tui::attachment_graphics::AttachmentGraphics,
    drawn_size: &'a mut Option<(u16, u16)>,
    selection_buffer: &'a mut Option<ratatui::buffer::Buffer>,
    redraw: &'a mut spore_tui::redraw::Redraw,
}

impl FramePainter<'_> {
    fn draw(
        &mut self,
        state: &mut ClientState,
        interaction: &Interaction,
        editor: &Editor,
        completion: &mut Completion,
        anchor: Option<(u16, usize)>,
        pointer: (u16, u16),
    ) -> io::Result<()> {
        if !interaction.is_chat() || state.question.is_some() {
            self.attachments.clear(&mut io::stdout())?;
        }
        let allowed = matches!(interaction.mode, Mode::Chat)
            && interaction.settings.is_none()
            && state.question.is_none()
            && !matches!(interaction.mode, Mode::Picker(_))
            && !matches!(interaction.mode, Mode::Login { .. });
        completion.refresh_for_state(editor, allowed, state);
        let size = self.terminal.size()?;
        if spore_tui::redraw::resized(self.drawn_size, (size.width, size.height)) {
            self.graphics.invalidate(&mut io::stdout())?;
            self.attachments.invalidate(&mut io::stdout())?;
            self.terminal.clear()?;
        }
        let mut overlays = spore_tui::ui::Overlays::default();
        let mut result = Ok(());
        self.terminal.draw(|frame| {
            overlays = spore_tui::ui::draw_with_completion_native(
                frame,
                state,
                editor,
                0,
                interaction,
                completion,
                self.graphics.enabled(),
            );
            // tmux placeholders remain part of the Ratatui diff.
            result = self
                .graphics
                .prepare_frame(&mut io::stdout(), frame.buffer_mut(), overlays.greeting)
                .and_then(|()| {
                    self.attachments.prepare_frame(
                        &mut io::stdout(),
                        frame.buffer_mut(),
                        &overlays.attachments,
                    )
                });
            if state.selection.is_some() {
                *self.selection_buffer = Some(frame.buffer_mut().clone());
            }
        })?;
        result?;
        state.hold_transcript_position();
        if let Some(start) = anchor
            && let Some(end) = state.transcript_cell_clamped(pointer.0, pointer.1)
            && state.transcript_selection != Some((start, end))
        {
            state.transcript_selection = Some((start, end));
            self.redraw.changed();
        }
        self.graphics.show(&mut io::stdout(), overlays.greeting)?;
        self.attachments
            .show(&mut io::stdout(), &overlays.attachments)?;
        self.redraw.drawn(std::time::Instant::now());
        if self.terminal.size()? != size {
            self.redraw.changed();
        }
        Ok(())
    }
}

fn update_mouse_capture(interaction: &Interaction, captured: &mut bool) -> io::Result<()> {
    let wanted = interaction.captures_mouse() || interaction.is_chat();
    if wanted == *captured {
        return Ok(());
    }
    if wanted {
        crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture)?;
    } else {
        crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture)?;
    }
    *captured = wanted;
    Ok(())
}

async fn interactive(
    connection: &mut Connection,
    messages: &mut mpsc::Receiver<ServerMessage>,
    workspace: &std::path::Path,
    startup: &mut Startup,
) -> io::Result<()> {
    let _restore = Restore;
    let mut timing = spore_tui::frame_timing::Recorder::from_environment();
    let result = run_interactive(connection, messages, workspace, startup, &mut timing).await;
    // Enabled only by SPORE_UI_TIMING=1. Durations and fixed stage names only.
    if let Some(report) = timing.summary() {
        for line in report.lines() {
            eprintln!("{line}");
        }
    }
    result
}

async fn run_interactive(
    connection: &mut Connection,
    messages: &mut mpsc::Receiver<ServerMessage>,
    workspace: &std::path::Path,
    startup: &mut Startup,
    timing: &mut spore_tui::frame_timing::Recorder,
) -> io::Result<()> {
    let _restore = Restore;
    let mut persistence = DraftWriter::new(Persistence::load())?;
    let mut terminal = setup_terminal(workspace)?;
    let mut keys = spore_tui::terminal_events::TerminalEvents::new(EventStream::new());
    let mut redraw = spore_tui::redraw::Redraw::default();
    let mut drawn_size = None;
    let mut graphics = spore_tui::graphics::Graphics::new(spore_tui::graphics::detected());
    let mut attachment_graphics =
        spore_tui::attachment_graphics::AttachmentGraphics::new(graphics.enabled());
    let mut state = ClientState::default();
    state.status = "Connecting".into();
    let mut editor = Editor::default();
    let mut vim = spore_tui::vim::Vim::default();
    let mut vim_enabled = false;
    editor.load_history(persistence.history().to_vec());
    if let Some(draft) = persistence.set_workspace(workspace) {
        editor.restore_draft(&draft);
    }
    let mut last_saved_draft = DraftSnapshot::default();
    last_saved_draft.text(&editor);
    let mut draft_save_at = None;
    let mut draft_debounce = DraftDebounce::default();
    let (paste_tx, mut paste_rx) = mpsc::channel::<ClipboardResult>(4);
    let mut pending_paste: Option<PendingPaste> = None;
    let (desktop_tx, mut desktop_rx) = desktop_worker(run_desktop);
    let mut key_pressed: Option<std::time::Instant> = None;
    let mut completion = Completion::default();
    let mut interaction = Interaction::default();
    let mut quit = QuitGuard::default();
    let mut cancel = CancelGuard::default();
    let quit_clock = std::time::Instant::now();
    let mut mouse_captured = false;
    let mut selection_start: Option<(u16, u16)> = None;
    let mut selection_end: Option<(u16, u16)> = None;
    // Anchor of a held transcript drag, in content cells, so scrolling while
    // the button stays down extends the selection instead of moving the
    // start onto other text.
    let mut transcript_anchor: Option<(u16, usize)> = None;
    // Last pointer cell, used to extend a held drag when the view scrolls.
    let mut pointer = (0u16, 0u16);
    // Snapshot of the rendered buffer captured while a selection is active.
    // After `Terminal::draw` the terminal's current buffer is the back buffer,
    // so copying from it on mouse-up would yield empty or stale text.
    let mut selection_buffer: Option<ratatui::buffer::Buffer> = None;
    // The proxy panel refreshes itself while it stays open. A slower interval
    // keeps a local read cheap and never queues a second request.
    const PROXY_POLL: std::time::Duration = std::time::Duration::from_secs(2);
    let mut proxy_poll_at: Option<std::time::Instant> = None;
    startup.requested();
    connection
        .send(Command::Initialize { version: VERSION })
        .await?;
    spore_tui::attachment_preview::defer_decoding();
    loop {
        // Chat needs wheel scrolling and tool-header clicks. Capture reports
        // motion events too, but those are filtered below so inline graphics
        // never flicker from pointer movement alone.
        update_mouse_capture(&interaction, &mut mouse_captured)?;
        refresh_requests(&mut state, &mut interaction, connection).await?;
        for request in state.desktop_requests.drain(..) {
            let _ = desktop_tx.send(request);
        }
        let now = std::time::Instant::now();
        if state.refresh_footer_git() {
            redraw.changed();
        }
        if spore_tui::attachment_preview::take_finished() {
            redraw.changed();
        }
        if state.refresh_pending_preview() {
            redraw.changed();
        }
        if startup.warn(now) {
            state.note("Session is taking too long to initialize");
            redraw.changed();
        }
        let pending_window_revealed = interaction.reveal_pending_window(now);
        if state.expire_notices(now) || pending_window_revealed {
            redraw.changed();
        }
        let active = (state.busy || state.is_compacting())
            && interaction.settings.is_none()
            && matches!(interaction.mode, Mode::Chat);
        if redraw.ready(now, active) {
            let draw_started = std::time::Instant::now();
            FramePainter {
                terminal: &mut terminal,
                graphics: &mut graphics,
                attachments: &mut attachment_graphics,
                drawn_size: &mut drawn_size,
                selection_buffer: &mut selection_buffer,
                redraw: &mut redraw,
            }
            .draw(
                &mut state,
                &interaction,
                &editor,
                &mut completion,
                transcript_anchor,
                pointer,
            )?;
            timing.draw(draw_started.elapsed());
            if let Some(pressed) = key_pressed {
                timing.input(pressed.elapsed());
                key_pressed = None;
            }
        }
        // Coalesce draft writes so disk syncs do not run on every keystroke.
        // Save after drawing, and never persist secret or modal input.
        let persist_started = std::time::Instant::now();
        save_draft_when_due(
            &mut persistence,
            &editor,
            &interaction,
            &mut last_saved_draft,
            &mut draft_save_at,
            &mut draft_debounce,
        );
        timing.persist(persist_started.elapsed());
        if persistence.take_error() {
            state.note("Composer draft could not be saved");
            redraw.changed();
        }
        // Drain requests the writer queue could not accept yet. This never waits.
        if let Err(error) = connection.flush_pending() {
            state.note(error.to_string());
            redraw.changed();
        }
        if state.proxy_status.is_some() {
            if proxy_poll_at.is_none() {
                proxy_poll_at = Some(now + PROXY_POLL);
            }
        } else {
            proxy_poll_at = None;
        }
        let deadline = [
            draft_save_at,
            persistence.deadline(),
            state.footer_git_deadline(),
            state.pending_preview_deadline(),
            spore_tui::attachment_preview::decode_deadline(),
            redraw.deadline(std::time::Instant::now(), active),
            state.notice_deadline(),
            interaction.pending_window_deadline(),
            interaction.job_refresh_deadline(),
            interaction.quota_refresh_deadline(&state),
            proxy_poll_at,
            startup.deadline(),
            connection
                .has_pending_requests()
                .then(|| std::time::Instant::now() + std::time::Duration::from_millis(5)),
        ]
        .into_iter()
        .flatten()
        .min();
        tokio::select! {
            _=async {match deadline {Some(time)=>tokio::time::sleep_until(tokio::time::Instant::from_std(time)).await,None=>std::future::pending().await}}=>{
                if proxy_poll_at.is_some_and(|at| at <= std::time::Instant::now())
                    && state.proxy_status.is_some()
                    && interaction.settings.is_none()
                    && !interaction.has_pending()
                {
                    proxy_poll_at = Some(std::time::Instant::now() + PROXY_POLL);
                    let logs = state
                        .proxy_status
                        .as_ref()
                        .is_some_and(|status| status["view"] == "logs");
                    let command = if logs { "/api-proxy log" } else { "/api-proxy status" };
                    state.proxy_polling = true;
                    match interaction.submit(command, &mut state) {
                        Ok(Some(action)) => {
                            dispatch(action, &mut state, &mut interaction, connection).await?
                        }
                        Ok(None) => state.proxy_polling = false,
                        Err(error) => {
                            state.proxy_polling = false;
                            state.note(error);
                        }
                    }
                    redraw.changed();
                }
            }
            Some(reply)=desktop_rx.recv()=>{
                apply_desktop_reply(&mut state, reply)?;
                redraw.changed();
            }
            paste=paste_rx.recv()=>{
                let Some(result)=paste else{continue};
                let Some(request)=pending_paste.take() else{continue};
                if !paste_still_applies(&request, &editor, &state) {
                    state.note("Clipboard result discarded because the input or session changed. Paste again.");
                    redraw.changed();
                    continue;
                }
                match result {
                    ClipboardResult::Text(Ok(Some(text))) if !text.is_empty() => {
                        let filled = (request.menu && interaction.paste_into_menu(&text))
                            || paste_clipboard_text(&mut state, &mut interaction, &mut editor, &text);
                        if !filled && request.menu {
                            state.note("The clipboard text does not fit this field. Paste again.");
                        }
                        redraw.changed();
                    }
                    ClipboardResult::Text(Ok(_)) => state.note("Nothing in the clipboard."),
                    ClipboardResult::Text(Err(error)) => state.note(error),
                    ClipboardResult::Image(Err(error)) => state.note(error),
                    ClipboardResult::Image(Ok(spore_tui::clipboard::ClipboardImage::Image(bytes))) => {
                        if let Some(workspace)=state.snapshot["workspace"].as_str() {
                            let (session_images, session) = session_image_target(&state);
                            let target = session_images.as_deref().map(|directory| (directory, session.as_str()));
                            let before = interaction.pending_attachments().len();
                            match interaction.attach_image_bytes(&bytes, std::path::Path::new(workspace), target) {
                                Ok(Some(label)) => {
                                    let count = interaction.pending_attachments().len();
                                    if count > before {
                                        editor.insert_attachment_marker(count);
                                    }
                                    state.note(format!("Image attached: {label}"));
                                    redraw.changed();
                                }
                                Ok(None) => {}
                                Err(error) => state.note(error),
                            }
                        }
                    }
                    ClipboardResult::Image(Ok(spore_tui::clipboard::ClipboardImage::TooLarge)) => state.note(
                        "Clipboard image is too large to read (over 32 MiB). Copy a smaller image.",
                    ),
                    ClipboardResult::Image(Ok(spore_tui::clipboard::ClipboardImage::Unsupported(mime))) => state.note(format!(
                        "Clipboard image ({mime}) could not be read; use PNG, JPEG, or WebP."
                    )),
                    ClipboardResult::Image(Ok(spore_tui::clipboard::ClipboardImage::None)) => {
                        state.note("Nothing in the clipboard.")
                    }
                }
            }
            incoming=messages.recv()=>match incoming{
                Some(ServerMessage::Frame(value))=>{
                    redraw.changed();
                    receive_frame(value, &mut state, &mut interaction, &mut editor, startup, connection).await?;
                    sync_history_session(&mut persistence, &mut editor, &state);
                }
                Some(ServerMessage::Diagnostic(text))=>{state.note(text.trim());redraw.changed();},
                Some(ServerMessage::Closed(text))=>{
                    save_before_exit(&mut persistence,&editor,&interaction,&mut last_saved_draft)?;
                    interaction.disconnected();
                    state.disconnected();return Err(io::Error::other(text));
                },
                None=>{
                    save_before_exit(&mut persistence,&editor,&interaction,&mut last_saved_draft)?;
                    interaction.disconnected();
                    state.disconnected();return Err(io::Error::other("server disconnected"));
                },
            },
            key=keys.next()=>{
                let Some(key)=key else{
                    save_before_exit(&mut persistence,&editor,&interaction,&mut last_saved_draft)?;
                    return Ok(());
                };
                let event = key?;
                if matches!(event, InputEvent::Mouse(_)) && !mouse_captured { continue; }
                if !matches!(event, InputEvent::Mouse(_)) { redraw.changed(); state.expire_footer_git(); }
                // Only a non-mouse event starts the key-to-frame measurement.
                if timing.enabled() && matches!(event, InputEvent::Key(_)) {
                    key_pressed = Some(std::time::Instant::now());
                }
                // FramePainter compares the actual dimensions before invalidating
                // graphics. A redundant resize notification must not delete images.
                if let InputEvent::Key(key) = &event {
                    trace_key(key, interaction.masked());
                    if key.kind==KeyEventKind::Release{continue;}
                    state.composer_manual_scroll.set(None);
                    if let Some(scroll) = state.help_scroll.as_mut().filter(|_| state.approval.is_none() && state.question.is_none()) {
                        let max = state.help_max_scroll.get();
                        *scroll = (*scroll).min(max);
                        if let Some(query) = state.help_search.as_mut() {
                            match key.code {
                                KeyCode::Esc => { state.help_search = None; state.help_match = None; state.help_match_row = None; }
                                KeyCode::Enter => state.help_search = None,
                                KeyCode::Backspace => { query.pop(); }
                                KeyCode::Char(ch) => query.push(ch),
                                _ => {}
                            }
                            if state.help_search.is_some() { state.help_match = state.help_search.clone(); }
                            if let Some(query) = state.help_search.as_ref().filter(|q| !q.is_empty()) {
                                let width = terminal.size()?.width.saturating_sub(3).max(1);
                                let rows = spore_tui::components::wrap_lines(spore_tui::help::TEXT, usize::from(width));
                                if let Some(index) = rows.iter().position(|row| row.to_lowercase().contains(&query.to_lowercase())) {
                                    state.help_match_row = Some(index);
                                    let middle = usize::from(terminal.size()?.height.saturating_sub(2)) / 2;
                                    *scroll = (index.saturating_sub(middle).min(usize::from(u16::MAX)) as u16).min(max);
                                }
                            }
                        } else { match key.code {
                            KeyCode::Char('/') => state.help_search = Some(String::new()),
                            KeyCode::Char(ch @ ('n' | 'N')) if state.help_match.is_some() => {
                                let size = terminal.size()?;
                                let rows = spore_tui::components::wrap_lines(spore_tui::help::TEXT, usize::from(size.width.saturating_sub(3).max(1)));
                                let query = state.help_match.as_deref().unwrap_or_default().to_lowercase();
                                let matches: Vec<usize> = rows.iter().enumerate().filter_map(|(i, row)| (!query.is_empty() && row.to_lowercase().contains(&query)).then_some(i)).collect();
                                let current = state.help_match_row.unwrap_or(0);
                                let next = if ch == 'N' {
                                    matches.iter().rev().copied().find(|i| *i < current).or_else(|| matches.last().copied())
                                } else {
                                    matches.iter().copied().find(|i| *i > current).or_else(|| matches.first().copied())
                                };
                                if let Some(index) = next {
                                    state.help_match_row = Some(index);
                                    *scroll = (index.saturating_sub(usize::from(size.height.saturating_sub(2)) / 2).min(usize::from(u16::MAX)) as u16).min(max);
                                }
                            }
                            KeyCode::Esc if state.help_match.is_some() => { state.help_match = None; state.help_match_row = None; }
                            KeyCode::Up => *scroll = scroll.saturating_sub(1),
                            KeyCode::Down => *scroll = scroll.saturating_add(1).min(max),
                            KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
                            KeyCode::PageDown => *scroll = scroll.saturating_add(10).min(max),
                            KeyCode::Home => *scroll = 0,
                            KeyCode::End => *scroll = max,
                            KeyCode::Esc => {
                                state.help_scroll = None;
                                state.overlay_text = None;
                            }
                            _ => {}
                        } }
                        cancel.reset();
                        quit.reset();
                        redraw.changed();
                        continue;
                    }
                    let control=key.modifiers.contains(KeyModifiers::CONTROL);
                    let alt=key.modifiers.contains(KeyModifiers::ALT);
                    let shift=key.modifiers.contains(KeyModifiers::SHIFT);
                    let copy_key = copy_shortcut(*key);
                    let ctrl_c=control && !shift && !alt && key.code==KeyCode::Char('c');
                    if copy_key && (interaction.settings.is_some()
                        || (!state.transcript_focused && editor.has_selection())
                        || (state.transcript_selection.is_none() && state.selection.is_none())) {
                        let text = if let Some(window) = &interaction.settings {
                            if let Some((_, field)) = &window.editing {
                                field.selected_text()
                            } else if window.search.is_some() {
                                window.search_editor.selected_text()
                            } else {
                                None
                            }
                        } else {
                            editor.selected_text()
                        };
                        if let Some(text) = text {
                            copy_transcript_text(&mut state, &text);
                        } else {
                            state.note("Select text before copying.");
                        }
                        continue;
                    }
                    if key.code != KeyCode::Esc {
                        cancel.reset();
                        state.cancel_prompt = false;
                    }
                    let quit_eligible=ctrl_c
                        && !state.busy
                        && editor.text().is_empty()
                        && interaction.is_chat()
                        && state.approval.is_none()
                        && state.question.is_none()
                        && !interaction.confirming()
                        && !state.show_agents
                        && !state.show_tasks
                        && state.proxy_status.is_none();
                    // Every other key, busy turn, populated composer, or modal
                    // breaks the triple-Ctrl+C sequence.
                    if !quit_eligible { quit.reset(); }
                    if interaction.is_chat() && interaction.settings.is_none()
                        && state.question.is_none() && state.approval.is_none()
                        && !interaction.confirming() && !state.show_agents && !state.show_tasks
                        && state.proxy_status.is_none()
                        && handle_transcript_key(*key, &mut state).await
                    {
                        redraw.changed();
                        continue;
                    }
                    if state.transcript_selection.is_some() {
                        let yank_shortcut = !control
                            && !alt
                            && matches!(key.code, KeyCode::Char('y' | 'Y'));
                        if copy_key || yank_shortcut {
                            copy_transcript_selection(&mut state);
                            state.transcript_selection = None;
                            redraw.changed();
                            continue;
                        }
                        if key.code == KeyCode::Esc {
                            state.transcript_selection = None;
                            redraw.changed();
                            continue;
                        }
                        // Any other key dismisses the highlight and then falls
                        // through to the composer, so typing works immediately
                        // after selecting transcript text.
                        state.transcript_selection = None;
                        redraw.changed();
                    }
                    if state.selection.is_some() {
                        let points = state.selection;
                        let yank_shortcut = !control
                            && !alt
                            && matches!(key.code, KeyCode::Char('y' | 'Y'));
                        if copy_key || yank_shortcut {
                            if let Some((start, end)) = points {
                                copy_region(&mut state, selection_buffer.as_ref(), start, end);
                            }
                            state.selection = None;
                            selection_buffer = None;
                            redraw.changed();
                            continue;
                        }
                        if key.code == KeyCode::Esc {
                            state.selection = None;
                            selection_buffer = None;
                            redraw.changed();
                            continue;
                        }
                        // Any other key dismisses the highlight and then falls
                        // through to the composer, so typing works immediately
                        // after selecting transcript text.
                        state.selection = None;
                        selection_buffer = None;
                        redraw.changed();
                    }
                    if vim_enabled != state.preferences.vim {
                        vim_enabled = state.preferences.vim;
                        vim = spore_tui::vim::Vim::default();
                        state.vim_command = None;
                        crossterm::execute!(io::stdout(), crossterm::cursor::SetCursorStyle::DefaultUserShape)?;
                        cancel.reset();
                        state.cancel_prompt = false;
                    }
                    if vim_enabled && interaction.is_chat() && interaction.settings.is_none()
                        && state.question.is_none() && state.approval.is_none()
                        && !interaction.confirming() && !state.show_agents && !state.show_tasks
                        && state.proxy_status.is_none() && !state.transcript_focused
                        && (!completion.is_open() || key.code == KeyCode::Esc)
                    {
                        if let Some(area) = state.composer_area.get() {
                            vim.set_composer_width(usize::from(area.width));
                        }
                        let handled = vim.key_with_cancel(*key, &mut editor, &mut cancel);
                        let recalled = vim.take_history_recall();
                        state.vim_mode.set(vim.mode);
                        state.vim_command = vim.command_line().map(str::to_owned);
                        if let Some(text) = vim.take_clipboard_yank() {
                            copy_transcript_text(&mut state, &text);
                        }
                        if let Some(notice) = vim.take_notice() {
                            state.note(notice);
                        }
                        let shape = if vim.mode == spore_tui::vim::Mode::Insert {
                            crossterm::cursor::SetCursorStyle::SteadyBar
                        } else {
                            crossterm::cursor::SetCursorStyle::SteadyBlock
                        };
                        crossterm::execute!(io::stdout(), shape)?;
                        if handled {
                            // A history recall must not reopen the command menu
                            // on its own. Typing still opens it.
                            if key.code == KeyCode::Esc || recalled {
                                completion.dismiss(&editor);
                            }
                            cancel.reset();
                            state.cancel_prompt = false;
                            redraw.input_changed();
                            continue;
                        }
                    }
                    if key.code == KeyCode::Char('d') && control && editor.text().is_empty()
                        && interaction.ops_panel.is_none()
                        && interaction.agent_view.is_none()
                    {
                        save_before_exit(&mut persistence,&editor,&interaction,&mut last_saved_draft)?;
                        return Ok(());
                    }
                    if let Some(approval) = &state.approval {
                        let choices = spore_tui::APPROVAL_CHOICES.len();
                        let decision = if key.code == KeyCode::Esc {
                            Some((false, false))
                        } else if matches!(key.code, KeyCode::Up | KeyCode::Left) {
                            state.approval_cursor = state.approval_cursor.saturating_sub(1);
                            None
                        } else if matches!(key.code, KeyCode::Down | KeyCode::Right | KeyCode::Tab) {
                            state.approval_cursor = (state.approval_cursor + 1).min(choices - 1);
                            None
                        } else if matches!(key.code, KeyCode::Enter) {
                            Some(spore_tui::approval_decision(state.approval_cursor))
                        } else if control && matches!(key.code, KeyCode::Char('a' | 'A')) {
                            Some((true, true))
                        } else if control && matches!(key.code, KeyCode::Char('y' | 'Y')) {
                            Some((
                                true,
                                matches!(key.code, KeyCode::Char('Y')) || shift,
                            ))
                        } else if control && matches!(key.code, KeyCode::Char('n' | 'c')) {
                            Some((false, false))
                        } else {
                            None
                        };
                        redraw.changed();
                        if let Some((allow, remember)) = decision {
                            connection.send(Command::ApproveTool { session: approval.session.clone(), id: approval.id.clone(), digest: approval.digest.clone(), allow, remember }).await?;
                            state.approval = None;
                        }
                        continue;
                    }
                    if let Some(question) = &mut state.question {
                        if control && !shift && !alt && key.code==KeyCode::Char('v') && question.is_editing() {
                            let id = question.question.id.clone();
                            state.desktop_requests.push(DesktopRequest::PasteQuestion(id));
                            continue;
                        }
                        if let Some(answer) = question.key(*key) { connection.send(answer).await?; }
                        continue;
                    }
                    if interaction.agent_view.is_some() {
                        match key.code {
                            KeyCode::Esc => interaction.close_agent_view(),
                            KeyCode::Char('b') if control => interaction.close_agent_view(),
                            KeyCode::Up => interaction.ops_scroll(-1),
                            KeyCode::Down => interaction.ops_scroll(1),
                            KeyCode::PageUp => interaction.ops_scroll(-10),
                            KeyCode::PageDown => interaction.ops_scroll(10),
                            KeyCode::Home => interaction.ops_scroll(-i32::from(u16::MAX) as isize),
                            KeyCode::End => interaction.ops_scroll(i32::from(u16::MAX) as isize),
                            _ => {}
                        }
                        continue;
                    }
                    if interaction.ops_panel.is_some() {
                        match key.code {
                            KeyCode::Esc => interaction.close_ops(),
                            KeyCode::Tab | KeyCode::Right => interaction.ops_switch_tab(true),
                            KeyCode::Left | KeyCode::BackTab => interaction.ops_switch_tab(false),
                            KeyCode::Up => interaction.ops_move(-1),
                            KeyCode::Down => interaction.ops_move(1),
                            KeyCode::Home => interaction.ops_home(),
                            KeyCode::End => interaction.ops_end(),
                            KeyCode::PageUp => interaction.ops_move(-10),
                            KeyCode::PageDown => interaction.ops_move(10),
                            KeyCode::Enter => {
                                if let Some(action) = interaction.open_selected_agent() {
                                    dispatch(action, &mut state, &mut interaction, connection).await?;
                                }
                            }
                            KeyCode::Char('d') => {
                                if let Some(action) = interaction.selected_job_cancel() {
                                    dispatch(action, &mut state, &mut interaction, connection).await?;
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }
                    if control && key.code == KeyCode::Char('t') && interaction.is_chat() {
                        if state.tasks.is_some() { state.show_tasks = !state.show_tasks; }
                        else { state.note("No task board is available for this launch"); }
                        continue;
                    }
                    if control && key.code == KeyCode::Char('g') && interaction.is_chat() {
                        if submit("/tree", &mut state, &mut interaction, connection).await? {
                            editor.clear();
                        }
                        continue;
                    }
                    if interaction.confirming() {
                        match key.code {
                            KeyCode::Enter | KeyCode::Char('y') if !control => {
                                if let Some(action) = interaction.confirm(true) {
                                    dispatch(action, &mut state, &mut interaction, connection).await?;
                                }
                            }
                            KeyCode::Esc | KeyCode::Char('n')
                                if interaction.confirm(false).is_none() =>
                            {
                                state.note("Action cancelled; the current session is unchanged.");
                            }
                            _ => {}
                        }
                        continue;
                    }
                    if state.proxy_status.is_some() {
                        if matches!(
                            key.code,
                            KeyCode::Up
                                | KeyCode::Down
                                | KeyCode::PageUp
                                | KeyCode::PageDown
                                | KeyCode::Home
                                | KeyCode::End
                        ) {
                            // The panel text moves under the highlight, so a
                            // screen-cell selection can no longer be trusted.
                            state.clear_selection();
                        }
                        match key.code {
                            KeyCode::Esc => state.proxy_status = None,
                            KeyCode::Char('l' | 'L' | 's' | 'S') if !control && !alt => {
                                let command = if matches!(key.code, KeyCode::Char('l' | 'L')) { "/api-proxy log" } else { "/api-proxy status" };
                                match interaction.submit(command, &mut state) {
                                    Ok(Some(action)) => dispatch(action, &mut state, &mut interaction, connection).await?,
                                    Ok(None) => {},
                                    Err(error) => state.note(error),
                                }
                            }
                            KeyCode::Up => state.proxy_scroll = state.proxy_scroll.saturating_sub(1),
                            KeyCode::Down => state.proxy_scroll = state.proxy_scroll.saturating_add(1),
                            KeyCode::PageUp => state.proxy_scroll = state.proxy_scroll.saturating_sub(10),
                            KeyCode::PageDown => state.proxy_scroll = state.proxy_scroll.saturating_add(10),
                            KeyCode::Home => state.proxy_scroll = 0,
                            KeyCode::End => state.proxy_scroll = u16::MAX,
                            KeyCode::Char('c') if !control && !alt => {
                                if let Some(status) = state.proxy_status.clone() {
                                    let text = spore_tui::proxy_panel::test_text(&status);
                                    copy_transcript_text(&mut state, &text);
                                }
                            }
                            _ => {}
                        }
                        redraw.changed();
                        continue;
                    }
                    if state.show_agents {
                        match key.code {
                            KeyCode::Esc => state.show_agents = false,
                            KeyCode::Up => state.agent_scroll = state.agent_scroll.saturating_sub(1),
                            KeyCode::Down => state.agent_scroll = state.agent_scroll.saturating_add(1),
                            KeyCode::PageUp => state.agent_scroll = state.agent_scroll.saturating_sub(10),
                            KeyCode::PageDown => state.agent_scroll = state.agent_scroll.saturating_add(10),
                            _ => {}
                        }
                        continue;
                    }
                    if state.show_tasks {
                        match key.code {
                            KeyCode::Esc => state.show_tasks = false,
                            KeyCode::Up => state.task_scroll = state.task_scroll.saturating_sub(1),
                            KeyCode::Down => state.task_scroll = state.task_scroll.saturating_add(1),
                            _ => {}
                        }
                        continue;
                    }
                    if control && !alt && key.code==KeyCode::Char('s') && matches!(interaction.mode,Mode::Chat) && interaction.settings.is_none() {
                        if !spore_tui::navigation::favorite_toggle(*key) {continue;}
                        match interaction.favorite_action(&mut state) {
                            Ok(action)=>dispatch(action,&mut state,&mut interaction,connection).await?,
                            Err(message)=>state.note(message),
                        }
                        continue;
                    }
                    if control && shift && matches!(key.code, KeyCode::Char('o' | 'O')) && interaction.is_chat() {
                        if !state.toggle_last_block() { state.note("No tool block is available to toggle."); }
                        continue;
                    }
                    if control && !shift && !alt && key.code==KeyCode::Char('o') && interaction.is_chat(){
                        // A focused block toggles alone; moving the pointer away
                        // from every header restores the global expand/collapse.
                        if state.toggle_focused_block().is_none(){state.toggle_all_blocks();}
                        redraw.changed();
                        continue;
                    }
                    if paste_shortcut(*key) && (interaction.menu_accepts_paste() || interaction.accepts_composer_paste()) {
                        // The clipboard helpers use bounded timeouts of seconds.
                        // Read them off the input path and apply the result later,
                        // never inside the key that asked for it.
                        if pending_paste.is_some() {
                            state.note("Clipboard read is already running.");
                            continue;
                        }
                        let menu = interaction.menu_accepts_paste()
                            && !interaction.accepts_composer_paste();
                        pending_paste = Some(PendingPaste {
                            revision: editor.revision(),
                            session: session_id(&state),
                            menu,
                        });
                        let sender = paste_tx.clone();
                        tokio::spawn(async move {
                            let result = if menu {
                                ClipboardResult::Text(
                                    spore_tui::clipboard::read_text()
                                        .await
                                        .map_err(|error| error.to_string()),
                                )
                            } else {
                                match spore_tui::clipboard::read_image().await {
                                    Ok(spore_tui::clipboard::ClipboardImage::None) => {
                                        ClipboardResult::Text(
                                            spore_tui::clipboard::read_text()
                                                .await
                                                .map_err(|error| error.to_string()),
                                        )
                                    }
                                    Ok(image) => ClipboardResult::Image(Ok(image)),
                                    Err(error) => ClipboardResult::Image(Err(error.to_string())),
                                }
                            };
                            let _ = sender.send(result).await;
                        });
                        continue;
                    }
                    if control && !alt && !shift {
                        match key.code {
                            KeyCode::Home=>{
                                // A long page is read from its tail chunk, so
                                // jumping to the first line must load the head
                                // chunk before the renderer can reach the prompt.
                                let head=state.page_selected().then_some(state.pages.offset>0).filter(|long|*long).and(state.pages.index);
                                if let Some(index)=head {
                                    let submission=state.submissions;
                                    let session=state.pages.session.clone();
                                    state.pages.top_pending=true;
                                    interaction.page_session=session.clone();
                                    dispatch(Action{command:Command::ReadInteraction{index:Some(index),direction:0,offset:0,tail:false,session:session.clone()},pending:spore_tui::commands::Pending::Page{latest:state.pages.follow_latest,submission,detached:session.is_some()}},&mut state,&mut interaction,connection).await?;
                                } else {
                                    state.scroll_page_top();
                                }
                                continue;
                            }
                            KeyCode::End=>{
                                if let Some(action)=scroll_page_end(&mut state) {
                                    interaction.page_session=state.pages.session.clone();
                                    dispatch(action,&mut state,&mut interaction,connection).await?;
                                }
                                continue;
                            }
                            _=>{}
                        }
                    }
                    if interaction.is_chat() {
                        if let Some(command)=spore_tui::navigation::command(*key,&state) {
                            let latest=matches!(command,Command::ReadInteraction{index:None,direction:0,..});
                            let session=if let Command::ReadInteraction{session,..}=&command{session.clone()}else{None};
                            interaction.page_session=session.clone();
                            let submission=state.submissions;
                            dispatch(Action{command,pending:spore_tui::commands::Pending::Page{latest,submission,detached:session.is_some()}},&mut state,&mut interaction,connection).await?;continue;
                        }
                        let offset=if control && key.code==KeyCode::Char('n'){state.pages.next_offset}else if control && key.code==KeyCode::Char('p') && state.pages.offset>0{Some(state.pages.offset.saturating_sub(24_000))}else{None};
                        if let Some(offset)=offset {
                            let submission=state.submissions;
                            let session=state.pages.session.clone();
                            interaction.page_session=session.clone();
                            dispatch(Action{command:Command::ReadInteraction{index:state.pages.index,direction:0,offset,tail:false,session:session.clone()},pending:spore_tui::commands::Pending::Page{latest:state.pages.follow_latest,submission,detached:session.is_some()}},&mut state,&mut interaction,connection).await?;continue;
                        }
                    }
                    if matches!(interaction.mode,Mode::Chat) && let Some(window)=&mut interaction.settings {
                        match window.key(*key) {
                            spore_tui::settings::Effect::Close=>{interaction.settings=None;},
                            spore_tui::settings::Effect::Apply(update)=>{dispatch(Action{command:Command::ApplySettings(update),pending:spore_tui::commands::Pending::Settings},&mut state,&mut interaction,connection).await?;},
                            spore_tui::settings::Effect::InstallExtension(name)=>{dispatch(Action{command:Command::InstallExtension{name},pending:spore_tui::commands::Pending::Settings},&mut state,&mut interaction,connection).await?;},
                            effect @ (spore_tui::settings::Effect::Models|spore_tui::settings::Effect::Login|spore_tui::settings::Effect::Accounts(_))=>{
                                let command=match effect {spore_tui::settings::Effect::Models=>"/model".to_owned(),spore_tui::settings::Effect::Accounts(provider)=>format!("/accounts {provider}"),_=>"/login".to_owned()};
                                match interaction.submit(&command,&mut state){Ok(Some(action))=>dispatch(action,&mut state,&mut interaction,connection).await?,Ok(None)=>{},Err(error)=>state.note(error)}
                            },
                            spore_tui::settings::Effect::Usage=>{dispatch(Action{command:Command::Usage,pending:spore_tui::commands::Pending::AuthUsage},&mut state,&mut interaction,connection).await?;},
                            spore_tui::settings::Effect::Goals=>{dispatch(Action{command:Command::GoalList,pending:spore_tui::commands::Pending::GoalManage},&mut state,&mut interaction,connection).await?;},
                            spore_tui::settings::Effect::Yolo=>{
                                interaction.confirmation=Some(spore_tui::commands::Confirmation{
                                    prompt:"Switch YOLO for this session? YOLO allows unrestricted file access, including credentials, secrets, and files outside the workspace.".into(),
                                    action:Action{command:Command::SetYolo{on:None},pending:spore_tui::commands::Pending::State},
                                });
                            },
                            spore_tui::settings::Effect::Permissions(list)=>{interaction.permission_start=spore_tui::commands::permissions::List::ALL.iter().position(|entry|entry.name()==list);dispatch(Action{command:Command::PermissionList,pending:spore_tui::commands::Pending::PermissionList},&mut state,&mut interaction,connection).await?;},
                            spore_tui::settings::Effect::None=>{},
                        }
                        continue;
                    }
                    if (key.code == KeyCode::Esc || (key.code == KeyCode::Char('c') && control)) && !interaction.is_chat() {
                        if interaction.back(){editor.clear();continue;}
                        connection.send(Command::LoginCancel).await?;
                        interaction.cancel();editor.clear();continue;
                    }
                    if matches!(&interaction.mode, Mode::Picker(p) if p.kind == PickerKind::Permissions) {
                        if let Some(action) = interaction.permission_key(*key) {
                            dispatch(action, &mut state, &mut interaction, connection).await?;
                        }
                        editor.clear();
                        continue;
                    }
                    if matches!(interaction.mode, Mode::Picker(_)) {
                        match key.code {
                            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab
                                if matches!(&interaction.mode, Mode::Picker(p) if p.kind == PickerKind::Models && !p.searching) =>
                            {
                                interaction.toggle_focus();
                            }
                            KeyCode::Up if alt && matches!(&interaction.mode, Mode::Picker(p) if p.kind == PickerKind::Accounts) => {
                                if let Some(action)=interaction.move_account(-1){dispatch(action,&mut state,&mut interaction,connection).await?;}
                            }
                            KeyCode::Down if alt && matches!(&interaction.mode, Mode::Picker(p) if p.kind == PickerKind::Accounts) => {
                                if let Some(action)=interaction.move_account(1){dispatch(action,&mut state,&mut interaction,connection).await?;}
                            }
                            KeyCode::Up => interaction.move_selection(-1),
                            KeyCode::Down => interaction.move_selection(1),
                            KeyCode::PageUp => interaction.move_selection(-6),
                            KeyCode::PageDown => interaction.move_selection(6),
                            KeyCode::Home => interaction.move_selection(-isize::MAX),
                            KeyCode::End => interaction.move_selection(isize::MAX),
                            KeyCode::Enter => {
                                if matches!(&interaction.mode, Mode::Picker(p) if p.rail_focused()) {
                                    interaction.focus_models();
                                } else if let Some(action)=interaction.choose(){
                                    dispatch(action,&mut state,&mut interaction,connection).await?;
                                }
                                editor.clear();
                            },
                            KeyCode::Char('a') if !control && matches!(&interaction.mode, Mode::Picker(p) if p.kind == PickerKind::Goals) => {
                                if let Some(text) = interaction.create_goal() {
                                    editor.clear();
                                    for character in text.chars() {
                                        editor.insert(character);
                                    }
                                    state.note("Type a name for the current goal, then press Enter.");
                                }
                            }
                            KeyCode::Char('e') if !control && matches!(&interaction.mode, Mode::Picker(p) if p.kind == PickerKind::Goals) => {
                                match interaction.edit_selected_goal() {
                                    Ok(action) => dispatch(action, &mut state, &mut interaction, connection).await?,
                                    Err(note) => state.note(note),
                                }
                            }
                            KeyCode::Char('d') if !control && matches!(&interaction.mode, Mode::Picker(p) if p.kind == PickerKind::Goals) => {
                                if let Err(note) = interaction.delete_selected_goal() {
                                    state.note(note);
                                }
                            }
                            _ if is_add_model_shortcut(key.code,key.modifiers,interaction.can_add_model())=>interaction.add_model_form(),
                            KeyCode::Char('d') if !control && matches!(&interaction.mode, Mode::Picker(p) if p.kind == PickerKind::Models && !p.searching) => {
                                if let Err(note) = interaction.remove_selected_model() {
                                    state.note(note);
                                }
                            }
                            KeyCode::Char('a') if !control && interaction.can_add_account()=>{
                                if let Some(action)=interaction.add_account(){dispatch(action,&mut state,&mut interaction,connection).await?;}
                            },
                            KeyCode::Char('f'|'F') if control && !alt && matches!(&interaction.mode,Mode::Picker(p) if p.kind==PickerKind::Models)=> {
                                if let Some(action)=interaction.set_fallback_selected(shift){dispatch(action,&mut state,&mut interaction,connection).await?;}
                            },
                            KeyCode::Char('x'|'X') if !control && !alt && matches!(&interaction.mode,Mode::Picker(p) if p.kind==PickerKind::Sessions && !p.searching)=> {
                                interaction.delete_selected_session(&state);
                            },
                            KeyCode::Char('x'|'X') if matches!(&interaction.mode,Mode::Picker(p) if p.kind==PickerKind::Accounts)=> {
                                if let Some(action)=interaction.logout_selected(){dispatch(action,&mut state,&mut interaction,connection).await?;}
                            },
                            KeyCode::Char(' ') if matches!(&interaction.mode,Mode::Picker(p) if p.kind==PickerKind::Goals && !p.searching)=> {
                                interaction.toggle_goal_expansion();
                            },
                            KeyCode::Char(' ') if matches!(&interaction.mode,Mode::Picker(p) if p.kind==PickerKind::Usage)=> {
                                interaction.toggle_usage_detail();
                            },
                            KeyCode::Char(c) if !control=>interaction.picker_text(typed_char(key).unwrap_or(c)),
                            KeyCode::Backspace=>interaction.picker_backspace(),
                            _ => {},
                        }
                        continue;
                    }
                    if matches!(interaction.mode, Mode::Waiting(_)) { continue; }
                    if let Some(shortcut)=interaction.login_shortcut(key.code,key.modifiers) {
                        let action=match shortcut {
                            LoginShortcut::Open=>LoginAction::Open,
                            LoginShortcut::Copy=>LoginAction::CopyCode,
                        };
                        apply_login_action(action,&interaction,&mut state);
                        continue;
                    }
                    let multiline_arrows=!vim_enabled && editor.multiline() && !completion.is_open() && matches!(key.code,KeyCode::Up|KeyCode::Down);
                    if !multiline_arrows && completion.handle_key(*key, &mut editor) {
                        redraw.input_changed();
                        continue;
                    }
                    redraw.input_changed();
                    match key.code{
                        KeyCode::Char('c') if control=>{
                            if state.can_cancel(){connection.send(Command::Cancel).await?;state.queued.clear();state.request_cancellation();quit.reset();cancel.reset();}
                            else if !editor.text().is_empty(){editor.clear();quit.reset();}
                            else {
                                match quit.press(quit_clock.elapsed().as_millis() as u64) {
                                    QuitAction::Quit=>{
                                        save_before_exit(&mut persistence,&editor,&interaction,&mut last_saved_draft)?;
                                        return Ok(());
                                    },
                                    action=>{if let Some(note)=action.note(){state.note(note);}}
                                }
                            }
                        },
                        KeyCode::Esc => {
                            let now = quit_clock.elapsed().as_millis() as u64;
                            if state.composer_escape(&mut cancel, now) {
                                connection.send(Command::Cancel).await?;
                                state.queued.clear();
                                state.request_cancellation();
                            }
                        },
                        KeyCode::Char('j') if control=>editor.insert('\n'),
                        // Shift+Enter (with or without Alt) always inserts a line.
                        KeyCode::Enter if shift=>editor.insert('\n'),
                        KeyCode::Enter => {
                            // Sending closes the completion popup so an error note
                            // is visible and the popup does not reopen for the same text.
                            completion.dismiss(&editor);
                            let text = editor.expanded_text();
                            let remember = !interaction.masked() && !matches!(interaction.mode,Mode::ModelInput{..});
                            // Alt+Enter steers only while a turn is active; when
                            // idle it is exactly plain Enter. Plain Enter uses
                            // the selected send mode, which defaults to steering.
                            let steer = alt && state.busy;
                            let accepted = if steer {
                                submit_steer(&text, &mut state, &mut interaction, connection).await?
                            } else {
                                submit(&text, &mut state, &mut interaction, connection).await?
                            };
                            if accepted {
                                vim = spore_tui::vim::Vim::default();
                                state.vim_mode.set(vim.mode);
                                if remember {
                                    editor.remember();
                                    persistence.remember(&text);
                                }
                                editor.clear();
                                if interaction.take_clear_composer() {
                                    editor.clear();
                                }
                                if let Some(text) = interaction.take_composer_replacement() {
                                    editor.clear();
                                    for character in text.chars() {
                                        editor.insert(character);
                                    }
                                }
                                if let Some(text) = interaction.take_composer_insert() {
                                    for character in text.chars() {
                                        editor.insert(character);
                                    }
                                }
                                // Submission consumed the draft; persist the empty
                                // state together with the newly remembered history.
                                let _ = persistence.clear_draft();
                                last_saved_draft.reset();
                                state.pages.scroll = 0;
                                state.transcript_scroll = 0;
                            }
                        },
                        KeyCode::Char('d') if control=>editor.delete(),
                        KeyCode::Backspace if alt||control=>editor.kill_word_left(),
                        KeyCode::Backspace=>editor.backspace(),
                        KeyCode::Delete if control=>editor.kill_word_right(),
                        KeyCode::Delete=>editor.delete(),
                        KeyCode::Char('a' | 'A') if control=>editor.select_all(),
                        KeyCode::Char('e') if control=>editor.end(),
                        KeyCode::Char('b') if control=>editor.left(),
                        KeyCode::Char('f') if control=>editor.right(),
                        KeyCode::Char('b') if alt=>editor.word_left(),
                        KeyCode::Char('f') if alt=>editor.word_right(),
                        KeyCode::Char('w') if control=>editor.kill_word_left(),
                        KeyCode::Char('d') if alt=>editor.kill_word_right(),
                        KeyCode::Char('u') if control=>editor.kill_to_line_start(),
                        KeyCode::Char('k') if control=>editor.kill_to_line_end(),
                        KeyCode::Char('y') if control=>{
                            match composer_copy_selection(&editor) {
                                Some(text) => {copy_transcript_text(&mut state, &text);}
                                None => editor.yank(),
                            }
                        },
                        KeyCode::Char('z') if control && shift=>{editor.redo();},
                        KeyCode::Char('Z') if control=>{editor.redo();},
                        KeyCode::Char('z') if control=>{editor.undo();},
                        KeyCode::Home if shift && (control || alt)=>editor.select_buffer_start(),
                        KeyCode::End if shift && (control || alt)=>editor.select_buffer_end(),
                        KeyCode::Home if shift=>match state.composer_area.get(){
                            Some(area)=>editor.select_home_visual(usize::from(area.width)),
                            None=>editor.select_home(),
                        },
                        KeyCode::End if shift=>match state.composer_area.get(){
                            Some(area)=>editor.select_end_visual(usize::from(area.width)),
                            None=>editor.select_end(),
                        },
                        KeyCode::Home if control && alt=>editor.buffer_start(),
                        KeyCode::End if control && alt=>editor.buffer_end(),
                        KeyCode::Home if alt=>editor.buffer_start(),
                        KeyCode::Home=>match state.composer_area.get(){
                            Some(area)=>editor.home_visual(usize::from(area.width)),
                            None=>editor.home(),
                        },
                        KeyCode::End=>match state.composer_area.get(){
                            Some(area)=>editor.end_visual(usize::from(area.width)),
                            None=>editor.end(),
                        },
                        KeyCode::Left if shift=>editor.select_left(),
                        KeyCode::Right if shift=>editor.select_right(),
                        // Vim-style selection aliases. The bare letters must keep
                        // typing, so they select only with Shift held under Ctrl.
                        // Terminals that drop the Shift bit still send the upper
                        // case letter, so match that with Control alone too.
                        KeyCode::Char('H') if control=>editor.select_left(),
                        KeyCode::Char('J') if control=>editor.select_down(),
                        KeyCode::Char('K') if control=>editor.select_up(),
                        KeyCode::Char('L') if control=>editor.select_right(),
                        KeyCode::Char('h') if control && shift=>editor.select_left(),
                        KeyCode::Char('j') if control && shift=>editor.select_down(),
                        KeyCode::Char('k') if control && shift=>editor.select_up(),
                        KeyCode::Char('l') if control && shift=>editor.select_right(),
                        KeyCode::Char('a' | 'A') if control && shift=>editor.select_all(),
                        KeyCode::Left if control=>editor.word_left(),
                        KeyCode::Right if control=>editor.word_right(),
                        KeyCode::Left=>editor.left(),
                        KeyCode::Right=>editor.right(),
                        KeyCode::Up if shift && interaction.is_chat()=>editor.select_up(),
                        KeyCode::Down if shift && interaction.is_chat()=>editor.select_down(),
                        KeyCode::Up if alt && interaction.is_chat()=>{
                            match state.recall_queued() {
                                None => state.note("No queued messages to recall."),
                                Some(queued) => {
                                    // The draft waits in the queue while the recalled
                                    // message is edited, with its own images.
                                    let current = editor.expanded_text();
                                    let pending = interaction.take_attachments();
                                    if !current.trim().is_empty() || !pending.is_empty() {
                                        state.queued.push_back(QueuedPrompt::new(current, pending));
                                    }
                                    interaction.set_attachments(queued.attachments.clone());
                                    editor.clear();
                                    for character in queued.text.chars() {
                                        editor.insert(character);
                                    }
                                    state.note("Recalled queued message for editing. Send it when ready.");
                                    // A recalled message must not open the
                                    // command menu before the user types.
                                    completion.dismiss(&editor);
                                    redraw.changed();
                                }
                            }
                        },
                        KeyCode::Up if interaction.is_chat() => {
                            let before = editor.text();
                            editor.up();
                            // A recalled entry can hold a path, mention, or slash
                            // token that reopens the popup. Close it so the next
                            // Up keeps walking history instead of moving a menu.
                            if editor.text() != before {
                                completion.dismiss(&editor);
                            }
                        },
                        KeyCode::Down if interaction.is_chat() => {
                            let before = editor.text();
                            editor.down();
                            if editor.text() != before {
                                completion.dismiss(&editor);
                            }
                        },
                        KeyCode::PageUp if interaction.is_chat()=>state.scroll_up(10),
                        KeyCode::PageDown if interaction.is_chat()=>state.scroll_down(10),
                        KeyCode::PageUp=>state.pages.scroll=state.pages.scroll.saturating_add(10),
                        KeyCode::PageDown=>state.pages.scroll=state.pages.scroll.saturating_sub(10),
                        KeyCode::BackTab | KeyCode::Tab if interaction.is_chat()
                            && (key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT)) => {
                            match interaction.submit("/thinking", &mut state) {
                                Ok(Some(action)) => {
                                    dispatch(action, &mut state, &mut interaction, connection).await?;
                                }
                                Ok(None) => {}
                                Err(error) => state.note(error),
                            }
                        }
                        KeyCode::Tab if interaction.is_chat()=>tab_complete_or_insert(&mut editor),
                        KeyCode::Char(c) if !control=>editor.insert(typed_char(key).unwrap_or(c)),
                        _=>{}
                    }
                    // Deleting an [Image N] marker detaches that image so the next
                    // prompt no longer carries it.
                    if interaction.is_chat()
                        && !interaction.masked()
                        && interaction.sync_attachments(&editor.text())
                    {
                        redraw.changed();
                    }
                } else if let InputEvent::Mouse(mouse) = event {
                    pointer = (mouse.column, mouse.row);
                    if let Some(scroll) = state.help_scroll.as_mut().filter(|_| state.approval.is_none() && state.question.is_none()) {
                        match mouse.kind {
                            MouseEventKind::ScrollUp => *scroll = scroll.saturating_sub(3),
                            MouseEventKind::ScrollDown => *scroll = scroll.saturating_add(3).min(state.help_max_scroll.get()),
                            _ => {}
                        }
                        redraw.changed();
                        continue;
                    }
                    if state.proxy_status.is_some() {
                        let size = terminal.size()?;
                        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
                            && spore_tui::proxy_panel::logs_hit(ratatui::layout::Rect::new(0, 0, size.width, size.height), mouse.column, mouse.row)
                        {
                            state.clear_selection();
                            match interaction.submit("/api-proxy log", &mut state) {
                                Ok(Some(action)) => dispatch(action, &mut state, &mut interaction, connection).await?,
                                Ok(None) => {},
                                Err(error) => state.note(error),
                            }
                            redraw.changed();
                            continue;
                        }
                        match mouse.kind {
                            MouseEventKind::Down(MouseButton::Left) => {
                                selection_start = Some((mouse.column, mouse.row));
                                selection_end = selection_start;
                                selection_buffer = None;
                                state.selection = selection_start.map(|point| (point, point));
                                redraw.changed();
                            }
                            MouseEventKind::Drag(MouseButton::Left) => {
                                if let Some(start) = selection_start {
                                    selection_end = Some((mouse.column, mouse.row));
                                    state.selection = Some((start, (mouse.column, mouse.row)));
                                    redraw.changed();
                                }
                            }
                            MouseEventKind::Up(MouseButton::Left) => {
                                if let (Some(start), Some(end)) =
                                    (selection_start.take(), selection_end.take())
                                {
                                    if start == end {
                                        state.selection = None;
                                    } else {
                                        state.selection = Some((start, end));
                                        copy_region(&mut state, selection_buffer.as_ref(), start, end);
                                    }
                                    redraw.changed();
                                }
                            }
                            MouseEventKind::ScrollUp => {
                                state.clear_selection();
                                state.proxy_scroll = state.proxy_scroll.saturating_sub(3);
                                redraw.changed();
                            }
                            MouseEventKind::ScrollDown => {
                                state.clear_selection();
                                state.proxy_scroll = state.proxy_scroll.saturating_add(3);
                                redraw.changed();
                            }
                            _ => {}
                        }
                        continue;
                    }
                    if state.question.is_some() {
                        if let Some(area) = state.question_area.get()
                            && mouse.kind == MouseEventKind::Down(MouseButton::Left)
                            && let Some(question) = &mut state.question
                            && question.click(mouse.column, mouse.row, area)
                        {
                            redraw.changed();
                        }
                        continue;
                    }
                    if let Some(approval) = state.approval.clone() {
                        // A click on a choice row answers the choice under the
                        // pointer, the same decision Enter would send.
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                            && let Some(area) = state.approval_area.get()
                            && let Some(index) = spore_tui::components::approval_choice_at(
                                area,
                                mouse.column,
                                mouse.row,
                            )
                        {
                            let (allow, remember) = spore_tui::approval_decision(index);
                            connection.send(Command::ApproveTool { session: approval.session.clone(), id: approval.id.clone(), digest: approval.digest.clone(), allow, remember }).await?;
                            state.approval = None;
                            redraw.changed();
                        }
                        continue;
                    }
                    if let Some(window) = &mut interaction.settings {
                        let mut repaint = false;
                        let effect = match mouse.kind {
                            MouseEventKind::Down(MouseButton::Left) => {
                                repaint = true;
                                window.click(mouse.column, mouse.row)
                            }
                            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                                repaint = window.mouse(mouse);
                                spore_tui::settings::Effect::None
                            }
                            // Motion never repaints: a redraw re-places the
                            // inline images and makes the logo flicker.
                            _ => spore_tui::settings::Effect::None,
                        };
                        repaint |= !matches!(effect, spore_tui::settings::Effect::None);
                        match effect {
                            spore_tui::settings::Effect::Close => { interaction.settings = None; }
                            spore_tui::settings::Effect::InstallExtension(name) => {
                                dispatch(Action { command: Command::InstallExtension { name }, pending: spore_tui::commands::Pending::Settings }, &mut state, &mut interaction, connection).await?;
                            }
                            spore_tui::settings::Effect::Apply(update) => {
                                dispatch(
                                    Action {
                                        command: Command::ApplySettings(update),
                                        pending: spore_tui::commands::Pending::Settings,
                                    },
                                    &mut state,
                                    &mut interaction,
                                    connection,
                                )
                                .await?;
                            }
                            effect @ (spore_tui::settings::Effect::Models | spore_tui::settings::Effect::Login | spore_tui::settings::Effect::Accounts(_)) => {
                                let command = match effect { spore_tui::settings::Effect::Models => "/model".to_owned(), spore_tui::settings::Effect::Accounts(provider) => format!("/accounts {provider}"), _ => "/login".to_owned() };
                                match interaction.submit(&command, &mut state) {
                                    Ok(Some(action)) => dispatch(action, &mut state, &mut interaction, connection).await?,
                                    Ok(None) => {}
                                    Err(error) => state.note(error),
                                }
                            }
                            spore_tui::settings::Effect::Usage => dispatch(Action { command: Command::Usage, pending: spore_tui::commands::Pending::AuthUsage }, &mut state, &mut interaction, connection).await?,
                            spore_tui::settings::Effect::Goals => dispatch(Action { command: Command::GoalList, pending: spore_tui::commands::Pending::GoalManage }, &mut state, &mut interaction, connection).await?,
                            spore_tui::settings::Effect::Yolo => {
                                interaction.confirmation = Some(spore_tui::commands::Confirmation {
                                    prompt: "Switch YOLO for this session? YOLO allows unrestricted file access, including credentials, secrets, and files outside the workspace.".into(),
                                    action: Action { command: Command::SetYolo { on: None }, pending: spore_tui::commands::Pending::State },
                                });
                            }
                            spore_tui::settings::Effect::Permissions(list) => {
                                interaction.permission_start = spore_tui::commands::permissions::List::ALL.iter().position(|entry| entry.name() == list);
                                dispatch(Action { command: Command::PermissionList, pending: spore_tui::commands::Pending::PermissionList }, &mut state, &mut interaction, connection).await?;
                            }
                            spore_tui::settings::Effect::None => {}
                        }
                        if repaint { redraw.changed(); }
                        continue;
                    }
                    if interaction.ops_panel.is_some() || interaction.agent_view.is_some() {
                        let repaint = match mouse.kind {
                            MouseEventKind::Down(MouseButton::Left) => {
                                if let Some(action) =
                                    interaction.ops_click(mouse.column, mouse.row)
                                {
                                    dispatch(action, &mut state, &mut interaction, connection)
                                        .await?;
                                }
                                true
                            }
                            MouseEventKind::ScrollDown => {
                                interaction.ops_scroll(3);
                                true
                            }
                            MouseEventKind::ScrollUp => {
                                interaction.ops_scroll(-3);
                                true
                            }
                            // Motion must not repaint, for the same reason.
                            _ => false,
                        };
                        if repaint { redraw.changed(); }
                    } else if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && let Some(index) =
                            interaction.permission_tab_at(mouse.column, mouse.row)
                    {
                        // A click on the fixed tab bar switches the list.
                        if let Some(menu) = &mut interaction.permissions {
                            menu.set_tab(
                                spore_tui::commands::permissions::List::ALL[index],
                            );
                            interaction.refresh_permission_picker();
                        }
                        redraw.changed();
                    } else if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && let Some(action) = interaction.login_action_at(mouse.column, mouse.row)
                    {
                        apply_login_action(action, &interaction, &mut state);
                        redraw.changed();
                    } else if let Mode::Picker(picker) = &mut interaction.mode
                        && let Ok((width, height)) = crossterm::terminal::size()
                    {
                        let area = Rect::new(0, 0, width, height);
                        match mouse.kind {
                            MouseEventKind::Down(MouseButton::Left) => {
                                if let Some(index) = picker_mouse_index(
                                    area,
                                    picker.selected,
                                    picker.visible().len(),
                                    mouse.row,
                                ) {
                                    if picker.kind == PickerKind::Permissions {
                                        // A row click updates the menu as well
                                        // as the cursor, so keys act on what
                                        // the click selected.
                                        if let Some(menu) = &mut interaction.permissions {
                                            menu.select_display_index(index);
                                        }
                                    }
                                    picker.selected = index;
                                    redraw.changed();
                                }
                            }
                            MouseEventKind::ScrollDown => {
                                picker.selected = picker
                                    .selected
                                    .saturating_add(3)
                                    .min(picker.visible().len().saturating_sub(1));
                                redraw.changed();
                            }
                            MouseEventKind::ScrollUp => {
                                picker.selected = picker.selected.saturating_sub(3);
                                redraw.changed();
                            }
                            _ => {}
                        }
                    } else if interaction.is_chat()
                        && state.question.is_none()
                        && state.approval.is_none()
                        && !state.show_tasks
                        && !state.show_agents
                    {
                        if let Some(area) = state.composer_area.get()
                            && mouse.column >= area.x.saturating_sub(state.composer_gutter.get()) && mouse.column <= area.right()
                            && mouse.row >= area.y && mouse.row < area.bottom()
                            && matches!(mouse.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown)
                        {
                            let current = state.composer_scroll.get();
                            let next = if mouse.kind == MouseEventKind::ScrollUp {
                                current.saturating_sub(3)
                            } else {
                                current.saturating_add(3).min(state.composer_max_scroll.get())
                            };
                            state.composer_manual_scroll.set(Some(next));
                            redraw.changed();
                            continue;
                        }
                        // The scroll hint is a button: a click on it is the same
                        // as Ctrl+End, and never starts a text selection.
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                            && state.scroll_hint_at(mouse.column, mouse.row)
                        {
                            state.scroll_page_bottom();
                            redraw.changed();
                            continue;
                        }
                        match mouse.kind {
                            MouseEventKind::Down(MouseButton::Left) => {
                                if let Some(area) = state.composer_area.get()
                                    && mouse.column >= area.x.saturating_sub(state.composer_gutter.get()) && mouse.column < area.right()
                                    && mouse.row >= area.y && mouse.row < area.bottom()
                                {
                                    editor.place_caret(
                                        state.composer_scroll.get() + usize::from(mouse.row - area.y),
                                        usize::from(mouse.column.saturating_sub(area.x)),
                                        usize::from(area.width),
                                    );
                                    state.transcript_focused = false;
                                    state.clear_selection();
                                    transcript_anchor = None;
                                    redraw.changed();
                                    continue;
                                }
                                let cell = state.focus_transcript_at(mouse.column, mouse.row);
                                transcript_anchor = cell;
                                state.transcript_selection = cell.map(|point| (point, point));
                                redraw.changed();
                            }
                            MouseEventKind::Drag(MouseButton::Left) => {
                                if let Some(start) = transcript_anchor
                                    && let Some(end) =
                                        state.transcript_cell_clamped(mouse.column, mouse.row)
                                {
                                    state.transcript_selection = Some((start, end));
                                    redraw.changed();
                                }
                            }
                            MouseEventKind::Up(MouseButton::Left) => {
                                let end = state
                                    .transcript_cell_clamped(mouse.column, mouse.row)
                                    .or(transcript_anchor);
                                if let (Some(start), Some(end)) = (transcript_anchor.take(), end) {
                                    if start == end {
                                        state.transcript_selection = None;
                                        if let Some(target) = state.link_target_at(mouse.column, mouse.row) {
                                            copy_transcript_text(&mut state, &target);
                                            redraw.changed();
                                        } else if state
                                            .toggle_block_at(mouse.column, mouse.row)
                                            .is_some()
                                        {
                                            redraw.changed();
                                        }
                                    } else {
                                        // Keep the post-release highlight and copy
                                        // the whole selected range. Scrolling may
                                        // have pushed part of it out of view, so
                                        // the rows come from the full transcript.
                                        state.transcript_selection = Some((start, end));
                                        copy_transcript_selection(&mut state);
                                        redraw.changed();
                                    }
                                }
                            }
                            MouseEventKind::ScrollUp => {
                                // The selection follows the content, so scrolling
                                // extends a held drag instead of dropping it.
                                state.wheel_up();
                                redraw.changed();
                            }
                            MouseEventKind::ScrollDown => {
                                state.wheel_down();
                                redraw.changed();
                            }
                            MouseEventKind::Moved => {
                                // Focus follows the header under the pointer and
                                // stays there when the pointer moves into the
                                // block body. Motion never schedules a repaint or
                                // flickers inline graphics.
                                state.focus_block_at(mouse.column, mouse.row);
                            }
                            _ => {}
                        }
                    }
                } else if let InputEvent::Paste(text) = event {
                    if let Some(question) = &mut state.question { question.paste(&text); continue; }
                    if state.show_tasks { continue; }
                    if interaction.ops_panel.is_some() || interaction.agent_view.is_some() { continue; }
                    // Menu inputs own the text first: pickers search, settings fill
                    // the active field or its search box.
                    if interaction.paste_into_menu(&text) { redraw.changed(); continue; }
                    if matches!(interaction.mode,Mode::Picker(_)|Mode::Waiting(_)){continue;}
                    if interaction.accepts_composer_paste() && paste_clipboard_text(&mut state, &mut interaction, &mut editor, &text) {
                        redraw.input_changed();
                    }
                }
            }
        }
    }
}

/// Ctrl+Y copies the composer selection to the system clipboard. With no
/// selection it keeps the readline role and yanks the kill buffer, so a text
/// removed by Ctrl+W, Ctrl+U, or Ctrl+K is never lost.
fn composer_copy_selection(editor: &Editor) -> Option<String> {
    editor.selected_text().filter(|text| !text.is_empty())
}

fn copy_shortcut(key: KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
        && ((key.modifiers.contains(KeyModifiers::SHIFT) && key.code == KeyCode::Char('c'))
            || key.code == KeyCode::Char('C'))
}

fn paste_shortcut(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('v' | 'V'))
        && (key.modifiers == KeyModifiers::CONTROL
            || key.modifiers == (KeyModifiers::CONTROL | KeyModifiers::SHIFT))
}

async fn handle_transcript_key(key: KeyEvent, state: &mut ClientState) -> bool {
    if key.modifiers == KeyModifiers::CONTROL | KeyModifiers::ALT {
        match key.code {
            KeyCode::Up => {
                state.transcript_focused = true;
                state.move_transcript_caret(0, 0);
                return true;
            }
            KeyCode::Down if state.transcript_focused => {
                state.transcript_focused = false;
                state.transcript_selection = None;
                return true;
            }
            _ => {}
        }
    }
    if !state.transcript_focused {
        return false;
    }
    if key.modifiers == KeyModifiers::SHIFT && matches!(key.code, KeyCode::Char(_)) {
        state.transcript_focused = false;
        state.transcript_selection = None;
        return false;
    }
    if !key.modifiers.is_empty() {
        return false;
    }
    match key.code {
        KeyCode::Left | KeyCode::Char('h') => state.move_transcript_caret(-1, 0),
        KeyCode::Right | KeyCode::Char('l') => state.move_transcript_caret(1, 0),
        KeyCode::Up | KeyCode::Char('k') => state.move_transcript_caret(0, -1),
        KeyCode::Down | KeyCode::Char('j') => state.move_transcript_caret(0, 1),
        KeyCode::Char('v') => {
            if state.transcript_selection.take().is_none() {
                state.transcript_selection = state.transcript_caret.map(|point| (point, point));
            }
        }
        KeyCode::Char('y') if state.transcript_selection.is_some() => {
            if copy_transcript_selection(state) {
                state.transcript_selection = None;
            }
        }
        KeyCode::Esc => {
            if state.transcript_selection.take().is_none() {
                state.transcript_focused = false;
            }
        }
        KeyCode::Char(_) => {
            state.transcript_focused = false;
            state.transcript_selection = None;
            return false;
        }
        _ => return false,
    }
    true
}

/// Copy the transcript selection. The buffer holds the selected content rows, so a
/// selection that was extended by scrolling keeps the rows above the viewport.
/// Returns whether there was text to copy.
fn copy_transcript_selection(state: &mut ClientState) -> bool {
    let Some(selection) = state.transcript_selection else {
        state.note("Nothing to copy.");
        return false;
    };
    let text = transcript_selection_text(state, selection);
    if text.is_empty() {
        state.note("Nothing to copy.");
        return false;
    }
    copy_transcript_text(state, &text);
    true
}

fn transcript_selection_text(
    state: &ClientState,
    (start, end): ((u16, usize), (u16, usize)),
) -> String {
    let (start, end) = if (start.1, start.0) <= (end.1, end.0) {
        (start, end)
    } else {
        (end, start)
    };
    let Some((buffer, wraps)) = spore_tui::transcript_content_buffer(state, start.1..=end.1) else {
        return String::new();
    };
    // The buffer starts at the first selected row.
    let last = (end.1 - start.1).min(u16::MAX as usize) as u16;
    selection_text(&buffer, (start.0, 0), (end.0, last), &wraps)
}

/// Copy a transcript region from a rendered buffer.
fn copy_region(
    state: &mut ClientState,
    buffer: Option<&ratatui::buffer::Buffer>,
    start: (u16, u16),
    end: (u16, u16),
) {
    let Some(buffer) = buffer else {
        state.note("Nothing to copy.");
        return;
    };
    let text = selection_text(buffer, start, end, &Default::default());
    if text.is_empty() {
        state.note("Nothing to copy.");
        return;
    }
    copy_transcript_text(state, &text);
}

fn copy_transcript_text(state: &mut ClientState, text: &str) {
    state
        .desktop_requests
        .push(DesktopRequest::CopySelection(text.to_owned()));
}

/// The answer of the desktop worker to one request.
enum DesktopReply {
    Copied {
        sequence: io::Result<Option<String>>,
        done: &'static str,
        sent: &'static str,
    },
    Opened(io::Result<()>),
    Pasted(String, io::Result<Option<String>>),
}

async fn run_desktop(request: DesktopRequest) -> DesktopReply {
    match request {
        DesktopRequest::CopySelection(text) => DesktopReply::Copied {
            sequence: spore_tui::clipboard::copy_selection(&text).await,
            done: "Copied to clipboard.",
            sent: "Clipboard request sent; the terminal must allow OSC 52 writes.",
        },
        DesktopRequest::CopyValue { text, done } => DesktopReply::Copied {
            sequence: spore_tui::clipboard::copy_text(&text).await,
            done,
            sent: "Clipboard request sent. Your terminal must allow OSC 52 clipboard writes.",
        },
        DesktopRequest::OpenUrl(url) => DesktopReply::Opened(open_browser(&url).await),
        DesktopRequest::PasteQuestion(id) => {
            DesktopReply::Pasted(id, spore_tui::clipboard::read_text().await)
        }
    }
}

/// Run requests one at a time, so that a later copy stays in the clipboard.
fn desktop_worker<F>(
    run: impl Fn(DesktopRequest) -> F + Send + 'static,
) -> (
    mpsc::UnboundedSender<DesktopRequest>,
    mpsc::UnboundedReceiver<DesktopReply>,
)
where
    F: std::future::Future<Output = DesktopReply> + Send,
{
    let (requests, mut queue) = mpsc::unbounded_channel();
    let (replies, results) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(request) = queue.recv().await {
            if replies.send(run(request).await).is_err() {
                break;
            }
        }
    });
    (requests, results)
}

/// Apply one reply. The escape sequence is written here, between two frames.
fn apply_desktop_reply(state: &mut ClientState, reply: DesktopReply) -> io::Result<()> {
    match reply {
        DesktopReply::Copied {
            sequence: Ok(sequence),
            done,
            sent,
        } => {
            if let Some(sequence) = &sequence {
                let mut output = std::io::stdout().lock();
                output.write_all(sequence.as_bytes())?;
                output.flush()?;
            }
            state.note(if sequence.is_some() { sent } else { done });
        }
        DesktopReply::Copied {
            sequence: Err(error),
            ..
        }
        | DesktopReply::Opened(Err(error)) => state.note(error.to_string()),
        DesktopReply::Pasted(id, Ok(Some(text))) => {
            // A late paste must not reach a later question.
            if let Some(question) = &mut state.question
                && question.question.id == id
                && question.is_editing()
            {
                question.paste(&text);
            }
        }
        DesktopReply::Opened(Ok(())) | DesktopReply::Pasted(..) => {}
    }
    Ok(())
}

fn selection_row_text(
    buffer: &ratatui::buffer::Buffer,
    y: u16,
    start: (u16, u16),
    end: (u16, u16),
    continued: bool,
    wraps_at: Option<u16>,
) -> String {
    let area = buffer.area;
    let first = if y == start.1 { start.0 } else { area.x };
    let mut last = if y == end.1 { end.0 } else { area.right() - 1 };
    // Cells after the text of a wrapped row are padding, not spaces.
    if let Some(columns) = wraps_at {
        last = last.min(columns.saturating_sub(1));
    }
    let mut line = String::new();
    for x in first.max(area.x)..=last.min(area.right() - 1) {
        let symbol = buffer[(x, y)].symbol();
        if !symbol.is_empty() {
            line.push_str(symbol);
        }
    }
    // A space at a wrap point belongs to the text.
    let trimmed = if wraps_at.is_some() {
        line.as_str()
    } else {
        line.trim_end()
    };
    // A blank block row is only the gutter glyph, because trim_end removed the
    // space after it. Drop it so a paragraph break pastes as an empty line.
    if matches!(trimmed, "▎" | "|" | "█") {
        return String::new();
    }
    // Remove the block rail, then keep the remaining cell offsets. Code blocks
    // are drawn with leading spaces, so trimming the start would break them.
    let mut content = ["▎ ", "| ", "█ "]
        .iter()
        .find_map(|rail| trimmed.strip_prefix(rail))
        .unwrap_or(trimmed);
    if !continued {
        content = content.trim_start_matches('│');
    }
    if wraps_at.is_none() {
        content = content.trim_end_matches('│');
    }
    content.to_owned()
}

/// One wrapped table row as a single line, with each cell joined again.
fn selection_table_text(
    buffer: &ratatui::buffer::Buffer,
    top: u16,
    start: (u16, u16),
    end: (u16, u16),
    rows: &[Vec<(u16, u16)>],
) -> String {
    let mut cells = vec![String::new(); rows[0].len()];
    for (y, row) in (top..).zip(rows) {
        let first = if y == start.1 { start.0 } else { 0 };
        let last = if y == end.1 { end.0 } else { u16::MAX };
        for (text, &(x, width)) in cells.iter_mut().zip(row) {
            for x in x..x.saturating_add(width).min(buffer.area.right()) {
                if x >= first && x <= last {
                    text.push_str(buffer[(x, y)].symbol());
                }
            }
        }
    }
    let cells = cells.iter().map(|text| text.trim());
    // The borders stand two columns outside the first and last cell.
    let left = rows[0].first().map_or(0, |cell| cell.0.saturating_sub(2));
    let whole = (top > start.1 || start.0 <= left)
        && (top + (rows.len() as u16) - 1 < end.1
            || rows[0].last().is_some_and(|cell| end.0 > cell.0));
    if whole {
        format!("| {} |", cells.collect::<Vec<_>>().join(" | "))
    } else {
        let cells: Vec<_> = cells.filter(|text| !text.is_empty()).collect();
        cells.join(" | ")
    }
}

/// Copy the selected cells. `wraps` names the rows that continue on the next
/// row, so only explicit line breaks stay.
fn selection_text(
    buffer: &ratatui::buffer::Buffer,
    start: (u16, u16),
    end: (u16, u16),
    wraps: &spore_tui::TranscriptWraps,
) -> String {
    let (start, end) = if (start.1, start.0) <= (end.1, end.0) {
        (start, end)
    } else {
        (end, start)
    };
    let area = buffer.area;
    if area.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let mut continued = false;
    let mut y = start.1.max(area.y);
    while y <= end.1.min(area.bottom() - 1) {
        let mut wraps_at = wraps.lines.get(&y).copied().filter(|_| y < end.1);
        // A wrapped table row, when the selection holds more than one of its rows.
        let table = wraps
            .tables
            .range(..=y)
            .next_back()
            .map(|(&top, cells)| &cells[usize::from(y - top).min(cells.len())..])
            .map(|cells| &cells[..cells.len().min(usize::from(end.1 - y) + 1)])
            .filter(|cells| cells.len() > 1);
        let line = if let Some(cells) = table {
            wraps_at = None;
            let line = selection_table_text(buffer, y, start, end, cells);
            y += cells.len() as u16 - 1;
            line
        } else {
            selection_row_text(buffer, y, start, end, continued, wraps_at)
        };
        y += 1;
        if line.is_empty() && out.is_empty() {
            continue;
        }
        if !out.is_empty() && !continued {
            out.push('\n');
        }
        continued = wraps_at.is_some();
        out.push_str(&line);
        if out.len() > 256 * 1024 {
            break;
        }
    }
    out.trim_end().to_owned()
}

/// The Models picker keeps every letter for search. The add flow uses `+`.
fn is_add_model_shortcut(code: KeyCode, modifiers: KeyModifiers, can_add: bool) -> bool {
    can_add && code == KeyCode::Char('+') && !modifiers.contains(KeyModifiers::CONTROL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_end_loads_the_current_pages_response_tail() {
        for session in [None, Some("side-session".to_owned())] {
            let mut state = ClientState::default();
            state.pages.load_from(
                &serde_json::json!({"index":2,"total":5,"text":"question", "offset":0,"next_offset":24000}),
                false,
                session.clone(),
            ).unwrap();
            state.scroll_page_top();
            let action = scroll_page_end(&mut state).expect("the answer is in a later chunk");
            assert_eq!(state.pages.scroll, 0);
            match action.command {
                Command::ReadInteraction {
                    index,
                    direction,
                    offset,
                    tail,
                    session: target,
                } => {
                    assert_eq!(index, Some(2), "stay on this page, not the latest page");
                    assert_eq!(direction, 0);
                    assert_eq!(offset, 0);
                    assert!(tail);
                    assert_eq!(target, session);
                }
                other => panic!("expected a tail read, got {other:?}"),
            }
            assert!(
                matches!(action.pending, spore_tui::commands::Pending::Page {
                latest: false, detached, ..
            } if detached == session.is_some())
            );
            state.pages.load_from(
                &serde_json::json!({"index":2,"total":5,"text":"response end", "offset":24000,"next_offset":null}),
                false,
                session,
            ).unwrap();
            assert_eq!(state.pages.text.as_deref(), Some("response end"));
            assert_eq!(state.pages.scroll, 0);
            assert!(
                scroll_page_end(&mut state).is_none(),
                "the tail needs no reload"
            );
        }
    }

    #[test]
    fn page_end_scrolls_local_content_without_a_page_read() {
        let mut state = ClientState::default();
        state.scroll_page_top();
        assert!(scroll_page_end(&mut state).is_none());
        assert_eq!(state.transcript_scroll, 0);
        state
            .pages
            .load(
                &serde_json::json!({"index":0,"text":"whole response","offset":0}),
                false,
            )
            .unwrap();
        state.scroll_page_top();
        assert!(scroll_page_end(&mut state).is_none());
        assert_eq!(state.pages.scroll, 0);
    }

    #[cfg(unix)]
    #[test]
    fn key_trace_skips_masked_keys_and_bounds_private_diagnostics() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("trace");
        for character in "synthetic-api-key-and-redirect-code".chars() {
            trace_key_to(
                &path,
                &KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
                true,
            )
            .unwrap();
        }
        assert!(!path.exists());
        let shortcut = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
        trace_key_to(&path, &shortcut, false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("CONTROL") && text.contains("Char('y')"));
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let previous = std::fs::read(&path).unwrap();
        trace_key_to(
            &path,
            &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
            true,
        )
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), previous);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(trace_key_to(&path, &shortcut, false).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), previous);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let alias = root.path().join("alias");
        symlink(&path, &alias).unwrap();
        assert!(trace_key_to(&alias, &shortcut, false).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), previous);
        let hard = root.path().join("hard");
        std::fs::hard_link(&path, &hard).unwrap();
        assert!(trace_key_to(&hard, &shortcut, false).is_err());
        std::fs::remove_file(hard).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(MAX_KEY_TRACE_BYTES)
            .unwrap();
        assert!(trace_key_to(&path, &shortcut, false).is_err());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), MAX_KEY_TRACE_BYTES);
        assert!(trace_key_to(root.path(), &shortcut, false).is_err());
        assert!(trace_key_to(&root.path().join("missing/trace"), &shortcut, false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn key_trace_uses_owner_only_mode_even_with_a_permissive_umask() {
        // Isolate umask in a subprocess instead of changing parallel tests.
        if let Ok(path) = std::env::var("SPORE_TEST_KEY_TRACE_PATH") {
            use std::os::unix::fs::MetadataExt;
            unsafe {
                libc::umask(0);
            }
            let path = std::path::Path::new(&path);
            trace_key_to(
                path,
                &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                false,
            )
            .unwrap();
            assert_eq!(std::fs::metadata(path).unwrap().mode() & 0o777, 0o600);
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::key_trace_uses_owner_only_mode_even_with_a_permissive_umask",
            ])
            .env("SPORE_TEST_KEY_TRACE_PATH", root.path().join("trace"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(root.path().join("trace").exists());
    }

    #[test]
    fn ctrl_y_copies_a_selection_and_yanks_without_one() {
        let mut editor = Editor::default();
        for character in "copy this text".chars() {
            editor.insert(character);
        }
        assert_eq!(
            composer_copy_selection(&editor),
            None,
            "no selection keeps the readline yank"
        );

        editor.select_all();
        assert_eq!(
            composer_copy_selection(&editor).as_deref(),
            Some("copy this text"),
            "a selection goes to the clipboard"
        );

        editor.left();
        assert_eq!(
            composer_copy_selection(&editor),
            None,
            "a collapsed selection copies nothing"
        );
    }

    #[test]
    fn an_empty_session_history_is_seeded_from_the_open_chat() {
        let user = |text: &str| Entry {
            role: "user".into(),
            text: text.into(),
            turn: None,
            tool_id: None,
            images: Vec::new(),
        };
        let mut answer = user("an answer is not a prompt");
        answer.role = "assistant".into();
        let entries = vec![user("first prompt"), answer, user("second prompt")];

        assert_eq!(
            seed_history_from_chat(Vec::new(), &entries),
            ["first prompt".to_owned(), "second prompt".to_owned()],
            "Up reaches the prompts of the open chat"
        );
        assert_eq!(
            seed_history_from_chat(vec!["stored prompt".into()], &entries),
            ["stored prompt".to_owned()],
            "a stored list is never rewritten from the transcript"
        );
        assert!(
            seed_history_from_chat(Vec::new(), &[]).is_empty(),
            "an empty chat seeds nothing"
        );
    }

    #[test]
    fn history_follows_the_open_session() {
        let root = tempfile::tempdir().unwrap();
        // Seed the file as an earlier run would have left it.
        let mut seed = spore_tui::persistence::Persistence::load_at(root.path());
        seed.set_session("SessionAAA");
        seed.remember("prompt from the first chat");
        seed.save_draft("").unwrap();
        // A new run starts with no session selected, like the real startup.
        let memory = spore_tui::persistence::Persistence::load_at(root.path());
        let mut persistence = DraftWriter::new(memory).unwrap();
        let mut editor = Editor::default();
        let mut state = ClientState::default();

        state.snapshot["session"] = serde_json::json!("SessionAAA");
        sync_history_session(&mut persistence, &mut editor, &state);
        editor.previous();
        assert_eq!(editor.text(), "prompt from the first chat");

        state.snapshot["session"] = serde_json::json!("SessionBBB");
        sync_history_session(&mut persistence, &mut editor, &state);
        editor.clear();
        editor.previous();
        assert_eq!(
            editor.text(),
            "",
            "Up in another session shows no earlier prompt"
        );
    }

    #[test]
    fn pasted_image_feedback_is_a_notice_not_command_output() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("pasted.png");
        image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 255]))
            .save(&path)
            .unwrap();
        let mut state = ClientState::default();
        state.snapshot["workspace"] = serde_json::json!(root.path());
        let mut interaction = Interaction::default();
        let mut editor = Editor::default();
        assert!(paste_clipboard_text(
            &mut state,
            &mut interaction,
            &mut editor,
            path.to_str().unwrap(),
        ));
        assert_eq!(interaction.pending_attachments().len(), 1);
        assert!(state.notes.back().unwrap().starts_with("Image attached:"));
        assert!(state.command_note.is_none());
        assert!(state.entries.is_empty());
        assert!(state.sections().is_empty());
    }

    #[test]
    fn clipboard_results_are_discarded_after_typing_or_a_session_switch() {
        let mut state = ClientState::default();
        state.snapshot = serde_json::json!({"session": "alpha"});
        let mut editor = Editor::default();
        let request = PendingPaste {
            revision: editor.revision(),
            session: "alpha".into(),
            menu: false,
        };
        assert!(paste_still_applies(&request, &editor, &state));
        editor.insert('x');
        assert!(
            !paste_still_applies(&request, &editor, &state),
            "typing wins"
        );
        let request = PendingPaste {
            revision: editor.revision(),
            session: "alpha".into(),
            menu: true,
        };
        assert!(paste_still_applies(&request, &editor, &state));
        state.snapshot = serde_json::json!({"session": "beta"});
        assert!(
            !paste_still_applies(&request, &editor, &state),
            "session change wins"
        );
        assert!(
            paste_still_applies(
                &PendingPaste {
                    revision: editor.revision(),
                    session: String::new(),
                    menu: false,
                },
                &editor,
                &ClientState::default()
            ),
            "a client without a session keeps an ordinary paste"
        );
    }

    #[test]
    fn tab_inserts_a_literal_tab_outside_command_completion() {
        let mut editor = Editor::default();
        tab_complete_or_insert(&mut editor);
        tab_complete_or_insert(&mut editor);
        for character in "code".chars() {
            editor.insert(character);
        }
        assert_eq!(editor.text(), "\t\tcode");
    }

    #[test]
    fn title_uses_only_the_last_folder_name() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("btide");
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(window_title(&dir), "spore \u{2014} btide");
        assert_eq!(window_title(std::path::Path::new("/")), "spore");
    }

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn version_flags_are_recognized() {
        assert!(version_requested(&args(&["--version"])));
        assert!(version_requested(&args(&["-V"])));
        assert!(!version_requested(&args(&["--help"])));
        assert!(!version_requested(&args(&[])));
    }

    #[test]
    fn interactive_launches_inject_auto_resume_once() {
        assert_eq!(
            apply_auto_resume(args(&["--act", "--workspace", "."]), false),
            args(&["--act", "--workspace", ".", "--auto-resume"])
        );
        assert_eq!(
            apply_auto_resume(args(&["--auto-resume"]), false),
            args(&["--auto-resume"]),
            "an explicit opt-in must not be duplicated"
        );
    }

    #[test]
    fn explicit_resume_and_opt_out_keep_the_callers_policy() {
        assert_eq!(
            apply_auto_resume(args(&["--resume", "saved-session"]), false),
            args(&["--resume", "saved-session"])
        );
        assert_eq!(
            apply_auto_resume(args(&["--no-auto-resume"]), false),
            args(&["--no-auto-resume"])
        );
        assert_eq!(
            apply_auto_resume(
                args(&["--workspace", ".", "--resume", "saved-session"]),
                false
            ),
            args(&["--workspace", ".", "--resume", "saved-session"])
        );
    }

    #[test]
    fn plain_and_auth_commands_do_not_auto_resume() {
        assert_eq!(
            apply_auto_resume(args(&["--plain", "--act"]), true),
            args(&["--plain", "--act"])
        );
        for command in ["login", "logout", "key"] {
            assert_eq!(
                apply_auto_resume(args(&[command, "codex"]), false),
                args(&[command, "codex"]),
                "{command} must keep running outside the conversation"
            );
        }
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use ratatui::{buffer::Buffer, layout::Rect, style::Style};

    #[test]
    fn the_add_model_shortcut_never_captures_a_letter() {
        let none = KeyModifiers::NONE;
        for letter in ['a', 'A', 'm'] {
            assert!(!is_add_model_shortcut(KeyCode::Char(letter), none, true));
        }
        assert!(is_add_model_shortcut(KeyCode::Char('+'), none, true));
        assert!(!is_add_model_shortcut(KeyCode::Char('+'), none, false));
        assert!(!is_add_model_shortcut(
            KeyCode::Char('+'),
            KeyModifiers::CONTROL,
            true
        ));
    }

    #[test]
    fn clipboard_shortcuts_never_confuse_copy_with_interrupt() {
        let control = KeyModifiers::CONTROL;
        let shifted = control | KeyModifiers::SHIFT;
        assert!(!copy_shortcut(KeyEvent::new(KeyCode::Char('c'), control)));
        assert!(copy_shortcut(KeyEvent::new(KeyCode::Char('C'), control)));
        for letter in ['c', 'C'] {
            assert!(copy_shortcut(KeyEvent::new(KeyCode::Char(letter), shifted)));
        }
        for modifiers in [control, shifted] {
            for letter in ['v', 'V'] {
                assert!(paste_shortcut(KeyEvent::new(
                    KeyCode::Char(letter),
                    modifiers
                )));
            }
        }
        assert!(!paste_shortcut(KeyEvent::new(
            KeyCode::Char('v'),
            KeyModifiers::ALT
        )));
    }

    #[test]
    fn a_partial_copy_matches_a_copy_from_the_whole_transcript() {
        let mut state = ClientState::default();
        state.pages.total = 2;
        state.entries.push(spore_tui::Entry {
            role: "assistant".into(),
            text: (0..80).map(|i| format!("Line {i:03}\n\n")).collect(),
            turn: None,
            tool_id: None,
            images: Vec::new(),
        });
        state.transcript_area.set(Some(Rect::new(0, 0, 50, 4)));
        // The view shows the end, so these selections start above it.
        state.transcript_scroll = 0;
        let (all, wraps) = spore_tui::transcript_content_buffer(&state, 0..=usize::MAX).unwrap();
        for (start, end) in [((3, 2), (6, 90)), ((6, 90), (3, 2)), ((0, 40), (49, 40))] {
            let text = transcript_selection_text(&state, (start, end));
            let cell = |(column, row): (u16, usize)| (column, row as u16);
            assert!(!text.is_empty());
            assert_eq!(text, selection_text(&all, cell(start), cell(end), &wraps));
        }
        assert!(transcript_selection_text(&state, ((0, 5000), (5, 6000))).is_empty());
    }

    #[test]
    fn a_wrapped_line_copies_as_one_line() {
        // At this width the lines wrap inside a word, after a space, and
        // before a space.
        let long = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";
        for role in ["assistant", "user"] {
            for width in 12..40 {
                let mut state = ClientState::default();
                state.entries.push(spore_tui::Entry {
                    role: role.into(),
                    text: format!("{long}\nsecond"),
                    turn: None,
                    tool_id: None,
                    images: Vec::new(),
                });
                state.transcript_area.set(Some(Rect::new(0, 0, width, 4)));
                let text = transcript_selection_text(&state, ((0, 0), (width - 1, 500)));
                assert!(
                    text.contains(&format!("{long}\nsecond")),
                    "{role} at {width}: {text:?}"
                );
            }
        }
    }

    #[test]
    fn a_wrapped_table_row_copies_as_one_line() {
        let long = "alpha beta gamma delta epsilon zeta eta theta";
        for width in 20..50 {
            let mut state = ClientState::default();
            state.entries.push(spore_tui::Entry {
                role: "assistant".into(),
                text: format!("| name | note |\n|---|---|\n| one | {long} |\n| two | {long} |"),
                turn: None,
                tool_id: None,
                images: Vec::new(),
            });
            state.transcript_area.set(Some(Rect::new(0, 0, width, 4)));
            let text = transcript_selection_text(&state, ((0, 0), (width - 1, 500)));
            assert!(
                text.contains(&format!("| one | {long} |\n| two | {long} |")),
                "at {width}: {text:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_hung_clipboard_program_does_not_block_and_order_is_kept() {
        let mut state = ClientState::default();
        // The copy only queues, so the event loop goes on.
        copy_transcript_text(&mut state, "first");
        copy_transcript_text(&mut state, "second");
        let (requests, mut replies) = desktop_worker(|request| async move {
            let DesktopRequest::CopySelection(text) = request else {
                unreachable!()
            };
            if text == "first" {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            DesktopReply::Pasted(String::new(), Ok(Some(text)))
        });
        for request in state.desktop_requests.drain(..) {
            requests.send(request).unwrap();
        }
        tokio::task::yield_now().await;
        assert!(replies.try_recv().is_err());
        for expected in ["first", "second"] {
            let Some(DesktopReply::Pasted(_, Ok(Some(text)))) = replies.recv().await else {
                panic!("a reply for {expected}");
            };
            assert_eq!(text, expected);
        }
    }

    #[test]
    fn desktop_replies_report_their_result() {
        let mut state = ClientState::default();
        apply_desktop_reply(
            &mut state,
            DesktopReply::Opened(Err(io::Error::other("no launcher"))),
        )
        .unwrap();
        apply_desktop_reply(
            &mut state,
            DesktopReply::Copied {
                sequence: Ok(None),
                done: "Device code copied.",
                sent: "sent",
            },
        )
        .unwrap();
        assert_eq!(state.notes, ["no launcher", "Device code copied."]);
    }

    #[tokio::test]
    async fn transcript_keys_extend_selection_and_return_typing_to_composer() {
        let mut state = ClientState::default();
        state.transcript_area.set(Some(Rect::new(0, 0, 20, 4)));
        let focus = KeyModifiers::CONTROL | KeyModifiers::ALT;
        assert!(handle_transcript_key(KeyEvent::new(KeyCode::Up, focus), &mut state).await);
        for key in [KeyCode::Char('v'), KeyCode::Right, KeyCode::Char('j')] {
            assert!(
                handle_transcript_key(KeyEvent::new(key, KeyModifiers::NONE), &mut state).await
            );
        }
        assert_eq!(state.transcript_selection, Some(((0, 0), (1, 1))));
        assert!(
            !handle_transcript_key(
                KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
                &mut state
            )
            .await
        );
        assert!(!state.transcript_focused);
        assert_eq!(state.transcript_caret, Some((1, 1)));
        assert_eq!(state.transcript_selection, None);
    }

    #[tokio::test]
    async fn alt_up_and_down_are_left_to_the_composer() {
        let mut state = ClientState::default();
        state.transcript_area.set(Some(Rect::new(0, 0, 20, 4)));
        for code in [KeyCode::Up, KeyCode::Down] {
            let key = KeyEvent::new(code, KeyModifiers::ALT);
            assert!(!handle_transcript_key(key, &mut state).await);
            assert!(!state.transcript_focused);
        }
        let focus = KeyModifiers::CONTROL | KeyModifiers::ALT;
        assert!(handle_transcript_key(KeyEvent::new(KeyCode::Up, focus), &mut state).await);
        assert!(state.transcript_focused);
        assert!(handle_transcript_key(KeyEvent::new(KeyCode::Down, focus), &mut state).await);
        assert!(!state.transcript_focused);
    }

    #[test]
    fn selection_clips_stale_endpoints_in_both_directions() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 12, 2));
        buffer.set_string(0, 0, "first line", Style::default());
        buffer.set_string(0, 1, "last line", Style::default());
        let start = (6, 0);
        let outside = (0, u16::MAX);
        assert_eq!(
            selection_text(&buffer, start, outside, &Default::default()),
            "line\nlast line"
        );
        assert_eq!(
            selection_text(&buffer, outside, start, &Default::default()),
            "line\nlast line"
        );
        assert!(selection_text(&buffer, (0, 2), outside, &Default::default()).is_empty());
    }

    #[test]
    fn selection_extracts_rows_and_strips_message_gutters() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 4));
        buffer.set_string(0, 0, "▎ hello world", Style::default());
        buffer.set_string(0, 1, "▎ second", Style::default());
        buffer.set_string(0, 2, "█ wrapped", Style::default());
        buffer.set_string(0, 3, "footer", Style::default());
        assert_eq!(
            selection_text(&buffer, (0, 0), (19, 0), &Default::default()),
            "hello world"
        );
        assert_eq!(
            selection_text(&buffer, (0, 1), (10, 1), &Default::default()),
            "second"
        );
        assert_eq!(
            selection_text(&buffer, (0, 2), (19, 2), &Default::default()),
            "wrapped"
        );
        assert_eq!(
            selection_text(&buffer, (0, 0), (19, 2), &Default::default()),
            "hello world\nsecond\nwrapped"
        );
    }

    #[test]
    fn copied_code_keeps_its_indentation() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 24, 4));
        buffer.set_string(0, 0, "def f():", Style::default());
        buffer.set_string(0, 1, "    return 1", Style::default());
        buffer.set_string(0, 2, "█     x = 2", Style::default());
        buffer.set_string(0, 3, "  ▎ nested", Style::default());
        assert_eq!(
            selection_text(&buffer, (0, 0), (23, 3), &Default::default()),
            "def f():\n    return 1\n    x = 2\n  ▎ nested"
        );
    }

    #[test]
    fn blank_gutter_rows_paste_as_empty_lines() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 3));
        buffer.set_string(0, 0, "█ first", Style::default());
        buffer.set_string(0, 1, "█ ", Style::default());
        buffer.set_string(0, 2, "█ third", Style::default());
        assert_eq!(
            selection_text(&buffer, (0, 0), (19, 2), &Default::default()),
            "first\n\nthird"
        );
    }
}
