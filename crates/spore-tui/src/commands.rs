//! Local command menus. No engine or credential-store dependency.
use crate::{
    ClientState, QueuedPrompt, sanitize,
    usage_panel::{UsagePanel, account_label},
};
use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::Rect;
use serde_json::Value;
use spore_protocol::{
    AccountSummary, AgentMessage, AgentSummary, Command, JobEntry, JobStatus, JobSummary,
    SensitiveInput, UsageAccount,
};
use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

mod attachments;
mod login;
pub mod permissions;
mod pickers;
mod session;

pub use attachments::MAX_ATTACHMENTS;
pub use login::LoginCategory;
use login::{
    accounts_picker, add_model_choices, custom_model_choice, login_category_choices,
    login_provider_choices, provider_choices,
};
use pickers::safe_text;
pub use pickers::{ModelMeta, PickerKind, ProviderRow, Rail, RailFocus};
pub use session::session_summary;
use session::{TreeRows, current_page, route_label, session_id, tree_picker, valid_branch_label};

/// Browser/clipboard actions available while a login URL is displayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginShortcut {
    Open,
    Copy,
}

/// Shared clickable login actions. `CopyCode` copies the device code when one
/// is shown and otherwise copies the authorization URL (for redirect logins).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginAction {
    Open,
    CopyCode,
}

/// A screen-space hit region registered while login UI is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoginHit {
    pub rect: Rect,
    pub action: LoginAction,
}

/// Where a slash command is offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandContext {
    /// The chat composer, where slash commands are submitted.
    Chat,
    /// Picker/filter input. Reserved for commands that operate open menus.
    Picker,
}

/// Commands that stay available while a turn is running.
/// Commands that read state or change only their own view. They run while a
/// turn owns the session.
const BUSY_COMMANDS: &[CommandKind] = &[
    CommandKind::Settings,
    CommandKind::Storage,
    CommandKind::Model,
    CommandKind::Usage,
    CommandKind::Accounts,
    CommandKind::Jobs,
    CommandKind::Services,
    CommandKind::Agents,
    CommandKind::Branch,
    CommandKind::Rewind,
    CommandKind::Tree,
    CommandKind::SendQueue,
    CommandKind::SendSteer,
    CommandKind::Profiling,
    CommandKind::Help,
    CommandKind::Hotkeys,
    CommandKind::Fs,
    CommandKind::Clear,
    CommandKind::Attach,
    CommandKind::Session,
    CommandKind::Goal,
    CommandKind::Login,
    CommandKind::ApiProxy,
    // The read half of `/sandbox` answers from the snapshot. Its write half is
    // refused in the command itself, because a rebuild cannot run mid-turn.
    CommandKind::Sandbox,
];

/// Settings the server saves now and applies when the current turn ends. The
/// running turn keeps the values it started with.
const DEFERRED_COMMANDS: &[CommandKind] = &[
    CommandKind::Mode,
    CommandKind::ApprovalPolicy,
    CommandKind::Adhd,
    CommandKind::Delegate,
];

fn command_allowed_while_busy(kind: CommandKind) -> bool {
    BUSY_COMMANDS.contains(&kind) || DEFERRED_COMMANDS.contains(&kind)
}

/// Dispatch identity for a slash command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandKind {
    New,
    Resume,
    Model,
    Thinking,
    Login,
    Settings,
    Storage,
    ApiProxy,
    Jobs,
    Services,
    Agents,
    Attach,
    Clear,
    Fs,
    Help,
    Profiling,
    Hotkeys,
    Mode,
    ApprovalPolicy,
    Sandbox,
    Session,
    Usage,
    Compact,
    Goal,
    Delegate,
    SendQueue,
    SendSteer,
    Adhd,
    Accounts,
    Branch,
    Rewind,
    Tree,
    Stats,
    Btw,
    Request,
    Exec,
}

impl CommandKind {
    /// Every dispatch path must have at most one advertised command.
    pub const ALL: [Self; 35] = [
        Self::New,
        Self::Resume,
        Self::Model,
        Self::Thinking,
        Self::Login,
        Self::Settings,
        Self::Storage,
        Self::ApiProxy,
        Self::Jobs,
        Self::Services,
        Self::Agents,
        Self::Attach,
        Self::Clear,
        Self::Fs,
        Self::Help,
        Self::Profiling,
        Self::Hotkeys,
        Self::Mode,
        Self::ApprovalPolicy,
        Self::Sandbox,
        Self::Session,
        Self::Usage,
        Self::Compact,
        Self::Delegate,
        Self::SendQueue,
        Self::SendSteer,
        Self::Adhd,
        Self::Accounts,
        Self::Branch,
        Self::Rewind,
        Self::Tree,
        Self::Btw,
        Self::Request,
        Self::Exec,
        Self::Goal,
    ];
}

/// One slash command. This table is the single source for discovery, help,
/// filter suggestions, and dispatch.
#[derive(Clone, Copy, Debug)]
pub struct CommandSpec {
    pub kind: CommandKind,
    pub name: &'static str,
    pub usage: &'static str,
    pub description: &'static str,
    pub context: CommandContext,
    pub aliases: &'static [&'static str],
}

pub const COMMAND_SPECS: [CommandSpec; 36] = [
    CommandSpec {
        kind: CommandKind::New,
        name: "/new",
        usage: "/new",
        description: "Start a new session",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Resume,
        name: "/resume",
        usage: "/resume [SESSION]",
        description: "Resume a saved session",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Model,
        name: "/model",
        usage: "/model [PROVIDER MODEL]",
        description: "Select or add a model",
        context: CommandContext::Chat,
        aliases: &["/models"],
    },
    CommandSpec {
        kind: CommandKind::Thinking,
        name: "/thinking",
        usage: "/thinking [level|default]",
        description: "Cycle or set the model thinking level",
        aliases: &[],
        context: CommandContext::Chat,
    },
    CommandSpec {
        kind: CommandKind::Login,
        name: "/login",
        usage: "/login [PROVIDER]",
        description: "Log in to a provider",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::ApiProxy,
        name: "/api-proxy",
        usage: "/api-proxy {configure,set name=value...,status,log,enable,disable}",
        description: "Configure or control the local API proxy",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Settings,
        name: "/settings",
        usage: "/settings",
        description: "Open settings",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Storage,
        name: "/storage",
        usage: "/storage [clean]",
        description: "Open storage settings or remove old state now",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Jobs,
        name: "/jobs",
        usage: "/jobs",
        description: "List background jobs across sessions",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Services,
        name: "/services",
        usage: "/services",
        description: "List long-running services across sessions",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Agents,
        name: "/agents",
        usage: "/agents",
        description: "Inspect delegated agents across sessions",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Attach,
        name: "/attach",
        usage: "/attach [PATH]",
        description: "Attach a path to the next prompt; no path clears pending attachments",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Clear,
        name: "/clear",
        usage: "/clear",
        description: "Clear the composer without sending a prompt",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Fs,
        name: "/fs",
        usage: "/fs [PATH]",
        description: "Insert a quoted path into the composer, or append it to a prompt",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Profiling,
        name: "/profiling",
        usage: "/profiling",
        description: "Show the last 20 startup attempts and their timings",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Help,
        name: "/help",
        usage: "/help",
        description: "Show this command table",
        context: CommandContext::Chat,
        aliases: &["/?"],
    },
    CommandSpec {
        kind: CommandKind::Hotkeys,
        name: "/hotkeys",
        usage: "/hotkeys",
        description: "Show the active keyboard shortcuts",
        context: CommandContext::Chat,
        aliases: &["/keys"],
    },
    CommandSpec {
        kind: CommandKind::Mode,
        name: "/mode",
        usage: "/mode [ask|act]",
        description: "Show or set ASK/ACT tool mode",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::ApprovalPolicy,
        name: "/approval-policy",
        usage: "/approval-policy [status|off|lax|strict|profile]",
        description: "Show or set the approval policy, or read the command profile",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Sandbox,
        name: "/sandbox",
        usage: "/sandbox [status|none|bubblewrap|docker|podman|default]",
        description: "Show or set the sandbox backend of this session",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Session,
        name: "/session",
        usage: "/session [delete|trash]",
        description: "Show session info, delete this session, or restore from project trash",
        context: CommandContext::Chat,
        aliases: &["/status"],
    },
    CommandSpec {
        kind: CommandKind::Usage,
        name: "/usage",
        usage: "/usage",
        description: "Show every signed-in account's quota, reset, and status",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Compact,
        name: "/compact",
        usage: "/compact",
        description: "Summarize older interactions now",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Goal,
        name: "/goal",
        usage: "/goal [set OBJECTIVE|select [NAME]|save NAME|update NAME OBJECTIVE|delete NAME|list|status|pause|resume|clear]",
        description: "Start, select, save, edit, list, pause, resume, or clear durable goals",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Delegate,
        name: "/delegate",
        usage: "/delegate [on|off|status]",
        description: "Toggle delegated sub-agents",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::SendQueue,
        name: "/send-queue",
        usage: "/send-queue [always]",
        description: "Queue this message, or make Enter queue with always",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::SendSteer,
        name: "/send-steer",
        usage: "/send-steer [always]",
        description: "Steer with this message, or make Enter steer with always",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Adhd,
        name: "/adhd",
        usage: "/adhd [on|off|status]",
        description: "Toggle ADHD-friendly output rules for subsequent turns",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Accounts,
        name: "/accounts",
        usage: "/accounts [provider]",
        description: "Manage provider accounts and active identity",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Branch,
        name: "/branch",
        usage: "/branch [NAME]",
        description: "Fork at the current page and switch to the new branch",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Rewind,
        name: "/rewind",
        usage: "/rewind [PAGE]",
        description: "Fork at an earlier page and switch to the new branch",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Tree,
        name: "/tree",
        usage: "/tree",
        description: "Browse session pages and branches",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Stats,
        name: "/stats",
        usage: "/stats",
        description: "Show process and journal memory for this instance",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Btw,
        name: "/btw",
        usage: "/btw QUESTION",
        description: "Ask a detached side question without entering context",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Exec,
        name: "/exec",
        usage: "/exec COMMAND (or !COMMAND)",
        description: "Run a shell command with the agent's environment and sandbox",
        context: CommandContext::Chat,
        aliases: &[],
    },
    CommandSpec {
        kind: CommandKind::Request,
        name: "/request",
        usage: "/request TEXT",
        description: "Save a detached FEAT/BUG request document",
        context: CommandContext::Chat,
        aliases: &[],
    },
];

/// Advertised command names, derived from [`COMMAND_SPECS`].
pub const COMMANDS: [&str; COMMAND_SPECS.len()] = {
    let mut names = [""; COMMAND_SPECS.len()];
    let mut index = 0;
    while index < COMMAND_SPECS.len() {
        names[index] = COMMAND_SPECS[index].name;
        index += 1;
    }
    names
};

pub fn command_spec(name: &str) -> Option<&'static CommandSpec> {
    COMMAND_SPECS
        .iter()
        .find(|spec| spec.name == name || spec.aliases.contains(&name))
}

/// Commands that always need the composer to themselves: they open a picker,
/// switch sessions, begin a login, or replace the conversation.
fn requires_solo_prompt(kind: CommandKind) -> bool {
    matches!(
        kind,
        CommandKind::New
            | CommandKind::Resume
            | CommandKind::Model
            | CommandKind::Thinking
            | CommandKind::Login
            | CommandKind::Settings
            | CommandKind::Usage
            | CommandKind::Compact
            | CommandKind::Goal
            | CommandKind::Delegate
            | CommandKind::Mode
            | CommandKind::ApprovalPolicy
            | CommandKind::Accounts
            | CommandKind::Jobs
            | CommandKind::Services
            | CommandKind::Agents
            | CommandKind::Branch
            | CommandKind::Rewind
            | CommandKind::Tree
            | CommandKind::Attach
            | CommandKind::Btw
            | CommandKind::Request
            | CommandKind::Exec
    )
}

/// Directives that can be extracted from the end of the last prompt line
/// without consuming an argument.
const NO_ARG_DIRECTIVES: [&str; 7] = [
    "/clear",
    "/help",
    "/hotkeys",
    "/session",
    "/adhd",
    "/send-queue",
    "/send-steer",
];

fn is_no_arg_directive(word: &str) -> bool {
    NO_ARG_DIRECTIVES.contains(&word)
}

/// Send-mode commands share their spelling with the trailing directive, so a
/// position rule decides which of the two paths reads them.
fn is_send_mode_command(name: &str) -> bool {
    matches!(name, "/send-queue" | "/send-steer")
}

/// `/skill:<name>` is prompt syntax, not a TUI command. The server expands the
/// token; the client must keep every occurrence intact.
fn has_skill_token(text: &str) -> bool {
    text.split_whitespace().any(|word| {
        word.strip_prefix("/skill:")
            .is_some_and(|name| !name.is_empty())
    })
}

fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn solo_skill_name(text: &str) -> Option<&str> {
    let mut words = text.split_whitespace();
    let token = words.next()?;
    if words.next().is_some() {
        return None;
    }
    token
        .strip_prefix("/skill:")
        .filter(|name| valid_skill_name(name))
}

/// Remove exactly one slash from a `//` escape, preserving surrounding text.
fn unescape_double_slash(text: &str) -> String {
    let Some(index) = text.find('/') else {
        return text.to_owned();
    };
    let mut literal = String::with_capacity(text.len().saturating_sub(1));
    literal.push_str(&text[..index]);
    literal.push_str(&text[index + 1..]);
    literal
}

/// Collapse extra leading slashes before a known command name. `/clear` and
/// `//clear` both mean the command; any other `//` stays a literal escape.
fn collapsed_command_token(word: &str) -> &str {
    match word.strip_prefix("//") {
        Some(_) if command_spec(&word[1..]).is_some() => &word[1..],
        _ => word,
    }
}

/// A known command written with an extra leading slash at the start of a
/// message is that command, not a literal prompt.
fn collapsed_leading_command(text: &str) -> Option<String> {
    let trimmed = text.trim_start();
    trimmed.strip_prefix("//")?;
    // `&trimmed[1..]` is the same text with one slash removed, so the first token
    // still reads as `/clear` for the command lookup.
    command_spec(trimmed[1..].split_whitespace().next()?)?;
    Some(unescape_double_slash(text))
}

/// A closing `/btw` turns the whole message into a detached side question, so
/// `what changed /btw` means the same as `/btw what changed`.
fn trailing_btw_question(text: &str) -> Option<String> {
    let trimmed = text.trim_end();
    let boundary = trimmed.rfind(char::is_whitespace)?;
    let (head, tail) = trimmed.split_at(boundary);
    if collapsed_command_token(tail.trim()) != "/btw" {
        return None;
    }
    let question = head.trim();
    (!question.is_empty()).then(|| format!("/btw {question}"))
}

/// Find an explicit inline command and remove it from the draft. Send-mode
/// commands are excluded: after prompt text they read as the trailing one-shot
/// directive rather than as a change to the default mode.
fn inline_command(text: &str) -> Option<(&str, String)> {
    let tokens = input_tokens(text);
    let first = tokens.first()?;
    if command_spec(first.word).is_some() {
        return None;
    }
    for token in tokens.iter().skip(1) {
        let Some(command) = token.word.strip_prefix('/').filter(|word| {
            word.starts_with('/') && command_spec(word).is_some() && !is_send_mode_command(word)
        }) else {
            continue;
        };
        let before = &text[..token.start];
        let after = text[token.end..].trim_start_matches([' ', '\t']);
        let draft = if after.is_empty() {
            before.trim_end_matches([' ', '\t']).to_owned()
        } else {
            format!("{before}{after}")
        };
        return Some((command, draft));
    }
    None
}

struct InputToken<'a> {
    start: usize,
    end: usize,
    word: &'a str,
}

fn input_tokens(line: &str) -> Vec<InputToken<'_>> {
    let mut tokens = Vec::new();
    let mut start = None;
    for (index, character) in line.char_indices() {
        if character.is_whitespace() {
            if let Some(token_start) = start.take() {
                tokens.push(InputToken {
                    start: token_start,
                    end: index,
                    word: &line[token_start..index],
                });
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(token_start) = start {
        tokens.push(InputToken {
            start: token_start,
            end: line.len(),
            word: &line[token_start..],
        });
    }
    tokens
}

/// True when `text` begins with an explicit detached command token. The rest
/// of the message is literal argument text, including slash tokens and newlines.
fn starts_with_detached_command(text: &str) -> bool {
    let trimmed = text.trim_start();
    ["/btw", "/request", "/exec"].into_iter().any(|name| {
        trimmed
            .strip_prefix(name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    })
}

/// Parse a trailing directive run from `tokens`. `/fs` consumes the path up to
/// the next no-argument directive so `Fix /fs /tmp/x /help` keeps both.
fn filesystem_directive(line: &str, tokens: &[InputToken<'_>], index: usize) -> (String, usize) {
    let mut path_end = tokens.len();
    for (offset, token) in tokens.iter().enumerate().skip(index + 1) {
        if is_no_arg_directive(token.word) {
            path_end = offset;
            break;
        }
    }
    let end = tokens
        .get(path_end)
        .map(|token| token.start)
        .unwrap_or(line.len());
    let path = line[tokens[index].end..end].trim();
    if path.is_empty() {
        return ("/fs".into(), path_end);
    }
    (format!("/fs {path}"), path_end)
}

fn directives_from_tokens(
    line: &str,
    tokens: &[InputToken<'_>],
    leading: bool,
) -> Option<Vec<String>> {
    let mut directives = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        // `//clear` is `/clear`: extra slashes never send a command as text.
        let raw = tokens[index].word;
        let word = collapsed_command_token(raw);
        // A send-mode command reads as one only where it opens the message.
        // Later in the text the double slash is what marks the command, so a
        // sentence that mentions `/send-queue` stays a sentence.
        let opens_message = leading && index == 0;
        if matches!(word, "/send-queue" | "/send-steer") {
            if !opens_message && !raw.starts_with("//") {
                return None;
            }
            if tokens
                .get(index + 1)
                .is_some_and(|token| token.word == "always")
            {
                directives.push(format!("{word} always"));
                index += 2;
                continue;
            }
            directives.push(word.to_owned());
            index += 1;
            continue;
        }
        if is_no_arg_directive(word) {
            directives.push(word.to_owned());
            index += 1;
            continue;
        }
        if word != "/fs" {
            return None;
        }
        let (directive, next) = filesystem_directive(line, tokens, index);
        directives.push(directive);
        index = next;
    }
    (!directives.is_empty()).then_some(directives)
}

/// Split the trailing directives from a line of prompt text. The first token
/// that starts a valid run is the boundary, so unknown slash tokens before it
/// stay literal. `leading` marks the line as the one that opens the input.
fn trailing_line_directives(line: &str, leading: bool) -> Option<(String, Vec<String>)> {
    let tokens = input_tokens(line);
    for start in 0..tokens.len() {
        if let Some(directives) =
            directives_from_tokens(line, &tokens[start..], leading && start == 0)
        {
            let prompt = line[..tokens[start].start].trim_end().to_owned();
            return Some((prompt, directives));
        }
    }
    None
}

struct ParsedInput {
    prompt: String,
    directives: Vec<String>,
}

/// Apply a `/fs` directive. A missing path shows the usage. A path replaces an
/// empty composer or joins the prompt on a new line.
fn fs_directive(
    path: &str,
    usage: &str,
    state: &mut ClientState,
    prompt: &mut String,
    replacement: &mut Option<String>,
) {
    if path.is_empty() {
        state.command_note(format!("Usage: {usage}"));
        *replacement = None;
        return;
    }
    let quoted = quote_path(path);
    if prompt.trim().is_empty() {
        *replacement = Some(quoted);
    } else {
        prompt.push('\n');
        prompt.push_str(&quoted);
    }
}

/// Commands may trail a prompt as whole lines or as the last tokens of its
/// final line. Directives are returned in textual order so they execute in the
/// order the user typed them.
fn parse_trailing_commands(text: &str) -> ParsedInput {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    let mut lower_directives = Vec::new();
    while let Some(last) = lines.last() {
        let trimmed = last.trim().to_owned();
        if trimmed.is_empty() {
            lines.pop();
            continue;
        }
        let first = trimmed.split_whitespace().next().unwrap_or_default();
        // On its own line a send-mode command still needs the double slash once
        // it follows prompt text: only the message opener may use one slash.
        let line_command =
            command_spec(first).is_some() && (lines.len() == 1 || !is_send_mode_command(first));
        if line_command {
            lower_directives.push(trimmed);
            lines.pop();
            continue;
        }
        break;
    }
    let mut prefix_directives = Vec::new();
    if let Some(last) = lines.last()
        && let Some((prompt, directives)) = trailing_line_directives(last, lines.len() == 1)
    {
        if prompt.trim().is_empty() {
            lines.pop();
        } else if let Some(last) = lines.last_mut() {
            *last = prompt;
        }
        prefix_directives = directives;
    }
    let mut directives = prefix_directives;
    directives.extend(lower_directives.into_iter().rev());
    // Preserve the prompt's internal indentation and blank lines; only the
    // directive boundary and outer whitespace are trimmed. Drop the leading
    // blank lines in one pass; removing the first element in a loop shifts the
    // whole vector for every line.
    let first = lines
        .iter()
        .position(|line| !line.trim().is_empty())
        .unwrap_or(lines.len());
    lines.drain(..first);
    let prompt = lines.join("\n").trim_end().to_owned();
    ParsedInput { prompt, directives }
}

/// Quote a path containing whitespace so it stays one composer token. Embedded
/// backslashes and quotes are escaped.
fn quote_path(path: &str) -> String {
    if !path.chars().any(char::is_whitespace) {
        return path.to_owned();
    }
    let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

pub fn commands_in(context: CommandContext) -> impl Iterator<Item = &'static CommandSpec> {
    COMMAND_SPECS
        .iter()
        .filter(move |spec| spec.context == context)
}

/// Help text for unknown commands and `/help`, derived from the same table as
/// discovery. Descriptions stay contiguous so the table remains readable in a
/// notice and in plain output.
pub fn help(context: CommandContext) -> String {
    let specs = commands_in(context).collect::<Vec<_>>();
    let width = specs.iter().map(|spec| spec.usage.len()).max().unwrap_or(0);
    let rows = specs
        .iter()
        .map(|spec| {
            let aliases = if spec.aliases.is_empty() {
                String::new()
            } else {
                format!(" · aliases: {}", spec.aliases.join(" "))
            };
            format!("  {:<width$}  {}{}", spec.usage, spec.description, aliases)
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("Commands:\n{rows}\n\nPrompt syntax: /skill:NAME applies a skill.")
}

fn command_like(token: &str) -> bool {
    token.strip_prefix('/').is_some_and(|name| {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    })
}

fn unknown_command_error(command: &str, state: &ClientState) -> String {
    let commands = filter_suggestions(command, CommandContext::Chat);
    let name = command.trim_start_matches('/');
    let skills = state
        .skills
        .iter()
        .filter(|skill| skill.name.starts_with(name))
        .take(2)
        .collect::<Vec<_>>();
    let hint = match commands.as_slice() {
        [command] => format!(" Did you mean {command}?"),
        [first, second, ..] => format!(" Did you mean {first} or {second}?"),
        [] => match skills.as_slice() {
            [skill] => format!(" Did you mean /skill:{}?", skill.name),
            [first, second] => format!(
                " Did you mean /skill:{} or /skill:{}?",
                first.name, second.name
            ),
            _ => String::new(),
        },
    };
    format!(
        "Unknown command {command}.{hint} Type /help to list commands. Use //{name} to send it as text."
    )
}

fn bare_slash_error() -> String {
    "A bare / names no command. Type /help to list commands.".into()
}

fn unknown_skill_error(name: &str, state: &ClientState) -> String {
    let suggestions = state
        .skills
        .iter()
        .map(|skill| skill.name.as_str())
        .filter(|skill| skill.starts_with(name))
        .take(2)
        .collect::<Vec<_>>();
    let hint = match suggestions.as_slice() {
        [one] => format!(" Did you mean /skill:{one}?"),
        [first, second] => format!(" Did you mean /skill:{first} or /skill:{second}?"),
        _ => String::new(),
    };
    format!(
        "Unknown skill /skill:{name}.{hint} Press Tab to accept a completion. Add text to send it as a prompt."
    )
}

/// Prefix suggestions for the composer, derived from the same table as help.
/// Aliases resolve to their advertised primary name.
pub fn filter_suggestions(input: &str, context: CommandContext) -> Vec<&'static str> {
    let prefix = input.trim();
    commands_in(context)
        .filter(|spec| {
            spec.name.starts_with(prefix)
                || spec.aliases.iter().any(|alias| alias.starts_with(prefix))
        })
        .map(|spec| spec.name)
        .collect()
}

/// Complete a unique command prefix and leave a space for subsequent input.
pub fn tab_completion(input: &str) -> Option<String> {
    let mut matches = COMMANDS.iter().filter(|name| name.starts_with(input));
    let command = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let mut completed = (*command).to_owned();
    completed.push(' ');
    Some(completed)
}

/// Keyboard shortcuts implemented by the current terminal client. This table
/// documents existing bindings only; it does not configure or add bindings.
#[derive(Clone, Copy, Debug)]
pub struct HotkeySpec {
    pub context: &'static str,
    pub keys: &'static str,
    pub action: &'static str,
}

pub const HOTKEYS: [HotkeySpec; 34] = [
    HotkeySpec {
        context: "Global",
        keys: "Ctrl+D",
        action: "exit with an empty composer; delete the character right when the composer has text",
    },
    HotkeySpec {
        context: "Global",
        keys: "Ctrl+C",
        action: "cancel the active turn or clear typed input; press three times within 1.5 s on an idle empty composer to quit",
    },
    HotkeySpec {
        context: "Global",
        keys: "Esc",
        action: "cancel or clear input; close a menu or panel",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Enter",
        action: "send the prompt",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Alt+Enter",
        action: "steer the active turn now; send normally when idle",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Shift+Enter / Ctrl+J",
        action: "insert a newline",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Up / Down",
        action: "browse input history; move by line when the composer is multiline",
    },
    HotkeySpec {
        context: "Chat",
        keys: "PageUp / PageDown",
        action: "scroll the transcript",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Tab",
        action: "complete a unique slash command",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Ctrl+O",
        action: "toggle the focused block's details",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Ctrl+T",
        action: "toggle the task board",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Ctrl+G",
        action: "open the session page/branch tree",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Ctrl+S",
        action: "toggle the current page favorite",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Alt+Left/Right, Alt+H/L",
        action: "previous or next page",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Ctrl+Alt+Left/Right, Ctrl+Alt+H/L",
        action: "previous or next favorite",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Alt+End",
        action: "return to the latest page",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Ctrl+N / Ctrl+P",
        action: "next or previous page chunk",
    },
    HotkeySpec {
        context: "Composer",
        keys: "Ctrl+A / Home, Ctrl+E / End",
        action: "move to the start or end of the current line",
    },
    HotkeySpec {
        context: "Composer",
        keys: "Ctrl+B / Left, Ctrl+F / Right",
        action: "move one character left or right",
    },
    HotkeySpec {
        context: "Composer",
        keys: "Alt+B / Ctrl+Left, Alt+F / Ctrl+Right",
        action: "move one word left or right (letters, digits, and _ are word characters)",
    },
    HotkeySpec {
        context: "Output",
        keys: "Ctrl+Home / Ctrl+End",
        action: "scroll the transcript to its first or latest line",
    },
    HotkeySpec {
        context: "Composer",
        keys: "Ctrl+Alt+Home / Ctrl+Alt+End",
        action: "move to the start or end of the whole composer",
    },
    HotkeySpec {
        context: "Composer",
        keys: "Backspace, Delete / Ctrl+D",
        action: "delete one character left or right",
    },
    HotkeySpec {
        context: "Composer",
        keys: "Ctrl+W / Ctrl+Backspace / Alt+Backspace",
        action: "delete the word left into the kill buffer",
    },
    HotkeySpec {
        context: "Composer",
        keys: "Alt+D / Ctrl+Delete",
        action: "delete the word right into the kill buffer",
    },
    HotkeySpec {
        context: "Composer",
        keys: "Ctrl+U, Ctrl+K",
        action: "delete from the cursor to the line start or end into the kill buffer",
    },
    HotkeySpec {
        context: "Composer",
        keys: "Ctrl+Y",
        action: "copy the selection to the clipboard, or yank the kill buffer when nothing is selected",
    },
    HotkeySpec {
        context: "Chat",
        keys: "Shift+Tab",
        action: "cycle the model's supported thinking levels",
    },
    HotkeySpec {
        context: "Composer",
        keys: "Ctrl+Z, Ctrl+Shift+Z",
        action: "undo or redo the last text change",
    },
    HotkeySpec {
        context: "Picker",
        keys: "Up/Down, PageUp/PageDown, Home/End",
        action: "move the selection",
    },
    HotkeySpec {
        context: "Picker",
        keys: "Enter, /, a, Backspace",
        action: "choose, search, add a model, or edit search",
    },
    HotkeySpec {
        context: "Login",
        keys: "Ctrl+O / Ctrl+X",
        action: "open or copy the authorization URL",
    },
    HotkeySpec {
        context: "Settings",
        keys: "Tab, Left/Right, Up/Down, /, Enter, m, l, Esc",
        action: "focus, switch tabs, select, search, edit, models, login, close",
    },
    HotkeySpec {
        context: "Approval / question",
        keys: "Ctrl+Y, Ctrl+A / Ctrl+Shift+Y, Ctrl+N, Ctrl+C, Esc, Tab",
        action: "allow once, allow always, deny, cancel, or edit a custom answer",
    },
];

/// Bounded `/hotkeys` text, derived from [`HOTKEYS`].
pub fn hotkeys() -> String {
    std::iter::once("Keys:".to_string())
        .chain(
            HOTKEYS
                .iter()
                .map(|spec| format!("  {} · {}: {}", spec.context, spec.keys, spec.action)),
        )
        .collect::<Vec<_>>()
        .join("\n")
}

/// Which list an operations panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpsKind {
    Jobs,
    Services,
    Agents,
}

impl OpsKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Jobs => "Jobs",
            Self::Services => "Services",
            Self::Agents => "Agents",
        }
    }
}

/// Session scope selected in an operations panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpsTab {
    #[default]
    Current,
    All,
}

/// One row in the jobs/agents panel. The stored order is newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpsRow {
    Job(JobEntry),
    Agent(AgentSummary),
}

impl OpsRow {
    pub fn session_id(&self) -> &str {
        match self {
            Self::Job(row) => &row.session_id,
            Self::Agent(row) => &row.session_id,
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Job(row) => &row.id,
            Self::Agent(row) => &row.id,
        }
    }

    pub fn started_at(&self) -> u64 {
        match self {
            Self::Job(row) => row.started_at,
            Self::Agent(row) => row.started_at,
        }
    }

    pub fn finished_at(&self) -> u64 {
        match self {
            Self::Job(row) => row.finished_at,
            Self::Agent(row) => row.finished_at,
        }
    }

    fn key(&self) -> String {
        format!("{}\u{1f}{}", self.session_id(), self.id())
    }
}

/// Screen-space row target registered while the operations panel is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpsHit {
    pub rect: Rect,
    pub index: usize,
}

/// Visible row window for a fixed 16-row overlay. The draw path recomputes the
/// exact window from the available height, while this constant keeps selection
/// scrolling conservative before the first frame.
pub const OPS_VISIBLE_ROWS: usize = 11;

/// One jobs/agents overlay. `rows` holds every session; `tab` filters them.
#[derive(Clone, Debug)]
pub struct OpsPanel {
    pub kind: OpsKind,
    pub tab: OpsTab,
    pub selected: usize,
    pub scroll: usize,
    pub rows: Vec<OpsRow>,
    /// Session used by the Current tab, captured when the panel was opened.
    pub session: Option<String>,
}

impl OpsPanel {
    pub fn new(kind: OpsKind, mut rows: Vec<OpsRow>, session: Option<String>) -> Self {
        sort_ops_rows(&mut rows);
        Self {
            kind,
            tab: OpsTab::Current,
            selected: 0,
            scroll: 0,
            rows,
            session,
        }
    }

    pub fn counts(&self) -> (usize, usize) {
        let current = self
            .session
            .as_deref()
            .map(|session| {
                self.rows
                    .iter()
                    .filter(|row| row.session_id() == session)
                    .count()
            })
            .unwrap_or(0);
        (current, self.rows.len())
    }

    pub fn visible(&self) -> Vec<&OpsRow> {
        match self.tab {
            OpsTab::All => self.rows.iter().collect(),
            OpsTab::Current => {
                let Some(session) = self.session.as_deref() else {
                    return Vec::new();
                };
                self.rows
                    .iter()
                    .filter(|row| row.session_id() == session)
                    .collect()
            }
        }
    }

    pub fn visible_len(&self) -> usize {
        self.visible().len()
    }

    pub fn selected_row(&self) -> Option<&OpsRow> {
        self.visible().into_iter().nth(self.selected)
    }

    fn sync_scroll(&mut self) {
        let len = self.visible_len();
        if len == 0 {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        self.selected = self.selected.min(len - 1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll.saturating_add(OPS_VISIBLE_ROWS) {
            self.scroll = self.selected + 1 - OPS_VISIBLE_ROWS;
        }
    }
}

fn sort_ops_rows(rows: &mut [OpsRow]) {
    // Services form their own group above jobs: a service outlives the turn and
    // must stay visible without scrolling past finished work.
    let rank = |row: &OpsRow| match row {
        OpsRow::Job(job) if job.kind == spore_protocol::JobKind::Service => 0,
        _ => 1,
    };
    rows.sort_by(|left, right| {
        rank(left).cmp(&rank(right)).then_with(|| {
            right
                .started_at()
                .cmp(&left.started_at())
                .then_with(|| left.id().cmp(right.id()))
        })
    });
}

/// Merge one delegation row into the agents panel, adding it when the row is new.
fn merge_agent_row(panel: &mut OpsPanel, session: &str, agent: &crate::AgentRow, now: u64) {
    let terminal = matches!(agent.status.as_str(), "completed" | "failed" | "cancelled");
    let position = panel.rows.iter().position(|row| {
        matches!(row, OpsRow::Agent(entry) if entry.session_id == session && entry.id == agent.id)
    });
    let Some(index) = position else {
        panel.rows.push(OpsRow::Agent(AgentSummary {
            session_id: session.to_owned(),
            id: agent.id.clone(),
            task: agent.task.clone(),
            status: agent.status.clone(),
            started_at: agent.started,
            finished_at: if terminal { now.max(agent.started) } else { 0 },
            output: agent.output.clone(),
            output_truncated: false,
            error: agent.error.clone(),
        }));
        return;
    };
    let OpsRow::Agent(entry) = &mut panel.rows[index] else {
        return;
    };
    entry.task.clone_from(&agent.task);
    entry.status.clone_from(&agent.status);
    entry.error.clone_from(&agent.error);
    if !agent.output.is_empty() {
        entry.output.clone_from(&agent.output);
    }
    if terminal && entry.finished_at == 0 {
        entry.finished_at = now.max(entry.started_at);
    }
}

/// Put the panel back on the row the reader had selected and keep it scrolled.
fn restore_selection(panel: &mut OpsPanel, selected_key: Option<String>) {
    if let Some(key) = selected_key
        && let Some(index) = panel.visible().iter().position(|row| row.key() == key)
    {
        panel.selected = index;
    }
    panel.sync_scroll();
}

fn parse_ops_rows(value: &Value, kind: OpsKind) -> Option<Vec<OpsRow>> {
    match kind {
        OpsKind::Jobs | OpsKind::Services => {
            let items = value["jobs"].as_array()?;
            let service = kind == OpsKind::Services;
            Some(
                items
                    .iter()
                    .filter_map(|item| serde_json::from_value::<JobEntry>(item.clone()).ok())
                    .filter(|entry| (entry.kind == spore_protocol::JobKind::Service) == service)
                    .take(1024)
                    .map(OpsRow::Job)
                    .collect(),
            )
        }
        OpsKind::Agents => {
            let items = value["agents"].as_array()?;
            Some(
                items
                    .iter()
                    .take(1024)
                    .filter_map(|item| {
                        serde_json::from_value::<AgentSummary>(item.clone())
                            .ok()
                            .map(OpsRow::Agent)
                    })
                    .collect(),
            )
        }
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Compact elapsed label: seconds below one minute, whole minutes below one
/// hour, then whole hours.
pub fn ops_elapsed(started_at: u64, finished_at: u64, now: u64) -> String {
    let end = if finished_at > started_at {
        finished_at
    } else {
        now
    };
    let seconds = end.saturating_sub(started_at);
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        format!("{}m", seconds / 60)
    } else {
        format!("{}h", seconds / 3_600)
    }
}

/// Full detail for one delegated agent, rendered instead of the conversation.
#[derive(Clone, Debug)]
pub struct AgentView {
    pub summary: AgentSummary,
    pub transcript: Vec<AgentMessage>,
    pub scroll: u16,
    /// Set for a job's output. The summary then holds the command in `task`,
    /// stdout in `output` and stderr in `error`.
    pub job: bool,
    /// Jobs panel to restore when this view closes.
    pub back: Option<OpsPanel>,
    /// A running job's view stays pinned to the newest output.
    pub follow: bool,
    /// Scroll offset of the last line, set by the renderer.
    pub bottom: std::cell::Cell<u16>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum SettingsRetry {
    #[default]
    None,
    /// Request a fresh settings snapshot.
    Reload,
    /// Save the kept drafts again with the fresh revision.
    Save,
}

#[derive(Default)]
pub struct Interaction {
    pub mode: Mode,
    pub latest_startup: Option<crate::profiling::Profile>,
    pub settings: Option<crate::settings::Window>,
    /// Jobs or agents list, drawn as a centered overlay.
    pub ops_panel: Option<OpsPanel>,
    /// Delegated agent detail replacing the conversation until Ctrl+B/Esc.
    pub agent_view: Option<AgentView>,
    /// Destructive branch/rewind action awaiting explicit confirmation.
    pub confirmation: Option<Confirmation>,
    /// Template name fetched by a goal edit request.
    goal_edit_name: Option<String>,
    /// Stable owner, target, and picker for one confirmed trash request.
    session_deletion: Option<(String, String, Picker)>,
    pending: Option<(String, Pending)>,
    submitted_command: Option<String>,
    pending_command: Option<(String, String)>,
    goal_completion_pending: Option<String>,
    goal_completion_requested: bool,
    pending_window_at: Option<Instant>,
    login_attempt: Option<String>,
    history_requested: bool,
    /// When the open output of a running job is next re-read.
    job_refresh_at: Option<Instant>,
    initial_settings_requested: bool,
    /// A login page the client opens in the browser once, without a key press.
    open_login_url: Option<String>,
    /// Session whose goal the client already read silently.
    goal_synced: Option<String>,
    favorite_session: Option<String>,
    ignored_login_reply: Option<String>,
    return_picker: Option<Picker>,
    /// Provider/account identity kept only for picker focus across refreshes.
    account_focus: Option<(String, String)>,
    account_provider: Option<String>,
    /// Auth section to select when the settings snapshot arrives.
    settings_section: Option<&'static str>,
    /// Named section to select after the settings snapshot loads.
    settings_section_name: Option<&'static str>,
    /// Top-level settings tab a command asked for, applied with the snapshot.
    settings_tab: Option<usize>,
    /// Next step of the stale-revision recovery, if one runs.
    settings_retry: SettingsRetry,
    /// The automatic retry ran, so a second rejection reports itself.
    settings_retried: bool,
    /// A `/btw` request is in flight: its reply registers the side page.
    btw_pending: bool,
    /// Session a session-qualified page read was issued against.
    pub page_session: Option<String>,
    /// Provider/model identity kept across model-list refreshes.
    model_focus: Option<(String, String)>,
    default_model_key: Option<String>,
    /// Workspace-relative or `spore-session://` image labels that the server
    /// validates for the next prompt.
    attachments: Vec<String>,
    /// Prompt whose turn request is awaiting a reply. A rejected request
    /// returns it to the composer instead of losing the draft.
    submitted_prompt: Option<(String, Vec<String>)>,
    /// What plain Enter does while a turn is active.
    send_mode: SendMode,
    /// Automatic queued main prompt: never routed to a detached page.
    queued_submission: bool,
    /// One-shot Alt+Enter queue override for the next submission. Never changes
    /// the persistent `send_mode`.
    queue_once: bool,
    /// One-shot steering override from a trailing `/send-steer` directive.
    steer_once: bool,
    /// Monotonic steering identity for this client session.
    steer_counter: u64,
    /// A local directive asked to clear the composer instead of sending.
    clear_composer: bool,
    /// A local `/fs` directive replaces the composer with this text.
    composer_replacement: Option<String>,
    /// One-shot text inserted into the composer after a successful local
    /// command, such as the marker for a newly attached image.
    composer_insert: Option<String>,
    /// Composer text filled after an asynchronous goal-template lookup.
    pending_composer: Option<String>,
    /// Prompt retained while a server-backed trailing directive runs.
    deferred_prompt: Option<String>,
    /// Provider whose account windows the status line last requested.
    quota_provider: Option<String>,
    /// Account selection reported by the host when that request went out.
    quota_account: Option<String>,
    /// Next one-minute status-line quota refresh.
    quota_refresh_at: Option<Instant>,
    /// Background quota request, independent of interactive command replies.
    quota_pending: Option<String>,
    /// The request id and command text of a manual compaction. It runs for as
    /// long as a model request, so it must not hold `pending` and block input.
    compact_pending: Option<(String, Option<String>)>,
    /// Click regions registered by the current draw. Interior mutability keeps
    /// rendering borrows shared while the event loop remains the sole router.
    login_hits: RefCell<Vec<LoginHit>>,
    /// Row targets for the jobs/agents overlay.
    ops_hits: RefCell<Vec<OpsHit>>,
    /// File Permissions menu state while it is open.
    pub permissions: Option<permissions::State>,
    /// Tab the settings row asked for, applied when the lists arrive.
    pub permission_start: Option<usize>,
    /// Click areas of the permission tab bar, registered by the current draw.
    pub permission_tab_hits: RefCell<Vec<(ratatui::layout::Rect, usize)>>,
}
#[derive(Default)]
pub enum Mode {
    #[default]
    Chat,
    Picker(Picker),
    Login {
        provider: String,
        url: Option<String>,
        automatic: bool,
        user_code: Option<String>,
        expires_in: Option<u64>,
    },
    ModelInput {
        provider: String,
    },
    Waiting(String),
}
#[derive(Clone)]
pub struct Picker {
    pub title: String,
    pub items: Vec<Choice>,
    pub selected: usize,
    pub kind: PickerKind,
    pub filter: String,
    pub searching: bool,
    pub rail: Rail,
    pub focus: RailFocus,
    /// All-account dashboard rows. Present only for `PickerKind::Usage`.
    pub usage: Option<UsagePanel>,
    /// Show the selected goal objective below the goals list.
    pub expanded: bool,
}
impl Picker {
    /// Provider rows are derived from the full model list, not the filtered
    /// result, so counts stay stable while a provider or search is active.
    pub fn rail_rows(&self) -> Vec<ProviderRow> {
        if self.kind != PickerKind::Models {
            return Vec::new();
        }
        let current_provider = self
            .items
            .iter()
            .find(|choice| choice.model.as_ref().is_some_and(|model| model.current))
            .and_then(|choice| choice.model.as_ref())
            .map(|model| model.provider.as_str());
        let mut providers: Vec<(String, usize, bool)> = Vec::new();
        for choice in &self.items {
            let Some(model) = &choice.model else {
                continue;
            };
            match providers
                .iter_mut()
                .find(|(provider, _, _)| provider == &model.provider)
            {
                Some((_, count, _)) => *count += 1,
                None => providers.push((model.provider.clone(), 1, model.configured)),
            }
        }
        let mut rows = vec![ProviderRow {
            provider: None,
            label: "All".into(),
            count: self.items.len(),
            current: false,
            section: None,
            active: false,
        }];
        // Subscription routes first, then API-billed routes. `opencode-go`
        // offers both and is listed under Subscription.
        let subscription = |provider: &str| {
            spore_protocol::providers::PROVIDERS
                .iter()
                .any(|entry| entry.name == provider && entry.login.is_subscription())
        };
        let (subscribed, api): (Vec<_>, Vec<_>) = providers
            .into_iter()
            .partition(|(provider, _, _)| subscription(provider));
        for (section, group) in [("Subscription", subscribed), ("API", api)] {
            rows.extend(
                group
                    .into_iter()
                    .map(|(provider, count, active)| ProviderRow {
                        current: current_provider == Some(provider.as_str()),
                        label: provider.clone(),
                        provider: Some(provider),
                        count,
                        section: Some(section),
                        active,
                    }),
            );
        }
        rows
    }

    /// True while a concrete provider row (not `All`) filters the list.
    pub fn rail_filtered(&self) -> bool {
        self.active_provider().is_some()
    }

    pub fn active_provider(&self) -> Option<String> {
        if self.kind != PickerKind::Models {
            return None;
        }
        self.rail_rows()
            .get(self.rail.selected)
            .and_then(|row| row.provider.clone())
    }

    /// Model search always spans every provider and bypasses the rail.
    pub fn is_searching_all(&self) -> bool {
        self.kind == PickerKind::Models && (self.searching || !self.filter.is_empty())
    }

    pub fn search_all(&mut self) {
        if self.kind == PickerKind::Models {
            let focus = self.selected_model();
            self.searching = true;
            self.filter.clear();
            self.selected = 0;
            self.restore_model_focus(focus);
        }
    }

    pub fn visible(&self) -> Vec<usize> {
        if self.kind == PickerKind::Usage {
            return (0..self.usage.as_ref().map_or(0, |panel| panel.rows.len())).collect();
        }
        if self.kind == PickerKind::Models {
            if self.is_searching_all() {
                let query = self.filter.to_lowercase();
                return self
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, choice)| match &choice.model {
                        Some(model) => {
                            model.provider.to_lowercase().contains(&query)
                                || model.model_id.to_lowercase().contains(&query)
                                || choice.label.to_lowercase().contains(&query)
                        }
                        None => choice.label.to_lowercase().contains(&query),
                    })
                    .map(|(index, _)| index)
                    .collect();
            }
            return self.visible_for_rail();
        }
        let filter = self.filter.to_lowercase();
        self.items
            .iter()
            .enumerate()
            .filter(|(_, choice)| choice.label.to_lowercase().contains(&filter))
            .map(|(index, _)| index)
            .collect()
    }

    /// Models allowed by the selected rail row. Search is intentionally ignored.
    pub fn visible_for_rail(&self) -> Vec<usize> {
        if self.kind != PickerKind::Models {
            return self.visible();
        }
        let provider = self.active_provider();
        self.items
            .iter()
            .enumerate()
            .filter(|(_, choice)| match (&provider, &choice.model) {
                (None, _) => true,
                (Some(provider), Some(model)) => &model.provider == provider,
                (Some(_), None) => false,
            })
            .map(|(index, _)| index)
            .collect()
    }

    pub fn focus_rail(&mut self) {
        if self.kind == PickerKind::Models && !self.is_searching_all() {
            self.focus = RailFocus::Providers;
        }
    }

    pub fn focus_models(&mut self) {
        if self.kind == PickerKind::Models {
            self.focus = RailFocus::Models;
        }
    }

    pub fn rail_focused(&self) -> bool {
        self.kind == PickerKind::Models
            && self.focus == RailFocus::Providers
            && !self.is_searching_all()
    }

    pub fn toggle_focus(&mut self) {
        if self.is_searching_all() {
            return;
        }
        match self.focus {
            RailFocus::Providers => self.focus_models(),
            RailFocus::Models => self.focus_rail(),
        }
    }

    pub fn rail_up(&mut self) {
        if !self.rail_focused() {
            return;
        }
        let len = self.rail_rows().len();
        if len > 0 {
            let focus = self.selected_model();
            self.rail.selected = if self.rail.selected == 0 {
                len - 1
            } else {
                self.rail.selected - 1
            };
            self.selected = 0;
            self.restore_model_focus(focus);
        }
    }

    pub fn rail_down(&mut self) {
        if !self.rail_focused() {
            return;
        }
        let len = self.rail_rows().len();
        if len > 0 {
            let focus = self.selected_model();
            self.rail.selected = (self.rail.selected + 1) % len;
            self.selected = 0;
            self.restore_model_focus(focus);
        }
    }

    pub fn model_up(&mut self) {
        let len = self.visible().len();
        if len == 0 {
            self.selected = 0;
        } else {
            self.selected = if self.selected == 0 {
                len - 1
            } else {
                self.selected - 1
            };
        }
    }

    pub fn model_down(&mut self) {
        let len = self.visible().len();
        if len == 0 {
            self.selected = 0;
        } else {
            self.selected = (self.selected + 1) % len;
        }
    }

    pub fn selected_model(&self) -> Option<(String, String)> {
        let index = *self.visible().get(self.selected)?;
        let model = self.items.get(index)?.model.as_ref()?;
        Some((model.provider.clone(), model.model_id.clone()))
    }

    pub fn restore_model_focus(&mut self, focus: Option<(String, String)>) {
        if let Some((provider, model_id)) = focus
            && let Some(position) = self.visible().iter().position(|index| {
                self.items[*index]
                    .model
                    .as_ref()
                    .is_some_and(|model| model.provider == provider && model.model_id == model_id)
            })
        {
            self.selected = position;
            return;
        }
        self.selected = self.selected.min(self.visible().len().saturating_sub(1));
    }
}
#[derive(Clone)]
pub struct Choice {
    pub label: String,
    pub model: Option<ModelMeta>,
    action: ChoiceAction,
}

impl Choice {
    pub fn startup_details(&self) -> Option<Vec<String>> {
        match &self.action {
            ChoiceAction::StartupProfile(profile) => Some(profile.details()),
            _ => None,
        }
    }
    /// Full objective text for one goal-template row.
    pub fn goal_objective(&self) -> Option<&str> {
        match &self.action {
            ChoiceAction::Goal { objective, .. } => Some(objective),
            _ => None,
        }
    }
}
#[derive(Clone)]
enum ChoiceAction {
    Send(Command, Pending),
    Provider(String),
    AddModelInput(String),
    LoginCategory(LoginCategory),
    DefaultModel(String, Value),
    StartupProfile(crate::profiling::Profile),
    Permission,
    Goal {
        name: String,
        builtin: bool,
        objective: String,
    },
    Close,
}
/// Format one goal reply for the command result area.
pub fn goal_result_note(message: &Value) -> Option<String> {
    if let Some(reason) = message["error"]["message"].as_str()
        && !reason.is_empty()
    {
        return Some(reason.into());
    }
    let value = if message.get("result").is_some() {
        &message["result"]
    } else {
        message
    };
    if value.is_null() {
        return Some("No goal is recorded.".into());
    }
    let status = value["status"].as_str()?;
    let objective = value["objective"].as_str().unwrap_or("");
    let turns = value["turns"].as_u64().unwrap_or(0);
    let tokens = value["tokens"].as_u64().unwrap_or(0);
    let max_tokens = value["budget"]["max_tokens"].as_u64().unwrap_or(0);
    let current =
        format!("Goal {status} · {turns} turns · {tokens}/{max_tokens} tokens · {objective}");
    if let Some(previous_status) = value["previous_goal"]["status"].as_str() {
        let previous_objective = value["previous_goal"]["objective"].as_str().unwrap_or("");
        Some(format!(
            "Previous goal ({previous_status}) · {previous_objective}\nNew goal:\n{current}"
        ))
    } else {
        Some(current)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendMode {
    /// Hold follow-ups until the current turn finishes, then send them as new prompts.
    Queue,
    /// Send the text as a steering input to the active turn.
    Steer,
}

impl Default for SendMode {
    /// Plain Enter steers the active turn. Queueing requires an explicit choice.
    fn default() -> Self {
        Self::Steer
    }
}

#[derive(Clone, Copy)]
pub enum Pending {
    State,
    /// A prompt, side question, or request that the server answers as a turn.
    Turn,
    Exec,
    Settings,
    /// A silent read of the session goal, so the client knows an active goal.
    GoalSync,
    /// A `/sandbox` read or write; the result carries the backend names.
    Sandbox,
    /// An explicit `/storage clean` pass; the result carries its report.
    Storage,
    ApiProxy,
    Favorite {
        prompt_id: u64,
        favorite: bool,
    },
    Page {
        latest: bool,
        submission: u64,
        /// True when the page belongs to the session a detached agent writes.
        detached: bool,
    },
    NewSession,
    Resume,
    DeleteSession,
    DeletePickedSession,
    RestoreSession,
    SessionTrash,
    Model,
    Thinking,
    Sessions,
    Models,
    Challenge,
    Login,
    Accounts,
    AccountSelect,
    AccountLogout,
    Usage,
    AuthUsage,
    /// Account usage fetched only to refresh the status-line quota windows.
    QuotaRefresh,
    Compact,
    Goal {
        set: bool,
        resume: bool,
    },
    GoalList,
    GoalCompletions,
    GoalManage,
    GoalEdit,
    GoalSave,
    GoalUpdate,
    GoalDelete,
    /// A path permission list read in flight.
    PermissionList,
    /// A path permission list save in flight.
    Permissions,
    Delegate,
    Steer,
    Mode,
    ApprovalPolicy,
    Branch,
    Rewind,
    Tree,
    Stats,
    RewindPicker,
    Jobs,
    Services,
    Agents,
    AgentDetail,
    JobOutput,
    JobCancel,
}
pub struct Action {
    pub command: Command,
    pub pending: Pending,
}
pub struct Confirmation {
    pub prompt: String,
    pub action: Action,
}
impl Interaction {
    /// The permission tab under a screen position, when the last draw placed one
    /// there.
    pub fn permission_tab_at(&self, column: u16, row: u16) -> Option<usize> {
        self.permission_tab_hits
            .borrow()
            .iter()
            .find_map(|(rect, index)| {
                (column >= rect.x && column < rect.x.saturating_add(rect.width) && row == rect.y)
                    .then_some(*index)
            })
    }

    /// One key inside the permissions menu. Returns a command to send when the
    /// key saves a change.
    pub fn permission_key(&mut self, key: crossterm::event::KeyEvent) -> Option<Action> {
        use crossterm::event::KeyCode;
        let Some(menu) = &mut self.permissions else {
            self.mode = Mode::Chat;
            return None;
        };
        let prompt_open = !matches!(menu.prompt, permissions::Prompt::None);
        match key.code {
            KeyCode::Esc => {
                if prompt_open {
                    menu.cancel_prompt();
                    self.refresh_permission_picker();
                } else {
                    self.permissions = None;
                    self.mode = Mode::Chat;
                    return None;
                }
                None
            }
            KeyCode::Enter => {
                if let permissions::Prompt::Input(_) = menu.prompt {
                    menu.submit_input().map(|command| Action {
                        command,
                        pending: Pending::Permissions,
                    })
                } else if let permissions::Prompt::ConfirmWiden { .. } = menu.prompt {
                    menu.confirm_widen().map(|command| Action {
                        command,
                        pending: Pending::Permissions,
                    })
                } else if let permissions::Prompt::ConfirmDelete { .. } = menu.prompt {
                    menu.confirm_delete().map(|command| Action {
                        command,
                        pending: Pending::Permissions,
                    })
                } else {
                    None
                }
            }
            KeyCode::Char('a') if !prompt_open => {
                menu.begin_add();
                self.refresh_permission_picker();
                None
            }
            KeyCode::Char('e') if !prompt_open => {
                menu.begin_edit();
                self.refresh_permission_picker();
                None
            }
            KeyCode::Char('d') if !prompt_open => {
                menu.begin_delete();
                self.refresh_permission_picker();
                None
            }
            KeyCode::Char('r') if !prompt_open => {
                let command = menu.reset();
                Some(Action {
                    command,
                    pending: Pending::Permissions,
                })
            }
            KeyCode::Tab if prompt_open => {
                if let permissions::Prompt::Input(_) = menu.prompt {
                    menu.complete_path();
                    self.refresh_permission_picker();
                }
                None
            }
            KeyCode::Tab if !prompt_open => {
                menu.next_section();
                self.refresh_permission_picker();
                None
            }
            KeyCode::BackTab if !prompt_open => {
                menu.previous_section();
                self.refresh_permission_picker();
                None
            }
            KeyCode::Up if !prompt_open => {
                menu.up();
                self.refresh_permission_picker();
                None
            }
            KeyCode::Down if !prompt_open => {
                menu.down();
                self.refresh_permission_picker();
                None
            }
            KeyCode::Backspace if prompt_open => {
                menu.backspace();
                self.refresh_permission_picker();
                None
            }
            KeyCode::Char(c) if prompt_open && !key.modifiers.contains(KeyModifiers::CONTROL) => {
                menu.type_char(c);
                self.refresh_permission_picker();
                None
            }
            _ => None,
        }
    }

    /// Rebuild the picker from the menu state after a local key.
    pub fn refresh_permission_picker(&mut self) {
        let (rows, selected) = match &self.permissions {
            Some(menu) => (menu.display_rows(), menu.selected_display_index()),
            None => return,
        };
        let Mode::Picker(picker) = &mut self.mode else {
            return;
        };
        picker.items = rows
            .iter()
            .map(|(label, _row)| Choice {
                label: label.clone(),
                model: None,
                action: ChoiceAction::Permission,
            })
            .collect();
        picker.selected = selected.min(picker.items.len().saturating_sub(1));
        picker.title = match self.permissions.as_ref().map(|menu| &menu.prompt) {
            Some(permissions::Prompt::Input(input)) => match input.index {
                Some(_) => format!("Edit {}: {}_", input.list.name(), sanitize(&input.text)),
                None => format!("Add to {}: {}_", input.list.name(), sanitize(&input.text)),
            },
            Some(permissions::Prompt::ConfirmDelete { row, .. }) => {
                format!("Delete {row}? Enter confirms, Esc keeps it")
            }
            Some(permissions::Prompt::ConfirmWiden { value, .. }) => {
                format!("{value} widens access. Enter confirms, Esc keeps it")
            }
            _ => "File Permissions".into(),
        };
    }

    /// Show the permission lists in the picker, keeping the menu state.
    fn open_permissions(&mut self, state: &mut ClientState) {
        let rows = match &self.permissions {
            Some(menu) => menu.display_rows(),
            None => return,
        };
        let selected = self
            .permissions
            .as_ref()
            .map(|menu| menu.selected_display_index())
            .unwrap_or(0);
        let mut picker = Picker {
            title: "File Permissions".into(),
            items: rows
                .iter()
                .map(|(label, _row)| Choice {
                    label: label.clone(),
                    model: None,
                    action: ChoiceAction::Permission,
                })
                .collect(),
            selected,
            kind: PickerKind::Permissions,
            filter: String::new(),
            searching: false,
            rail: Rail::default(),
            focus: RailFocus::default(),
            usage: None,
            expanded: false,
        };
        picker.selected = picker.selected.min(picker.items.len().saturating_sub(1));
        if let Some(menu) = &self.permissions
            && let Some(text) = &menu.message
        {
            state.command_note(text.clone());
        }
        self.mode = Mode::Picker(picker);
    }

    /// Feedback for one permission save.
    fn receive_permissions(&mut self, value: &Value, state: &mut ClientState) {
        let Some(menu) = &mut self.permissions else {
            return;
        };
        let payload = &value["permissions"];
        if payload.is_object() {
            menu.apply_result(payload);
        }
        menu.message = Some(
            if payload["restart_pending"].as_bool().unwrap_or(false) {
                "saved; Spore will restart automatically when the interaction and jobs finish"
            } else {
                "saved; no restart is pending"
            }
            .into(),
        );
        self.open_permissions(state);
    }

    /// Current behavior for Enter while a turn is active.
    pub fn send_mode(&self) -> SendMode {
        self.send_mode
    }
    /// Pending images for the next prompt, for the composer preview.
    pub fn pending_attachments(&self) -> &[String] {
        &self.attachments
    }
    /// Remember the prompt sent with a turn request until the server accepts
    /// or rejects it.
    pub fn prompt_submitted(&mut self, text: String, attachments: Vec<String>) {
        self.submitted_prompt = Some((text, attachments));
    }
    /// Consume a local `/clear` request. The caller clears the editor.
    pub fn take_clear_composer(&mut self) -> bool {
        std::mem::take(&mut self.clear_composer)
    }
    /// Consume a local `/fs` replacement for the composer.
    pub fn take_composer_replacement(&mut self) -> Option<String> {
        self.composer_replacement.take()
    }
    /// Consume one-shot text for the composer, such as an `/attach` marker.
    pub fn take_composer_insert(&mut self) -> Option<String> {
        self.composer_insert.take()
    }
    /// Consume composer text produced by an asynchronous response.
    pub fn take_pending_composer(&mut self) -> Option<String> {
        self.pending_composer.take()
    }
    /// Consume a prompt that waited for a server-backed trailing directive.
    pub fn take_deferred_prompt(&mut self) -> Option<String> {
        self.deferred_prompt.take()
    }
    pub fn can_send_queued(&self) -> bool {
        matches!(self.mode, Mode::Chat) && self.pending.is_none() && self.confirmation.is_none()
    }
    pub fn is_chat(&self) -> bool {
        matches!(self.mode, Mode::Chat)
            && self.pending.is_none()
            && self.settings.is_none()
            && self.confirmation.is_none()
            && self.ops_panel.is_none()
            && self.agent_view.is_none()
    }
    /// True when an open menu owns pasted text: a picker search, a settings
    /// field, or a settings search. Ctrl+V must then fill the menu, not the
    /// composer that the overlay covers.
    pub fn menu_accepts_paste(&self) -> bool {
        if matches!(&self.mode, Mode::Picker(p) if p.kind != PickerKind::Usage) {
            return true;
        }
        matches!(self.mode, Mode::Chat) && self.settings.is_some()
    }
    pub fn masked(&self) -> bool {
        matches!(self.mode, Mode::Login { .. })
    }
    /// True when pasted text belongs in the editor: plain chat, the hidden input
    /// of a pending sign-in, or a manual model entry. Those modes have no menu
    /// field, so the editor is their only text sink.
    pub fn accepts_composer_paste(&self) -> bool {
        self.is_chat() || matches!(self.mode, Mode::Login { .. } | Mode::ModelInput { .. })
    }
    pub fn login_url(&self) -> Option<&str> {
        match &self.mode {
            Mode::Login { url, .. } => url.as_deref(),
            _ => None,
        }
    }
    /// The value the clickable copy action should place on the clipboard.
    /// Device codes take precedence; redirect logins copy their URL.
    pub fn login_copy_text(&self) -> Option<&str> {
        match &self.mode {
            Mode::Login {
                user_code: Some(code),
                ..
            } => Some(code),
            Mode::Login { url: Some(url), .. } => Some(url),
            _ => None,
        }
    }
    /// Resolve one click action to the exact text it operates on.
    pub fn login_action_value(&self, action: LoginAction) -> Option<&str> {
        match action {
            LoginAction::Open => self.login_url(),
            LoginAction::CopyCode => self.login_copy_text(),
        }
    }
    /// Mouse capture is required by every modal pointer target. Motion events
    /// are ignored, so this does not enable continuous redraw.
    pub fn captures_mouse(&self) -> bool {
        self.settings.is_some()
            || self.ops_panel.is_some()
            || self.agent_view.is_some()
            || matches!(self.mode, Mode::Picker(_) | Mode::Login { .. })
    }
    pub fn clear_login_hits(&self) {
        self.login_hits.borrow_mut().clear();
    }
    pub fn add_login_hits(&self, hits: impl IntoIterator<Item = LoginHit>) {
        self.login_hits.borrow_mut().extend(hits);
    }
    pub fn login_hits(&self) -> Vec<LoginHit> {
        self.login_hits.borrow().clone()
    }
    /// Map a terminal cell to a registered login action. Rectangles are
    /// half-open, matching ratatui's `Rect` contract.
    pub fn login_action_at(&self, column: u16, row: u16) -> Option<LoginAction> {
        self.login_hits.borrow().iter().rev().find_map(|hit| {
            (column >= hit.rect.x
                && column < hit.rect.right()
                && row >= hit.rect.y
                && row < hit.rect.bottom())
            .then_some(hit.action)
        })
    }
    pub fn clear_ops_hits(&self) {
        self.ops_hits.borrow_mut().clear();
    }
    pub fn add_ops_hits(&self, hits: impl IntoIterator<Item = OpsHit>) {
        self.ops_hits.borrow_mut().extend(hits);
    }
    pub fn ops_hits(&self) -> Vec<OpsHit> {
        self.ops_hits.borrow().clone()
    }
    pub fn ops_row_at(&self, column: u16, row: u16) -> Option<usize> {
        self.ops_hits.borrow().iter().rev().find_map(|hit| {
            (column >= hit.rect.x
                && column < hit.rect.right()
                && row >= hit.rect.y
                && row < hit.rect.bottom())
            .then_some(hit.index)
        })
    }
    /// Clicking a job selects its row. Clicking an agent selects the row and
    /// returns the detail request.
    pub fn ops_click(&mut self, column: u16, row: u16) -> Option<Action> {
        let index = self.ops_row_at(column, row)?;
        {
            let panel = self.ops_panel.as_mut()?;
            if index >= panel.visible_len() {
                return None;
            }
            panel.selected = index;
            panel.sync_scroll();
        }
        self.open_selected_agent()
    }
    pub fn ops_scroll(&mut self, delta: isize) {
        if let Some(panel) = &mut self.ops_panel {
            panel.selected = panel
                .selected
                .saturating_add_signed(delta)
                .min(panel.visible_len().saturating_sub(1));
            panel.sync_scroll();
        } else if let Some(view) = &mut self.agent_view {
            let base = if view.follow {
                view.bottom.get()
            } else {
                view.scroll
            };
            let scroll = i32::from(base).saturating_add(delta as i32);
            view.scroll = scroll.clamp(0, i32::from(u16::MAX)) as u16;
            if view.job {
                // Scrolling away from the end stops following; reaching it
                // again resumes while the job still runs.
                view.follow = view.summary.status == "running" && view.scroll >= view.bottom.get();
            }
        }
    }
    pub fn close_ops(&mut self) {
        self.ops_panel = None;
        self.ops_hits.borrow_mut().clear();
    }
    pub fn close_agent_view(&mut self) {
        let view = self.agent_view.take();
        // A job's output returns to the jobs list.
        if let Some(panel) = view.and_then(|view| view.back) {
            self.ops_panel = Some(panel);
        }
    }
    pub fn ops_switch_tab(&mut self, forward: bool) {
        if let Some(panel) = &mut self.ops_panel {
            panel.tab = match (panel.tab, forward) {
                (OpsTab::Current, true) | (OpsTab::All, false) => OpsTab::All,
                _ => OpsTab::Current,
            };
            panel.selected = 0;
            panel.scroll = 0;
        }
    }
    pub fn ops_move(&mut self, delta: isize) {
        let Some(panel) = &mut self.ops_panel else {
            return;
        };
        let len = panel.visible_len();
        if len == 0 {
            panel.selected = 0;
            panel.scroll = 0;
            return;
        }
        panel.selected = if delta == 1 {
            (panel.selected + 1).min(len - 1)
        } else if delta == -1 {
            panel.selected.saturating_sub(1)
        } else {
            panel.selected.saturating_add_signed(delta).min(len - 1)
        };
        panel.sync_scroll();
    }
    pub fn ops_home(&mut self) {
        if let Some(panel) = &mut self.ops_panel {
            panel.selected = 0;
            panel.scroll = 0;
        }
    }
    pub fn ops_end(&mut self) {
        if let Some(panel) = &mut self.ops_panel {
            panel.selected = panel.visible_len().saturating_sub(1);
            panel.sync_scroll();
        }
    }
    /// Cancel the selected running job in the panel's own session.
    pub fn selected_job_cancel(&mut self) -> Option<Action> {
        if self.pending.is_some() {
            return None;
        }
        let panel = self.ops_panel.as_ref()?;
        if panel.kind == OpsKind::Agents {
            return None;
        }
        let OpsRow::Job(job) = panel.selected_row()? else {
            return None;
        };
        if job.status != JobStatus::Running
            || panel.session.as_deref() != Some(job.session_id.as_str())
        {
            return None;
        }
        Some(Action {
            command: Command::JobCancel {
                session: job.session_id.clone(),
                id: job.id.clone(),
            },
            pending: Pending::JobCancel,
        })
    }
    pub fn open_selected_agent(&mut self) -> Option<Action> {
        if self.pending.is_some() {
            return None;
        }
        let panel = self.ops_panel.as_ref()?;
        match panel.selected_row()? {
            OpsRow::Agent(agent) => Some(Action {
                command: Command::AgentDetail {
                    session: agent.session_id.clone(),
                    agent: agent.id.clone(),
                },
                pending: Pending::AgentDetail,
            }),
            OpsRow::Job(job) => Some(Action {
                command: Command::JobOutput {
                    session: job.session_id.clone(),
                    id: job.id.clone(),
                },
                pending: Pending::JobOutput,
            }),
        }
    }
    /// Ctrl+O/Ctrl+X are meaningful only while a device/login URL is shown.
    pub fn login_shortcut(&self, code: KeyCode, modifiers: KeyModifiers) -> Option<LoginShortcut> {
        if !modifiers.contains(KeyModifiers::CONTROL) || self.login_url().is_none() {
            return None;
        }
        match code {
            KeyCode::Char('o') => Some(LoginShortcut::Open),
            KeyCode::Char('x') => Some(LoginShortcut::Copy),
            _ => None,
        }
    }
    fn rebuild_ops(&mut self, kind: OpsKind, rows: Vec<OpsRow>, session: Option<String>) {
        let previous = self.ops_panel.take();
        let previous = previous.filter(|panel| panel.kind == kind);
        let tab = previous.as_ref().map(|panel| panel.tab).unwrap_or_default();
        let selected_key = previous
            .as_ref()
            .and_then(|panel| panel.selected_row().map(OpsRow::key));
        let mut panel = OpsPanel::new(kind, rows, session);
        panel.tab = tab;
        if let Some(key) = selected_key
            && let Some(index) = panel.visible().iter().position(|row| row.key() == key)
        {
            panel.selected = index;
        }
        panel.sync_scroll();
        self.ops_panel = Some(panel);
    }
    /// Update an open jobs panel from a `JobCompleted` event. The selected row
    /// stays selected when it still exists; unmatched jobs are ignored.
    pub fn job_completed(&mut self, job: &JobSummary) {
        let Some(panel) = self.ops_panel.as_mut() else {
            return;
        };
        if panel.kind == OpsKind::Agents {
            return;
        }
        let selected_key = panel.selected_row().map(OpsRow::key);
        let now = unix_now();
        let mut found = false;
        for row in &mut panel.rows {
            let OpsRow::Job(entry) = row else {
                continue;
            };
            if entry.session_id != job.session_id || entry.id != job.id {
                continue;
            }
            entry.status = job.status;
            entry.finished_at = if job.status == JobStatus::Running {
                0
            } else {
                now.max(entry.started_at)
            };
            found = true;
        }
        if !found {
            return;
        }
        sort_ops_rows(&mut panel.rows);
        if let Some(key) = selected_key
            && let Some(index) = panel.visible().iter().position(|row| row.key() == key)
        {
            panel.selected = index;
        }
        panel.sync_scroll();
    }
    /// Merge the current-session delegation snapshot into an open agents panel.
    /// Rows from other sessions are retained for the All tab.
    pub fn sync_agents(&mut self, agents: &[crate::AgentRow], session: Option<&str>) {
        let Some(session) = session else {
            return;
        };
        let Some(panel) = self.ops_panel.as_mut() else {
            return;
        };
        if panel.kind != OpsKind::Agents {
            return;
        }
        let selected_key = panel.selected_row().map(OpsRow::key);
        let now = unix_now();
        for agent in agents {
            merge_agent_row(panel, session, agent, now);
        }
        sort_ops_rows(&mut panel.rows);
        restore_selection(panel, selected_key);
    }
    /// Feed a server frame into an open operations panel after `ClientState`
    /// has applied it.
    pub fn observe_event(&mut self, value: &Value, state: &ClientState) {
        if value["method"] != "event" {
            return;
        }
        match value["params"]["event"].as_str() {
            Some("job_completed") => {
                if let Ok(job) =
                    serde_json::from_value::<JobSummary>(value["params"]["data"]["job"].clone())
                {
                    self.job_completed(&job);
                }
            }
            Some("state") => {
                let session = state.snapshot["session"].as_str().map(str::to_owned);
                self.sync_agents(&state.agents, session.as_deref());
            }
            _ => {}
        }
    }
    pub fn cancel(&mut self) {
        if let Some((id, Pending::Login)) = self.pending.take() {
            self.ignored_login_reply = Some(id);
        }
        self.login_attempt = None;
        let return_accounts = self.return_picker.take().filter(|picker| {
            self.account_provider.is_some() && picker.kind == PickerKind::Accounts
        });
        self.confirmation = None;
        self.clear_composer = false;
        self.composer_replacement = None;
        self.composer_insert = None;
        self.deferred_prompt = None;
        self.mode = return_accounts.map_or(Mode::Chat, Mode::Picker);
    }
    pub fn confirming(&self) -> bool {
        self.confirmation.is_some()
    }
    /// Resolve the confirmation overlay. Declining keeps the source session.
    pub fn confirm(&mut self, accept: bool) -> Option<Action> {
        let confirmation = self.confirmation.take()?;
        if accept {
            Some(confirmation.action)
        } else {
            self.session_deletion = None;
            if !matches!(self.mode, Mode::Picker(_)) {
                self.mode = Mode::Chat;
            }
            None
        }
    }
    pub fn back(&mut self) -> bool {
        if let Mode::Picker(p) = &mut self.mode
            && p.searching
        {
            let focus = p.selected_model();
            p.searching = false;
            p.filter.clear();
            p.selected = 0;
            p.restore_model_focus(focus);
            return true;
        }
        if (matches!(self.mode, Mode::ModelInput { .. })
            || matches!(&self.mode, Mode::Picker(p) if matches!(p.kind, PickerKind::Providers | PickerKind::LoginProviders | PickerKind::AddModel)))
            && let Some(picker) = self.return_picker.take()
        {
            self.mode = Mode::Picker(picker);
            return true;
        }
        false
    }
    fn auth_state(&self, provider: &str) -> Option<String> {
        let key = format!("auth.{provider}");
        self.settings
            .as_ref()?
            .snapshot
            .as_ref()?
            .entries
            .iter()
            .find(|entry| entry.key == key)
            .and_then(|entry| entry.value.as_str())
            .map(str::to_owned)
    }
    /// True when the snapshot reports at least one account for the route. A
    /// missing snapshot counts as unknown, which keeps the provider.
    fn provider_authenticated(&self, provider: &str) -> bool {
        match self.auth_state(provider) {
            Some(state) => !state.starts_with("0 account"),
            None => true,
        }
    }
    /// The provider of the saved primary route, kept in the list as a hint even
    /// when it has no stored account yet.
    fn hinted_provider(&self) -> Option<String> {
        self.settings
            .as_ref()?
            .snapshot
            .as_ref()?
            .entries
            .iter()
            .find(|entry| entry.key == "default_models.primary")
            .and_then(|entry| entry.value.get("provider"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    }
    /// The Models picker accepts `a` from either pane. Search must stay a
    /// literal filter so typing `a` never opens the add flow.
    pub fn can_add_model(&self) -> bool {
        matches!(&self.mode, Mode::Picker(p) if p.kind == PickerKind::Models && !p.searching)
    }
    /// Ask before deleting a saved model. A discovered model has no delete path,
    /// because only the workspace catalog stores explicit additions.
    pub fn remove_selected_model(&mut self) -> Result<(), String> {
        let (provider, model, label) = {
            let Mode::Picker(picker) = &self.mode else {
                return Err("No model is selected.".into());
            };
            if picker.kind != PickerKind::Models || picker.searching {
                return Err("No model is selected.".into());
            }
            let index = *picker
                .visible()
                .get(picker.selected)
                .ok_or("No model is selected.")?;
            let choice = picker.items.get(index).ok_or("No model is selected.")?;
            let meta = choice.model.as_ref().ok_or("No model is selected.")?;
            if !meta.catalog {
                return Err("Only a model you added can be removed.".into());
            }
            (
                meta.provider.clone(),
                meta.model_id.clone(),
                choice.label.clone(),
            )
        };
        self.confirmation = Some(Confirmation {
            prompt: format!("Remove the saved model '{label}' from this workspace?"),
            action: Action {
                command: Command::RemoveModel { provider, model },
                pending: Pending::Models,
            },
        });
        Ok(())
    }
    /// Mark the highlighted model as the fallback route, or clear the slot.
    /// Model search text is never captured because the caller uses Ctrl+F.
    pub fn set_fallback_selected(&mut self, clear: bool) -> Option<Action> {
        let Mode::Picker(picker) = &self.mode else {
            return None;
        };
        if picker.kind != PickerKind::Models || picker.searching {
            return None;
        }
        if clear {
            return Some(Action {
                command: Command::SetFallback { route: None },
                pending: Pending::State,
            });
        }
        if picker.rail_focused() {
            return None;
        }
        let index = *picker.visible().get(picker.selected)?;
        let model = picker.items.get(index)?.model.as_ref()?;
        Some(Action {
            command: Command::SetFallback {
                route: Some(format!("{}/{}", model.provider, model.model_id)),
            },
            pending: Pending::State,
        })
    }
    pub fn add_model_form(&mut self) {
        if !self.can_add_model() {
            return;
        }
        let hinted = self.hinted_provider();
        let items = provider_choices(false, |provider| self.auth_state(provider));
        // Model selection lists only providers with an account, plus the saved
        // primary route as a hint. With no authenticated route at all, every row
        // stays so the menu can still lead to a login.
        let authenticated = |choice: &Choice| match &choice.action {
            ChoiceAction::Provider(provider) => self.provider_authenticated(provider),
            _ => false,
        };
        let items = if items.iter().any(&authenticated) {
            items
                .iter()
                .filter(|choice| {
                    authenticated(choice)
                        || matches!(&choice.action, ChoiceAction::Provider(provider) if hinted.as_deref() == Some(provider))
                })
                .cloned()
                .collect()
        } else {
            items
        };
        let Mode::Picker(picker) = std::mem::take(&mut self.mode) else {
            return;
        };
        self.model_focus = picker.selected_model();
        self.return_picker = Some(picker);
        self.mode = Mode::Picker(Picker {
            title: "Add model · select Provider".into(),
            selected: 0,
            kind: PickerKind::Providers,
            filter: String::new(),
            searching: false,
            rail: Rail::default(),
            focus: RailFocus::Models,
            usage: None,
            expanded: false,
            items,
        });
    }
    pub fn picker_text(&mut self, character: char) {
        let Mode::Picker(p) = &mut self.mode else {
            return;
        };
        if p.kind == PickerKind::Usage {
            return;
        }
        if p.searching {
            if p.filter.chars().count() < 128 && !character.is_control() {
                let focus = p.selected_model();
                p.filter.push(character);
                p.selected = 0;
                p.restore_model_focus(focus);
            }
        } else if character == '/' {
            if p.kind == PickerKind::Models {
                p.search_all();
            } else {
                p.searching = true;
            }
        }
    }
    /// Insert pasted text into an open picker's search. Paste always searches,
    /// because a menu without a text field would otherwise drop the text.
    pub fn picker_paste(&mut self, text: &str) {
        let Mode::Picker(p) = &mut self.mode else {
            return;
        };
        if p.kind == PickerKind::Usage {
            return;
        }
        let characters: Vec<char> = text.chars().filter(|c| !c.is_control()).collect();
        if characters.is_empty() {
            return;
        }
        if p.kind == PickerKind::Models && !p.is_searching_all() {
            p.search_all();
        }
        p.searching = true;
        let focus = p.selected_model();
        for character in characters {
            if p.filter.chars().count() >= 128 {
                break;
            }
            p.filter.push(character);
        }
        p.selected = 0;
        p.restore_model_focus(focus);
    }
    /// Route pasted text to the active menu input. Returns true when a menu owns
    /// the text, so it never lands in a hidden composer behind an overlay.
    pub fn paste_into_menu(&mut self, text: &str) -> bool {
        if matches!(self.mode, Mode::Chat) {
            let Some(window) = self.settings.as_mut() else {
                return false;
            };
            if let Some((_, editor)) = &mut window.editing {
                let mut room = 256usize.saturating_sub(editor.text().len());
                for character in text.chars().filter(|c| !c.is_control()) {
                    if room == 0 {
                        break;
                    }
                    editor.insert(character);
                    room -= 1;
                }
                return true;
            }
            window.paste_search(text);
            return true;
        }
        if matches!(self.mode, Mode::Picker(_)) {
            self.picker_paste(text);
            return true;
        }
        false
    }
    pub fn picker_backspace(&mut self) {
        if let Mode::Picker(p) = &mut self.mode
            && p.kind != PickerKind::Usage
            && p.searching
        {
            let focus = p.selected_model();
            p.filter.pop();
            p.selected = 0;
            p.restore_model_focus(focus);
        }
    }
    pub fn consume_login_notification(&mut self, message: &Value, state: &mut ClientState) -> bool {
        if message["id"]
            .as_str()
            .is_some_and(|id| self.ignored_login_reply.as_deref() == Some(id))
        {
            self.ignored_login_reply = None;
            return true;
        }
        if message["method"] != "login" {
            return false;
        }
        let params = &message["params"];
        if self.login_attempt.is_none()
            || params["login_id"].as_str() != self.login_attempt.as_deref()
        {
            return true;
        }
        match params["status"].as_str() {
            Some("completing") => {
                if let Some((id, Pending::Login)) = self.pending.take() {
                    self.ignored_login_reply = Some(id);
                }
                self.wait("Completing browser login…");
            }
            Some("success") => {
                self.pending = None;
                self.login_attempt = None;
                self.mode = Mode::Chat;
                state.command_note(params["message"].as_str().unwrap_or("Login finished."));
                // A login started from the account manager returns to the full
                // list, so the new row and every provider show at once.
                self.restore_account_picker();
                self.account_provider = None;
            }
            Some("failed") => {
                self.pending = None;
                self.login_attempt = None;
                self.mode = Mode::Chat;
                state.note(params["message"].as_str().unwrap_or("Login failed."));
            }
            Some("manual") => {
                if let Mode::Login { automatic, .. } = &mut self.mode {
                    *automatic = false;
                }
                state.note(
                    params["message"]
                        .as_str()
                        .unwrap_or("Paste the redirect URL to complete login."),
                );
            }
            _ => {}
        }
        true
    }
    pub fn favorite_action(&mut self, state: &mut ClientState) -> Result<Action, &'static str> {
        if self.pending.is_some() || state.pages.favorite_pending {
            return Err("Wait for the pending display request.");
        }
        if state.pages.detached || state.pages.session.is_some() {
            return Err("Detached pages cannot be favorited; open a prompt page first.");
        }
        let session = state.snapshot["session"]
            .as_str()
            .ok_or("Session is not ready.")?
            .to_owned();
        let prompt_id = state
            .pages
            .prompt_id
            .ok_or("No confirmed page is selected.")?;
        let favorite = !state.pages.favorite;
        state.pages.favorite_pending = true;
        self.favorite_session = Some(session.clone());
        state.note("Saving favorite...");
        Ok(Action {
            command: Command::SetFavorite(spore_protocol::FavoriteUpdate {
                session,
                prompt_id,
                favorite,
            }),
            pending: Pending::Favorite {
                prompt_id,
                favorite,
            },
        })
    }
    pub fn history_request(&mut self, state: &ClientState) -> Option<Action> {
        if !state.ready
            || state.busy
            || !self.is_chat()
            || self.history_requested
            || !state.pages.follow_latest
            || state.snapshot["messages"]
                .as_array()
                .is_none_or(|a| a.is_empty())
        {
            return None;
        }
        self.history_requested = true;
        self.page_session = None;
        Some(Action {
            command: Command::ReadInteraction {
                index: None,
                direction: 0,
                offset: 0,
                tail: true,
                session: None,
            },
            pending: Pending::Page {
                latest: true,
                submission: state.submissions,
                detached: false,
            },
        })
    }
    /// Follow a just-saved side answer onto its own page. The side agent writes a
    /// separate session, so this read is session-qualified and never disturbs the
    /// primary page.
    pub fn detached_request(&mut self, state: &mut ClientState) -> Option<Action> {
        if !state.ready || !self.is_chat() || self.pending.is_some() {
            return None;
        }
        let (session, index) = state.pages.take_detached_read()?;
        self.page_session = Some(session.clone());
        Some(Action {
            command: Command::ReadInteraction {
                index: Some(index),
                direction: 0,
                offset: 0,
                tail: true,
                session: Some(session),
            },
            pending: Pending::Page {
                latest: false,
                submission: state.submissions,
                detached: true,
            },
        })
    }
    /// Fetch template names without opening a picker or adding command output.
    pub fn refresh_goal_completions(&mut self, state: &ClientState) -> Option<Action> {
        if !state.ready || self.goal_completion_requested || self.goal_completion_pending.is_some()
        {
            return None;
        }
        self.goal_completion_requested = true;
        Some(Action {
            command: Command::GoalList,
            pending: Pending::GoalCompletions,
        })
    }

    /// Read the session goal once, without a transcript note, so an automatic
    /// goal turn after a restart is recognized. The read waits for a idle chat.
    pub fn goal_sync_request(&mut self, state: &ClientState) -> Option<Action> {
        let session = state.snapshot["session"]
            .as_str()
            .filter(|s| !s.is_empty())?;
        if !state.ready
            || state.busy
            || !matches!(self.mode, Mode::Chat)
            || self.pending.is_some()
            || self.goal_synced.as_deref() == Some(session)
        {
            return None;
        }
        self.goal_synced = Some(session.to_owned());
        Some(Action {
            command: Command::GoalStatus,
            pending: Pending::GoalSync,
        })
    }
    /// Take the login page that must open on its own. It returns once for each login.
    pub fn take_login_open(&mut self) -> Option<String> {
        self.open_login_url.take()
    }
    pub fn refresh_settings(&mut self) -> Option<Action> {
        if !matches!(self.mode, Mode::Chat) || self.pending.is_some() {
            return None;
        }
        if let Some(window) = &mut self.settings {
            if matches!(window.usage_effect(), crate::settings::Effect::Usage) {
                return Some(Action {
                    command: Command::Usage,
                    pending: Pending::AuthUsage,
                });
            }
            if window.requested {
                return None;
            }
            window.requested = true;
        } else if self.initial_settings_requested {
            return None;
        }
        self.initial_settings_requested = true;
        Some(Action {
            command: Command::GetSettings,
            pending: Pending::Settings,
        })
    }
    /// Recover from a save that the server rejected because its revision moved.
    /// The client refreshes the snapshot first, then sends the same drafts again.
    pub fn settings_retry_request(&mut self) -> Option<Action> {
        if self.pending.is_some() {
            return None;
        }
        match self.settings_retry {
            SettingsRetry::None => None,
            SettingsRetry::Reload => {
                self.settings_retry = SettingsRetry::Save;
                Some(Action {
                    command: Command::GetSettings,
                    pending: Pending::Settings,
                })
            }
            SettingsRetry::Save => {
                self.settings_retry = SettingsRetry::None;
                // A failed save keeps its drafts, so the retry sends the same
                // changes with the revision of the fresh snapshot.
                let window = self
                    .settings
                    .as_mut()
                    .filter(|window| !window.drafts.is_empty())?;
                window.resave().map(|update| Action {
                    command: Command::ApplySettings(update),
                    pending: Pending::Settings,
                })
            }
        }
    }
    /// Fetch quota on route selection and every minute thereafter.
    /// Failures retain the last values and retry at the next interval.
    pub fn quota_refresh(&mut self, state: &ClientState) -> Option<Action> {
        self.quota_refresh_at_time(state, Instant::now())
    }

    /// Wakes an idle client for the next refresh.
    pub fn quota_refresh_deadline(&self, state: &ClientState) -> Option<Instant> {
        let due = state.ready
            && self.quota_pending.is_none()
            && !state.snapshot["provider"]
                .as_str()
                .unwrap_or_default()
                .is_empty();
        self.quota_refresh_at.filter(|_| due)
    }

    fn quota_refresh_at_time(&mut self, state: &ClientState, now: Instant) -> Option<Action> {
        if !state.ready {
            // A restarting server never answers what the old one was asked.
            self.quota_pending = None;
            return None;
        }
        if self.quota_pending.is_some() {
            return None;
        }
        let provider = state.snapshot["provider"].as_str().unwrap_or_default();
        if provider.is_empty() {
            return None;
        }
        let route_changed = self.quota_provider.as_deref() != Some(provider);
        // Selection can yield to a sibling account without any route change, so
        // the account the host reports must also force a fresh fetch.
        let account_changed = self.quota_account.as_deref() != state.active_account();
        let retry = self.quota_refresh_at.is_none_or(|at| now >= at);
        if !route_changed && !account_changed && !retry {
            return None;
        }
        self.quota_provider = Some(provider.to_owned());
        self.quota_account = state.active_account().map(str::to_owned);
        self.quota_refresh_at = Some(now + Duration::from_secs(60));
        Some(Action {
            command: Command::Usage,
            pending: Pending::QuotaRefresh,
        })
    }
    fn wait(&mut self, message: &str) {
        self.mode = Mode::Waiting(message.into());
        self.pending_window_at = Some(Instant::now() + Duration::from_secs(2));
    }

    pub fn job_refresh_deadline(&self) -> Option<Instant> {
        self.job_refresh_at
            .filter(|_| self.agent_view.as_ref().is_some_and(|view| view.job))
    }

    /// Re-read the open running job's output once its refresh time passes.
    pub fn job_refresh(&mut self) -> Option<Action> {
        if self.pending.is_some()
            || self
                .job_refresh_deadline()
                .is_none_or(|at| Instant::now() < at)
        {
            return None;
        }
        self.job_refresh_at = None;
        let view = self.agent_view.as_ref()?;
        Some(Action {
            command: Command::JobOutput {
                session: view.summary.session_id.clone(),
                id: view.summary.id.clone(),
            },
            pending: Pending::JobOutput,
        })
    }

    pub fn pending_window_deadline(&self) -> Option<Instant> {
        matches!(self.mode, Mode::Waiting(_))
            .then_some(self.pending_window_at)
            .flatten()
    }

    pub fn reveal_pending_window(&mut self, now: Instant) -> bool {
        if self.pending_window_deadline().is_some_and(|at| now >= at) {
            self.pending_window_at = None;
            return true;
        }
        false
    }

    pub fn mode_panel_visible(&self) -> bool {
        !matches!(self.mode, Mode::Chat) && self.pending_window_deadline().is_none()
    }

    /// A modal with its own input precedence. `/help` must not draw over it.
    pub fn blocking_modal_open(&self) -> bool {
        self.confirmation.is_some()
            || self.ops_panel.is_some()
            || self.settings.is_some()
            || self.agent_view.is_some()
            || self.mode_panel_visible()
    }

    /// Whether one command response is still outstanding. Background pollers
    /// check this before they queue more work.
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Drop in-flight manual compaction state after the server connection closes.
    pub fn disconnected(&mut self) {
        self.compact_pending = None;
        self.submitted_command = None;
        self.pending_command = None;
        self.pending = None;
        self.submitted_prompt = None;
    }

    pub fn track(&mut self, id: String, pending: Pending) {
        if matches!(pending, Pending::GoalCompletions) {
            self.goal_completion_pending = Some(id);
            return;
        }
        if matches!(pending, Pending::QuotaRefresh) {
            self.quota_pending = Some(id);
            return;
        }
        if matches!(pending, Pending::Compact) {
            self.compact_pending = Some((id, self.submitted_command.take()));
            return;
        }
        self.pending_command = self
            .submitted_command
            .take()
            .map(|command| (id.clone(), command));
        if matches!(pending, Pending::Models)
            && let Mode::Picker(picker) = &self.mode
        {
            self.model_focus = picker.selected_model();
        }
        if matches!(pending, Pending::Settings)
            && let Some(window) = &mut self.settings
        {
            window.requested = true;
        }
        self.pending = Some((id, pending));
        // Quick commands, turns, and steering replies arrive in milliseconds and
        // must not replace the conversation with a one-frame modal.
        if !matches!(
            pending,
            Pending::Turn
                | Pending::Settings
                | Pending::Page { .. }
                | Pending::Favorite { .. }
                | Pending::AccountLogout
                | Pending::AgentDetail
                | Pending::JobOutput
                | Pending::JobCancel
                | Pending::Delegate
                | Pending::Steer
                | Pending::Mode
                | Pending::ApprovalPolicy
                | Pending::Goal { .. }
                | Pending::GoalManage
                | Pending::GoalEdit
                | Pending::Stats
                // The reply edits the open picker, so it must not be replaced by a wait modal.
                | Pending::DeletePickedSession
        ) {
            self.wait("Please wait…");
        }
    }
    pub fn focus_models(&mut self) {
        if let Mode::Picker(picker) = &mut self.mode {
            picker.focus_models();
        }
    }
    pub fn toggle_focus(&mut self) {
        if let Mode::Picker(picker) = &mut self.mode {
            picker.toggle_focus();
        }
    }
    fn move_usage_row(picker: &mut Picker, delta: isize) {
        let len = picker.visible().len();
        if len == 0 {
            picker.selected = 0;
        } else if delta == 1 {
            picker.selected = (picker.selected + 1).min(len - 1);
        } else if delta == -1 {
            picker.selected = picker.selected.saturating_sub(1);
        } else {
            picker.selected = picker.selected.saturating_add_signed(delta).min(len - 1);
        }
    }

    fn move_provider_row(picker: &mut Picker, delta: isize) {
        if delta == 1 {
            picker.rail_down();
        } else if delta == -1 {
            picker.rail_up();
        } else if delta < 0 {
            picker.rail.selected = 0;
            picker.selected = 0;
        } else if delta > 0 {
            picker.rail.selected = picker.rail_rows().len().saturating_sub(1);
            picker.selected = 0;
        }
    }

    fn move_model_row(picker: &mut Picker, delta: isize) -> bool {
        if picker.kind != PickerKind::Models || picker.is_searching_all() {
            return false;
        }
        if picker.focus == RailFocus::Providers {
            Self::move_provider_row(picker, delta);
            return true;
        }
        if delta == 1 {
            picker.model_down();
            return true;
        }
        if delta == -1 {
            picker.model_up();
            return true;
        }
        false
    }

    pub fn move_selection(&mut self, delta: isize) {
        let Mode::Picker(picker) = &mut self.mode else {
            return;
        };
        if picker.kind == PickerKind::Usage {
            Self::move_usage_row(picker, delta);
            return;
        }
        if Self::move_model_row(picker, delta) {
            return;
        }
        let len = picker.visible().len();
        if len == 0 {
            picker.selected = 0;
        } else if delta == 1 {
            picker.selected = (picker.selected + 1) % len;
        } else if delta == -1 {
            picker.selected = if picker.selected == 0 {
                len - 1
            } else {
                picker.selected - 1
            };
        } else {
            picker.selected = picker.selected.saturating_add_signed(delta).min(len - 1);
        }
    }
    /// Space on the usage dashboard expands or collapses the selected row's
    /// local details. Other pickers never handle Space here.
    pub fn toggle_usage_detail(&mut self) -> bool {
        let Mode::Picker(picker) = &mut self.mode else {
            return false;
        };
        if picker.kind != PickerKind::Usage {
            return false;
        }
        let selected = picker.selected;
        let Some(panel) = picker.usage.as_mut() else {
            return false;
        };
        panel.toggle_expanded(selected);
        true
    }
    fn selected_account(&self) -> Option<(String, String)> {
        let Mode::Picker(picker) = &self.mode else {
            return None;
        };
        if picker.kind != PickerKind::Accounts {
            return None;
        }
        let index = *picker.visible().get(picker.selected)?;
        let ChoiceAction::Send(
            Command::SelectAccount {
                provider,
                account_id,
            },
            Pending::AccountSelect,
        ) = &picker.items.get(index)?.action
        else {
            return None;
        };
        Some((provider.clone(), account_id.clone()))
    }

    /// Rebuild an open account manager, or populate it while its list request
    /// is still pending. The account id stays internal and never reaches a row.
    fn restore_account_picker(&mut self) {
        if self.account_provider.is_some()
            && self
                .return_picker
                .as_ref()
                .is_some_and(|picker| picker.kind == PickerKind::Accounts)
            && let Some(picker) = self.return_picker.take()
        {
            self.mode = Mode::Picker(picker);
        }
    }
    fn account_picker(
        &self,
        accounts: &[AccountSummary],
        focus: Option<&(String, String)>,
    ) -> Picker {
        if let Some(provider) = &self.account_provider {
            login::provider_accounts_picker(accounts, provider, focus)
        } else {
            accounts_picker(accounts, focus)
        }
    }
    pub fn can_add_account(&self) -> bool {
        self.account_provider.is_some()
            && matches!(&self.mode, Mode::Picker(picker) if picker.kind == PickerKind::Accounts)
    }
    pub fn add_account(&mut self) -> Option<Action> {
        if !self.can_add_account() {
            return None;
        }
        if let Mode::Picker(picker) = &mut self.mode {
            picker.selected = picker.items.iter().position(|choice| {
                matches!(choice.action, ChoiceAction::Send(Command::Login { .. }, _))
            })?;
        }
        self.choose()
    }
    pub fn accounts_changed(&mut self, accounts: &[AccountSummary], state: &mut ClientState) {
        if let Some(window) = self.settings.as_mut() {
            window.accounts_stale();
        }
        let interested = matches!(&self.mode, Mode::Picker(picker) if picker.kind == PickerKind::Accounts)
            || matches!(
                &self.pending,
                Some((_, Pending::Accounts | Pending::AccountLogout))
            );
        if !interested {
            return;
        }
        if accounts.is_empty() && self.account_provider.is_none() {
            self.mode = Mode::Chat;
            state.note("No accounts available.");
            return;
        }
        let focus = self
            .account_focus
            .clone()
            .or_else(|| self.selected_account());
        self.mode = Mode::Picker(self.account_picker(accounts, focus.as_ref()));
    }

    /// Log out the account under the cursor. A provider-scoped refresh follows;
    /// the manager stays open and focus is restored by `accounts_changed`.
    pub fn logout_selected(&mut self) -> Option<Action> {
        let Mode::Picker(picker) = &self.mode else {
            return None;
        };
        if picker.kind != PickerKind::Accounts {
            return None;
        }
        let index = *picker.visible().get(picker.selected)?;
        let choice = picker.items.get(index)?;
        let ChoiceAction::Send(
            Command::SelectAccount {
                provider,
                account_id,
            },
            Pending::AccountSelect,
        ) = &choice.action
        else {
            return None;
        };
        self.account_focus = Some((provider.clone(), account_id.clone()));
        Some(Action {
            command: Command::LogoutAccount {
                provider: provider.clone(),
                account_id: account_id.clone(),
            },
            pending: Pending::AccountLogout,
        })
    }

    /// Move the account under the cursor up or down its provider priority order.
    /// The server persists the order and publishes a refreshed accounts list.
    pub fn move_account(&mut self, delta: i8) -> Option<Action> {
        if !matches!(delta, -1 | 1) {
            return None;
        }
        let (provider, account_id) = self.selected_account()?;
        self.account_focus = Some((provider.clone(), account_id.clone()));
        Some(Action {
            command: Command::MoveAccount {
                provider,
                account_id,
                delta,
            },
            pending: Pending::Accounts,
        })
    }

    fn choose_explicit_model(&mut self, provider: String, model: String) -> Option<Action> {
        // Explicit routes skip the thinking step used by default slots.
        let key = self.default_model_key.take().expect("model route");
        if let Some(window) = self.settings.as_mut() {
            window.drafts.insert(
                key.clone(),
                serde_json::json!(format!("{provider}/{model}")),
            );
            window.message = if key == "pinned_model" {
                "Pinned model ready. Press a to save it, x for auto.".into()
            } else {
                "Provider model ready. Press a to save it, d for current.".into()
            };
        }
        self.return_picker = None;
        self.mode = Mode::Chat;
        None
    }

    fn choose_default_thinking(
        &mut self,
        provider: String,
        model: String,
        picker: &Picker,
        index: usize,
    ) -> Option<Action> {
        let key = self.default_model_key.take().expect("default slot");
        let levels = picker.items[index]
            .model
            .as_ref()
            .map(|model| model.reasoning_efforts.clone())
            .unwrap_or_default();
        let mut items = vec![Choice {
            label: "default (provider default)".into(),
            model: None,
            action: ChoiceAction::DefaultModel(
                key.clone(),
                serde_json::json!({
                    "provider":provider, "model":model, "thinking":null,
                }),
            ),
        }];
        items.extend(levels.into_iter().map(|level| Choice {
            label: level.clone(),
            model: None,
            action: ChoiceAction::DefaultModel(
                key.clone(),
                serde_json::json!({
                    "provider":provider, "model":model, "thinking":level,
                }),
            ),
        }));
        self.mode = Mode::Picker(Picker {
            title: format!("{} thinking", spore_protocol::settings::title(&key)),
            items,
            selected: 0,
            kind: PickerKind::DefaultThinking,
            filter: String::new(),
            searching: false,
            rail: Rail::default(),
            focus: RailFocus::Models,
            usage: None,
            expanded: false,
        });
        None
    }

    fn choose_default_model(&mut self, key: String, value: Value) -> Option<Action> {
        if let Some(window) = self.settings.as_mut() {
            window.drafts.insert(key, value);
            window.message = "Default model ready. Press a to save it.".into();
        }
        self.return_picker = None;
        self.mode = Mode::Chat;
        None
    }

    fn choose_send(
        &mut self,
        command: Command,
        pending: Pending,
        mut picker: Picker,
        index: usize,
    ) -> Option<Action> {
        let keep_picker = picker.kind == PickerKind::Accounts
            && self.account_provider.is_some()
            && matches!(command, Command::Login { .. });
        if keep_picker {
            self.return_picker = Some(picker);
        } else {
            picker.items.remove(index);
            self.return_picker = None;
        }
        Some(Action { command, pending })
    }

    fn choose_provider(&mut self, provider: String) -> Option<Action> {
        let known = self
            .return_picker
            .as_ref()
            .map(|models| add_model_choices(models, &provider))
            .unwrap_or_default();
        if known.is_empty() {
            self.mode = Mode::ModelInput { provider };
            return None;
        }
        let mut items = known;
        items.push(custom_model_choice(&provider));
        self.mode = Mode::Picker(Picker {
            title: format!("Add model · {provider} · select Model"),
            items,
            selected: 0,
            kind: PickerKind::AddModel,
            filter: String::new(),
            searching: false,
            rail: Rail::default(),
            focus: RailFocus::Models,
            usage: None,
            expanded: false,
        });
        None
    }

    pub fn choose(&mut self) -> Option<Action> {
        let Mode::Picker(picker) = &self.mode else {
            return None;
        };
        if picker.rail_focused() {
            return None;
        }
        let index = *picker.visible().get(picker.selected)?;
        let action = picker.items.get(index)?.action.clone();
        let Mode::Picker(mut picker) = std::mem::take(&mut self.mode) else {
            return None;
        };
        match action {
            ChoiceAction::Send(Command::SelectModel { provider, model }, _)
                if matches!(
                    self.default_model_key.as_deref(),
                    Some("api_proxy.provider_model" | "pinned_model")
                ) =>
            {
                self.choose_explicit_model(provider, model)
            }
            ChoiceAction::Send(Command::SelectModel { provider, model }, _)
                if self.default_model_key.is_some() =>
            {
                self.choose_default_thinking(provider, model, &picker, index)
            }
            ChoiceAction::DefaultModel(key, value) => self.choose_default_model(key, value),
            ChoiceAction::Send(command, pending) => {
                self.choose_send(command, pending, picker, index)
            }
            ChoiceAction::Provider(provider) => {
                picker.items.remove(index);
                self.choose_provider(provider)
            }
            ChoiceAction::AddModelInput(provider) => {
                self.mode = Mode::ModelInput { provider };
                None
            }
            // A permission row is acted on with A, E, or D, not with Enter.
            ChoiceAction::Permission => {
                self.mode = Mode::Picker(picker);
                None
            }
            ChoiceAction::LoginCategory(category) => {
                self.return_picker = Some(picker);
                self.mode = Mode::Picker(Picker {
                    title: category.title().into(),
                    items: login_provider_choices(category),
                    selected: 0,
                    kind: PickerKind::LoginProviders,
                    filter: String::new(),
                    searching: false,
                    rail: Rail::default(),
                    focus: RailFocus::Models,
                    usage: None,
                    expanded: false,
                });
                None
            }
            ChoiceAction::StartupProfile(profile) => {
                picker.title = "Startup timings".into();
                picker.kind = PickerKind::ProfilingDetails;
                picker.items = profile
                    .details()
                    .into_iter()
                    .map(|label| Choice {
                        label,
                        model: None,
                        action: ChoiceAction::Close,
                    })
                    .collect();
                picker.selected = 0;
                picker.filter.clear();
                self.mode = Mode::Picker(picker);
                None
            }
            ChoiceAction::Goal { name, .. } => {
                self.mode = Mode::Chat;
                Some(Action {
                    command: Command::GoalSelect { name },
                    pending: Pending::Goal {
                        set: true,
                        resume: false,
                    },
                })
            }
            ChoiceAction::Close => {
                self.mode = Mode::Chat;
                None
            }
        }
    }
    fn selected_goal(&self) -> Option<(String, bool)> {
        let Mode::Picker(picker) = &self.mode else {
            return None;
        };
        if picker.kind != PickerKind::Goals {
            return None;
        }
        let index = *picker.visible().get(picker.selected)?;
        match &picker.items.get(index)?.action {
            ChoiceAction::Goal { name, builtin, .. } => Some((name.clone(), *builtin)),
            _ => None,
        }
    }

    /// Expand or collapse the selected goal objective. Search keeps spaces.
    pub fn toggle_goal_expansion(&mut self) -> bool {
        let Mode::Picker(picker) = &mut self.mode else {
            return false;
        };
        if picker.kind != PickerKind::Goals || picker.searching {
            return false;
        }
        picker.expanded = !picker.expanded;
        true
    }

    /// Ask for the selected custom template text, then prefill the composer for
    /// an edit. Built-in templates are read-only.
    pub fn edit_selected_goal(&mut self) -> Result<Action, &'static str> {
        let (name, builtin) = self
            .selected_goal()
            .ok_or("No goal template is selected.")?;
        if builtin {
            return Err("Built-in goal templates cannot be edited.");
        }
        self.goal_edit_name = Some(name);
        self.mode = Mode::Chat;
        Ok(Action {
            command: Command::GoalList,
            pending: Pending::GoalEdit,
        })
    }

    /// Confirm trashing the selected resume row, never a typed search query.
    pub fn delete_selected_session(&mut self, state: &ClientState) -> bool {
        if self.confirmation.is_some() || self.pending.is_some() || self.session_deletion.is_some()
        {
            return false;
        }
        let Mode::Picker(picker) = &self.mode else {
            return false;
        };
        if picker.kind != PickerKind::Sessions || picker.searching {
            return false;
        }
        let Some(index) = picker.visible().get(picker.selected).copied() else {
            return false;
        };
        let Some(Choice {
            action: ChoiceAction::Send(Command::Resume { session: target }, _),
            ..
        }) = picker.items.get(index)
        else {
            return false;
        };
        let Some(owner) = session_id(state) else {
            return false;
        };
        self.session_deletion = Some((owner.clone(), target.clone(), picker.clone()));
        self.confirmation = Some(Confirmation {
            prompt: format!("Move session '{target}' to trash for 7 days?"),
            action: Action {
                command: Command::DeleteSession {
                    session: owner,
                    target: Some(target.clone()),
                },
                pending: Pending::DeletePickedSession,
            },
        });
        true
    }

    /// Delete the selected custom template after explicit confirmation.
    pub fn delete_selected_goal(&mut self) -> Result<(), &'static str> {
        let (name, builtin) = self
            .selected_goal()
            .ok_or("No goal template is selected.")?;
        if builtin {
            return Err("Built-in goal templates cannot be deleted.");
        }
        self.confirmation = Some(Confirmation {
            prompt: format!("Delete the custom goal template '{name}'?"),
            action: Action {
                command: Command::GoalDelete { name },
                pending: Pending::GoalDelete,
            },
        });
        Ok(())
    }

    /// Close the goals menu and return the save command for the active goal.
    pub fn create_goal(&mut self) -> Option<String> {
        if !matches!(&self.mode, Mode::Picker(picker) if picker.kind == PickerKind::Goals) {
            return None;
        }
        self.mode = Mode::Chat;
        Some("/goal save ".into())
    }

    fn open_goal_picker(&mut self, goals: &[Value]) {
        let items = goals
            .iter()
            .filter_map(|goal| {
                let name = goal["name"].as_str()?.to_owned();
                let title = goal["title"].as_str().unwrap_or(&name);
                let builtin = goal["builtin"].as_bool().unwrap_or(false);
                let objective = goal["objective"].as_str().unwrap_or("").to_owned();
                Some(Choice {
                    label: format!(
                        "{} {name} · {}",
                        if builtin { "★" } else { "·" },
                        sanitize(title)
                    ),
                    model: None,
                    action: ChoiceAction::Goal {
                        name: name.clone(),
                        builtin,
                        objective,
                    },
                })
            })
            .collect();
        self.mode = Mode::Picker(Picker {
            title: format!("Goals · {} templates", goals.len()),
            items,
            selected: 0,
            kind: PickerKind::Goals,
            filter: String::new(),
            searching: false,
            rail: Rail::default(),
            focus: RailFocus::Models,
            usage: None,
            expanded: false,
        });
    }

    /// True while a goal command reply is expected.
    pub fn pending_is_goal(&self) -> bool {
        matches!(
            self.pending.as_ref(),
            Some((
                _,
                Pending::Goal { .. }
                    | Pending::GoalList
                    | Pending::GoalManage
                    | Pending::GoalEdit
                    | Pending::GoalSave
                    | Pending::GoalUpdate
                    | Pending::GoalDelete
            ))
        )
    }

    pub fn submit(
        &mut self,
        text: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        // Capture only a known command in chat, never hidden login/model input.
        let first = text.split_whitespace().next().unwrap_or_default();
        let known = command_spec(first).is_some()
            || first
                .strip_prefix('/')
                .is_some_and(|name| command_spec(name).is_some());
        let source = (matches!(self.mode, Mode::Chat) && known).then(|| sanitize(text.trim()));
        let previous = std::mem::replace(&mut state.command_source, source);
        let result = self.submit_input(text, state);
        state.command_source = previous;
        result
    }

    fn submit_input(
        &mut self,
        text: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        // Modal input (login, model entry) and an in-flight command keep the
        // original single-purpose submission path.
        if self.pending.is_some() || !matches!(self.mode, Mode::Chat) {
            return self.submit_core(text, state);
        }
        self.clear_composer = false;
        self.composer_replacement = None;
        self.composer_insert = None;
        self.deferred_prompt = None;
        // Only a literal first-character bang invokes the shell. Do not parse
        // slash directives or skill mentions in the command's arguments.
        if let Some(command) = text.strip_prefix('!') {
            return self.submit_core(&format!("/exec {command}"), state);
        }
        // A known command written with an extra slash runs the command instead of
        // escaping it, so `//clear` clears the composer.
        let rewritten = collapsed_leading_command(text);
        let text = rewritten.as_deref().unwrap_or(text);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        // `//` means a literal prompt. Only the escape slash is removed; no
        // trailing directive is parsed from the rest of the line.
        if trimmed.starts_with("//") {
            let literal = unescape_double_slash(text);
            return self.send_prompt(&literal, state);
        }
        // `/btw` and `/request` are explicit commands: only the first token is
        // recognized, and everything after it stays literal argument text,
        // including other slash tokens and newlines.
        if starts_with_detached_command(text)
            || (trimmed
                .split_whitespace()
                .next()
                .and_then(command_spec)
                .is_some_and(|spec| spec.kind == CommandKind::Session)
                && trimmed.split_whitespace().count() > 1)
        {
            return self.submit_core(text, state);
        }
        // A leading solo command cannot take a detached command as an argument.
        // `/question /btw` stays literal because the first token is no command.
        let first = trimmed.split_whitespace().next().unwrap_or_default();
        if let Some(spec) = command_spec(first)
            && requires_solo_prompt(spec.kind)
            && let Some(trailing) = trimmed
                .split_whitespace()
                .skip(1)
                .find(|word| matches!(*word, "/btw" | "/request"))
        {
            return Err(format!(
                "{trailing} must be sent alone; the prompt was retained."
            ));
        }
        // A closing `/btw` turns the message into a detached side question, so
        // `what changed /btw` means the same as `/btw what changed`.
        if let Some(question) = trailing_btw_question(trimmed) {
            return self.submit_core(&question, state);
        }
        if let Some((command, draft)) = inline_command(text) {
            let action = self.submit_core(command, state)?;
            if !self.clear_composer && self.composer_replacement.is_none() {
                self.composer_replacement = Some(draft);
            }
            return Ok(action);
        }
        let parsed = parse_trailing_commands(text);
        if parsed.directives.is_empty() {
            return self.submit_without_directives(text, state);
        }
        self.submit_directives(parsed, state)
    }
    fn submit_without_directives(
        &mut self,
        text: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        let trimmed = text.trim();
        if let Some(name) = solo_skill_name(trimmed)
            && !state.skills.iter().any(|skill| skill.name == name)
        {
            return Err(unknown_skill_error(name, state));
        }
        if has_skill_token(trimmed) {
            return self.send_prompt(text, state);
        }
        // A solo unknown slash command is an error. With arguments, unknown
        // slash input stays ordinary prompt text. Known commands still execute.
        let mut words = trimmed.split_whitespace();
        let first = words.next().unwrap_or_default();
        if trimmed.starts_with('/') && command_spec(first).is_none() {
            if command_like(first) && words.next().is_none() {
                return Err(unknown_command_error(first, state));
            }
            // A lone slash names no command. Reject it in the composer like any
            // other unknown command, so it never becomes a billed prompt.
            if trimmed == "/" {
                return Err(bare_slash_error());
            }
            return self.send_prompt(text, state);
        }
        self.submit_core(text, state)
    }

    fn validate_directive_prompt(parsed: &ParsedInput) -> Result<(), String> {
        if parsed.prompt.is_empty() {
            return Ok(());
        }
        for directive in &parsed.directives {
            let Some(spec) = directive.split_whitespace().next().and_then(command_spec) else {
                continue;
            };
            if requires_solo_prompt(spec.kind)
                || (spec.kind == CommandKind::Session && directive.split_whitespace().count() > 1)
            {
                return Err(format!(
                    "{} must be sent alone; the prompt was retained.",
                    spec.name
                ));
            }
        }
        Ok(())
    }

    fn submit_bare_directive(
        &mut self,
        spec: &CommandSpec,
        directive: &str,
        prompt: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        if !prompt.is_empty() {
            return Ok(None);
        }
        if !matches!(
            spec.kind,
            CommandKind::Btw | CommandKind::Request | CommandKind::Exec
        ) {
            self.ensure_command_allowed(spec, state)?;
        }
        self.submit_core(directive, state)
    }

    fn send_mode_directive(
        &mut self,
        spec: &CommandSpec,
        directive: &str,
        prompt: &str,
        state: &mut ClientState,
    ) -> Result<(), String> {
        if directive.split_whitespace().nth(1).is_some() || prompt.trim().is_empty() {
            let _ = self.submit_core(directive, state)?;
        } else {
            self.queue_once = spec.kind == CommandKind::SendQueue;
            self.steer_once = spec.kind == CommandKind::SendSteer;
        }
        Ok(())
    }

    fn finish_directives(
        &mut self,
        prompt: String,
        clear: bool,
        replacement: Option<String>,
        action: Option<Action>,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        if clear {
            self.clear_composer = true;
            return Ok(None);
        }
        if let Some(action) = action {
            if !prompt.trim().is_empty() {
                self.deferred_prompt = Some(prompt);
            }
            return Ok(Some(action));
        }
        if let Some(replacement) = replacement {
            self.composer_replacement = Some(replacement);
            return Ok(None);
        }
        if prompt.trim().is_empty() {
            return Ok(None);
        }
        self.send_prompt(&prompt, state)
    }

    /// Run the directives that trail or lead a prompt, then send what is left
    /// of the prompt.
    fn submit_directives(
        &mut self,
        parsed: ParsedInput,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        Self::validate_directive_prompt(&parsed)?;
        let mut prompt = parsed.prompt;
        let mut clear = false;
        let mut replacement = None;
        let mut action = None;
        for directive in parsed.directives {
            let words: Vec<_> = directive.split_whitespace().collect();
            let Some(spec) = words.first().and_then(|word| command_spec(word)) else {
                continue;
            };
            match spec.kind {
                CommandKind::Clear => {
                    if words.len() != 1 {
                        return Err(format!("Usage: {}", spec.usage));
                    }
                    clear = true;
                    replacement = None;
                    prompt.clear();
                }
                CommandKind::Fs => {
                    let path = directive.strip_prefix(spec.name).unwrap_or_default().trim();
                    fs_directive(path, spec.usage, state, &mut prompt, &mut replacement);
                }
                CommandKind::Adhd => {
                    self.ensure_command_allowed(spec, state)?;
                    if let Some(result) = self.submit_core(&directive, state)? {
                        action = Some(result);
                    }
                }
                CommandKind::Help
                | CommandKind::Profiling
                | CommandKind::Hotkeys
                | CommandKind::Session
                | CommandKind::Stats
                | CommandKind::Attach => {
                    if let Some(result) = self.submit_core(&directive, state)? {
                        action = Some(result);
                    }
                }
                CommandKind::SendQueue | CommandKind::SendSteer => {
                    self.send_mode_directive(spec, &directive, &prompt, state)?;
                }
                CommandKind::New
                | CommandKind::Resume
                | CommandKind::Model
                | CommandKind::Thinking
                | CommandKind::Login
                | CommandKind::Settings
                | CommandKind::Storage
                | CommandKind::ApiProxy
                | CommandKind::Usage
                | CommandKind::Compact
                | CommandKind::Delegate
                | CommandKind::Mode
                | CommandKind::ApprovalPolicy
                | CommandKind::Sandbox
                | CommandKind::Accounts
                | CommandKind::Jobs
                | CommandKind::Services
                | CommandKind::Agents
                | CommandKind::Branch
                | CommandKind::Rewind
                | CommandKind::Tree
                | CommandKind::Btw
                | CommandKind::Request
                | CommandKind::Exec
                | CommandKind::Goal => {
                    // A remainder was rejected above. A bare interactive
                    // directive is a normal command and opens its menu.
                    if let Some(result) =
                        self.submit_bare_directive(spec, &directive, &prompt, state)?
                    {
                        return Ok(Some(result));
                    }
                }
            }
        }
        self.finish_directives(prompt, clear, replacement, action, state)
    }
    /// Submit an automatic queued main follow-up. It keeps the one-shot queue
    /// override and stays on the main session even when the reader is on a
    /// detached page. The images that were attached when the user queued it are
    /// attached for this turn. When idle this behaves exactly like
    /// [`Self::submit`].
    pub fn submit_queued(
        &mut self,
        queued: &QueuedPrompt,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        self.queue_once = true;
        self.queued_submission = true;
        // The composer was cleared when the user queued the prompt, so its
        // pending list is free for the images that wait with the text. An idle
        // turn takes them, and a still-busy turn moves them into the new item.
        let pending = std::mem::replace(&mut self.attachments, queued.attachments.clone());
        let result = self.submit(&queued.text, state);
        if !matches!(result, Ok(Some(_))) {
            // Nothing left the host: keep the composer as it was, so the queued
            // images never attach to a different message.
            self.attachments = pending;
        }
        self.queued_submission = false;
        self.queue_once = false;
        result
    }

    /// Submit with a one-shot steering override: while a turn is active the text
    /// steers it regardless of the persistent send mode. When idle this behaves
    /// exactly like [`Self::submit`]. The persistent mode is never changed, and
    /// the override is cleared even when submission fails or stays local.
    pub fn submit_steer(
        &mut self,
        text: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        self.steer_once = true;
        let result = self.submit(text, state);
        self.steer_once = false;
        result
    }
    fn ensure_command_allowed(
        &self,
        spec: &CommandSpec,
        state: &ClientState,
    ) -> Result<(), String> {
        if !state.busy {
            return Ok(());
        }
        if command_allowed_while_busy(spec.kind) {
            return Ok(());
        }
        Err("Cancel or finish the active turn before using a command.".into())
    }
    fn send_prompt(
        &mut self,
        text: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        // A normal prompt typed while a detached page is on screen continues
        // that side context instead of starting a main-session turn. Automatic
        // queued main follow-ups bypass this routing.
        if !self.queued_submission
            && let Some(session) = state.pages.viewing_detached_session()
        {
            return self.send_detached_prompt(text, state, session);
        }
        let queued_once = std::mem::take(&mut self.queue_once);
        let steer_once = std::mem::take(&mut self.steer_once);
        if !state.busy {
            return Ok(Some(Action {
                command: Command::Prompt {
                    text: text.into(),
                    attachments: std::mem::take(&mut self.attachments),
                },
                pending: Pending::Turn,
            }));
        }
        let send_mode = if queued_once {
            SendMode::Queue
        } else if steer_once {
            SendMode::Steer
        } else {
            self.send_mode
        };
        match send_mode {
            SendMode::Queue => self.queue_follow_up(text, state),
            SendMode::Steer => self.steer(text, state),
        }
    }

    fn queue_follow_up(
        &mut self,
        text: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        if state.queued.len() >= 8 {
            return Err("Follow-up queue is full; input was retained.".into());
        }
        // The images leave the composer with the text, so they cannot attach to
        // a later message while this one waits.
        let attachments = std::mem::take(&mut self.attachments);
        state.queued.push_back(QueuedPrompt::new(text, attachments));
        state.note("Queued for after the current turn.");
        Ok(None)
    }

    fn steer(&mut self, text: &str, state: &mut ClientState) -> Result<Option<Action>, String> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        if text.len() > 8192 {
            return Err("Steering messages are limited to 8192 bytes; use /send-queue.".into());
        }
        let session = state.snapshot["session"]
            .as_str()
            .filter(|session| !session.is_empty())
            .ok_or("Session is not ready for steering.")?
            .to_owned();
        let turn_id = state
            .active_turn
            .clone()
            .ok_or("Wait for the active turn to start, then press Enter to steer.")?;
        self.steer_counter = self.steer_counter.wrapping_add(1);
        let id = format!("steer-{:x}", self.steer_counter);
        // Show the text now: the engine applies it at the next model
        // request, which can be many seconds away.
        state.steering_sent(&id, text);
        Ok(Some(Action {
            command: Command::Steer(spore_protocol::SteeringInput {
                session,
                turn_id,
                id,
                text: text.into(),
            }),
            pending: Pending::Steer,
        }))
    }
    /// Continue the detached context whose page is on screen. The side answer
    /// is written in that same session and followed once its page is saved.
    fn send_detached_prompt(
        &mut self,
        text: &str,
        state: &mut ClientState,
        session: String,
    ) -> Result<Option<Action>, String> {
        if state.detached_turn.is_some() {
            return Err("Wait for the detached answer to finish.".into());
        }
        if !self.attachments.is_empty() {
            return Err(
                "Detached pages do not carry attachments; clear them or open a prompt page first."
                    .into(),
            );
        }
        self.btw_pending = true;
        Ok(Some(Action {
            command: Command::Btw {
                text: text.into(),
                session: Some(session),
            },
            pending: Pending::Turn,
        }))
    }
    fn add_model_input(provider: &str, text: &str) -> Result<Option<Action>, String> {
        let model = text.trim();
        if model.is_empty()
            || model.len() > 256
            || model.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err("Enter a model identifier without spaces (at most 256 bytes).".into());
        }
        Ok(Some(Action {
            command: Command::AddModel {
                provider: provider.into(),
                model: model.into(),
            },
            pending: Pending::Models,
        }))
    }

    fn submit_core(
        &mut self,
        text: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        let known = text
            .split_whitespace()
            .next()
            .and_then(command_spec)
            .is_some();
        let source = (matches!(self.mode, Mode::Chat) && known).then(|| {
            state
                .command_source
                .clone()
                .unwrap_or_else(|| sanitize(text.trim()))
        });
        let previous = std::mem::replace(&mut state.command_source, source.clone());
        let result = self.submit_core_inner(text, state);
        state.command_source = previous;
        self.submitted_command = if matches!(result, Ok(Some(_))) {
            source
        } else {
            None
        };
        result
    }

    fn submit_core_inner(
        &mut self,
        text: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        if self.pending.is_some() {
            return Err("Wait for the command to finish, or press Esc.".into());
        }
        if let Mode::ModelInput { provider } = &self.mode {
            return Self::add_model_input(provider, text);
        }
        if let Mode::Login {
            user_code: Some(_), ..
        } = &self.mode
        {
            return Err(
                "This device login finishes automatically; wait for approval or press Esc.".into(),
            );
        }
        if self.masked() {
            let compatible = matches!(&self.mode, Mode::Login { provider, .. } if provider == "openai-compatible");
            let endpoint_stage = matches!(&self.mode, Mode::Login { provider, automatic: true, .. } if provider == "openai-compatible");
            if (text.trim().is_empty() && (!compatible || endpoint_stage)) || text.len() > 16384 {
                return Err("Enter the requested login input (at most 16 KiB).".into());
            }
            return Ok(Some(Action {
                command: Command::LoginComplete {
                    input: SensitiveInput::new(text.into()),
                },
                pending: if endpoint_stage {
                    Pending::Challenge
                } else {
                    Pending::Login
                },
            }));
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if !trimmed.starts_with('/') {
            return self.send_prompt(text, state);
        }
        let words: Vec<_> = trimmed.split_whitespace().collect();
        let Some(spec) = words.first().and_then(|word| command_spec(word)) else {
            return Err(help(CommandContext::Chat));
        };
        if !matches!(
            spec.kind,
            CommandKind::Btw | CommandKind::Request | CommandKind::Exec
        ) {
            self.ensure_command_allowed(spec, state)?;
        }
        if matches!(spec.kind, CommandKind::Model | CommandKind::Login) {
            let window = self
                .settings
                .get_or_insert_with(crate::settings::Window::default);
            // The API Proxy tab picks its route through the same picker, so it
            // keeps the tab it was opened on.
            let proxy_route = window
                .entries()
                .get(window.selected)
                .is_some_and(|entry| entry.key == "api_proxy.provider_model");
            if !proxy_route {
                window.group = crate::settings::TAB_MODEL;
            }
        }
        self.submit_a(spec, words, trimmed, state)
    }
    fn exec_command(
        spec: &CommandSpec,
        trimmed: &str,
        state: &mut ClientState,
    ) -> Result<(Command, Pending), String> {
        if !state.supports("exec") {
            return Err("This server does not support /exec.".into());
        }
        let command = trimmed.strip_prefix(spec.name).unwrap_or_default().trim();
        if command.is_empty() || command.len() > 16_384 || command.contains('\0') {
            return Err("Enter a command after /exec or ! (at most 16 KiB, without NUL).".into());
        }
        state.submit_exec(command);
        Ok((
            Command::Exec {
                command: command.into(),
            },
            Pending::Exec,
        ))
    }

    fn request_command(
        spec: &CommandSpec,
        trimmed: &str,
        state: &ClientState,
    ) -> Result<(Command, Pending), String> {
        let text = trimmed.strip_prefix(spec.name).unwrap_or_default().trim();
        if state.busy {
            return Err("Cancel or finish the active turn before using /request.".into());
        }
        if text.is_empty() {
            return Err("Enter a message after /request.".into());
        }
        Ok((Command::Request { text: text.into() }, Pending::Turn))
    }

    fn thinking_command(words: &[&str], state: &ClientState) -> Result<(Command, Pending), String> {
        let effort = match words {
            [_] => {
                let levels = state.snapshot["reasoning_efforts"]
                    .as_array()
                    .filter(|levels| !levels.is_empty())
                    .ok_or("This model has no selectable thinking levels.")?;
                let current = &state.snapshot["reasoning_effort"];
                let next = levels
                    .iter()
                    .position(|level| level == current)
                    .map_or(0, |index| (index + 1) % levels.len());
                Some(
                    levels[next]
                        .as_str()
                        .ok_or("Invalid thinking levels.")?
                        .to_owned(),
                )
            }
            [_, "default"] => None,
            [_, level] => Some(if *level == "off" { "none" } else { level }.to_string()),
            _ => return Err("Usage: /thinking [level|default]".into()),
        };
        Ok((Command::SetThinking { effort }, Pending::Thinking))
    }

    fn model_command(
        &mut self,
        spec: &CommandSpec,
        words: &[&str],
    ) -> Result<(Command, Pending), String> {
        match words {
            [_] => {
                self.default_model_key = self.settings.as_ref().and_then(|window| {
                    window
                        .entries()
                        .get(window.selected)
                        .filter(|entry| {
                            spore_protocol::settings::DEFAULT_MODEL_KEYS
                                .contains(&entry.key.as_str())
                                || matches!(
                                    entry.key.as_str(),
                                    "api_proxy.provider_model" | "pinned_model"
                                )
                        })
                        .map(|entry| entry.key.clone())
                });
                Ok((Command::ListModels, Pending::Models))
            }
            [_, provider, model] => Ok((
                Command::SelectModel {
                    provider: (*provider).into(),
                    model: (*model).into(),
                },
                Pending::Model,
            )),
            _ => Err(format!("Usage: {}", spec.usage)),
        }
    }

    fn proxy_command(&mut self, words: &[&str]) -> Result<(Command, Pending), String> {
        // Configuration opens the window instead of reaching the listener parser.
        if words.len() == 2 && words[1] == "configure" {
            self.settings = Some(crate::settings::Window::default());
            self.settings_section = None;
            self.settings_section_name = None;
            self.settings_tab = Some(crate::settings::api_proxy_tab());
            return Ok((Command::GetSettings, Pending::Settings));
        }
        let action = spore_protocol::api_proxy::parse(&words[1..]).map_err(str::to_string)?;
        Ok((Command::ApiProxy(action), Pending::ApiProxy))
    }

    fn submit_a(
        &mut self,
        spec: &'static CommandSpec,
        words: Vec<&str>,
        trimmed: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        let (command, pending) = match spec.kind {
            CommandKind::Exec => Self::exec_command(spec, trimmed, state)?,
            CommandKind::Btw => {
                // A side question is accepted during a turn: the server starts it
                // as soon as the active turn finishes, because one application
                // owns the context and cannot answer two turns at once.
                let text = trimmed.strip_prefix(spec.name).unwrap_or_default().trim();
                if text.is_empty() {
                    return Err("Enter a message after /btw.".into());
                }
                // Capture the main page this side question was asked from, so
                // its detached answer stays interleaved there as pages grow.
                state.pages.begin_detached();
                self.btw_pending = true;
                (
                    Command::Btw {
                        text: text.into(),
                        session: None,
                    },
                    Pending::Turn,
                )
            }
            CommandKind::Request => Self::request_command(spec, trimmed, state)?,
            CommandKind::New => {
                if words.len() != 1 {
                    return Err(format!("Usage: {}", spec.usage));
                }
                (Command::NewSession, Pending::NewSession)
            }
            CommandKind::Resume => match words.as_slice() {
                [_] => (Command::ListSessions, Pending::Sessions),
                [_, session] => (
                    Command::Resume {
                        session: (*session).into(),
                    },
                    Pending::Resume,
                ),
                _ => return Err(format!("Usage: {}", spec.usage)),
            },
            CommandKind::Thinking => Self::thinking_command(&words, state)?,
            CommandKind::Model => self.model_command(spec, &words)?,
            CommandKind::Login => match words.as_slice() {
                [_] => {
                    self.mode = Mode::Picker(Picker {
                        title: "Log in".into(),
                        selected: 0,
                        kind: PickerKind::LoginCategory,
                        filter: String::new(),
                        searching: false,
                        rail: Rail::default(),
                        focus: RailFocus::Models,
                        usage: None,
                        expanded: false,
                        items: login_category_choices(),
                    });
                    return Ok(None);
                }
                [_, provider] if spore_protocol::providers::is_known(provider) => (
                    Command::Login {
                        provider: (*provider).into(),
                    },
                    Pending::Challenge,
                ),
                _ => return Err(format!("Usage: {}", spec.usage)),
            },
            CommandKind::ApiProxy => self.proxy_command(&words)?,
            CommandKind::Settings => {
                if words.len() != 1 {
                    return Err(format!("Usage: {}", spec.usage));
                }
                self.settings = Some(crate::settings::Window::default());
                self.settings_section = None;
                self.settings_section_name = None;
                self.settings_tab = None;
                (Command::GetSettings, Pending::Settings)
            }
            CommandKind::Storage => match words.as_slice() {
                ["/storage"] => {
                    self.settings = Some(crate::settings::Window::default());
                    self.settings_section = None;
                    self.settings_section_name = Some(crate::settings::STORAGE_SECTION);
                    self.settings_tab = Some(crate::settings::storage_tab());
                    (Command::GetSettings, Pending::Settings)
                }
                ["/storage", "clean"] => (Command::CleanStorage, Pending::Storage),
                _ => return Err(format!("Usage: {}", spec.usage)),
            },
            _ => return self.submit_b(spec, words, trimmed, state),
        };
        self.finish_command(spec, command, pending, state)
    }
    fn attach_path(&mut self, path: &str, state: &mut ClientState) -> Result<(), String> {
        if path.is_empty() {
            let cleared = std::mem::take(&mut self.attachments).len();
            state.command_note(format!("Cleared {cleared} pending attachment(s)."));
            return Ok(());
        }
        if path.len() > 512 || path.contains(['\0', '\n']) {
            return Err("Attachment path is invalid.".into());
        }
        if self.attachments.len() >= MAX_ATTACHMENTS {
            return Err(format!(
                "At most {MAX_ATTACHMENTS} attachments are allowed for one message."
            ));
        }
        if self.attachments.iter().any(|pending| pending == path) {
            state.command_note("Attachment is already pending.");
            return Ok(());
        }
        self.attachments.push(path.into());
        self.composer_insert = Some(format!("[Image {}] ", self.attachments.len()));
        state.command_note(format!(
            "Attachment pending: {path} ({} of {MAX_ATTACHMENTS}).",
            self.attachments.len()
        ));
        Ok(())
    }

    fn submit_b(
        &mut self,
        spec: &'static CommandSpec,
        words: Vec<&str>,
        trimmed: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        if matches!(
            spec.kind,
            CommandKind::Jobs
                | CommandKind::Services
                | CommandKind::Agents
                | CommandKind::Clear
                | CommandKind::Profiling
                | CommandKind::Help
                | CommandKind::Hotkeys
                | CommandKind::Usage
                | CommandKind::Compact
        ) && words.len() != 1
        {
            return Err(format!("Usage: {}", spec.usage));
        }
        let (command, pending) = match spec.kind {
            CommandKind::Jobs => (Command::ListJobs { session: None }, Pending::Jobs),
            CommandKind::Services => (Command::ListJobs { session: None }, Pending::Services),
            CommandKind::Agents => (Command::ListAgents { session: None }, Pending::Agents),
            CommandKind::Clear => {
                self.clear_composer = true;
                return Ok(None);
            }
            CommandKind::Fs => {
                let path = trimmed.strip_prefix(spec.name).unwrap_or_default().trim();
                if path.is_empty() {
                    state.command_note(format!("Usage: {}", spec.usage));
                } else {
                    self.composer_replacement = Some(quote_path(path));
                }
                return Ok(None);
            }
            CommandKind::Attach => {
                let path = trimmed.strip_prefix(spec.name).unwrap_or_default().trim();
                self.attach_path(path, state)?;
                return Ok(None);
            }
            CommandKind::Profiling => {
                let mut profiles = crate::persistence::StateSearch::from_environment()
                    .resolve()
                    .map(|directory| crate::profiling::load(&directory))
                    .unwrap_or_default();
                if let Some(latest) = &self.latest_startup {
                    profiles.retain(|profile| profile != latest);
                    profiles.insert(0, latest.clone());
                }
                self.mode = Mode::Picker(Picker {
                    title: "Startup profiling".into(),
                    items: profiles
                        .into_iter()
                        .take(20)
                        .map(|profile| Choice {
                            label: profile.label(),
                            model: None,
                            action: ChoiceAction::StartupProfile(profile),
                        })
                        .collect(),
                    selected: 0,
                    kind: PickerKind::Profiling,
                    filter: String::new(),
                    searching: false,
                    rail: Rail::default(),
                    focus: RailFocus::Models,
                    usage: None,
                    expanded: false,
                });
                return Ok(None);
            }
            CommandKind::Help => {
                state.help_search = None;
                state.help_match = None;
                state.help_scroll = Some(0);
                return Ok(None);
            }
            CommandKind::Hotkeys => {
                state.command_note(hotkeys());
                return Ok(None);
            }
            CommandKind::Mode => match words.as_slice() {
                [_] => {
                    let mode = state.snapshot["mode"]
                        .as_str()
                        .map(str::to_ascii_uppercase)
                        .unwrap_or_else(|| "unknown".into());
                    state.command_note(format!("Tool mode: {mode}"));
                    return Ok(None);
                }
                [_, "ask"] => (Command::SetMode { mode: "ask".into() }, Pending::Mode),
                [_, "act"] => (Command::SetMode { mode: "act".into() }, Pending::Mode),
                _ => return Err(format!("Usage: {}", spec.usage)),
            },
            CommandKind::ApprovalPolicy => match words.as_slice() {
                [_] | [_, "status"] => (
                    Command::SetApprovalPolicy { mode: None },
                    Pending::ApprovalPolicy,
                ),
                [_, "profile"] => (Command::ApprovalProfile, Pending::ApprovalPolicy),
                [_, mode @ ("off" | "lax" | "strict")] => (
                    Command::SetApprovalPolicy {
                        mode: Some((*mode).into()),
                    },
                    Pending::ApprovalPolicy,
                ),
                _ => return Err(format!("Usage: {}", spec.usage)),
            },
            CommandKind::Sandbox => match words.as_slice() {
                [_] | [_, "status"] => (
                    Command::SetSandbox {
                        backend: None,
                        reset: false,
                    },
                    Pending::Sandbox,
                ),
                [_, _] if state.busy => {
                    return Err(
                        "Cancel or finish the active turn before changing the sandbox backend."
                            .into(),
                    );
                }
                [_, "default"] => (
                    Command::SetSandbox {
                        backend: None,
                        reset: true,
                    },
                    Pending::Sandbox,
                ),
                [_, backend @ ("none" | "bubblewrap" | "docker" | "podman")] => (
                    Command::SetSandbox {
                        backend: Some((*backend).into()),
                        reset: false,
                    },
                    Pending::Sandbox,
                ),
                _ => return Err(format!("Usage: {}", spec.usage)),
            },
            CommandKind::Session => match words.as_slice() {
                [_] => {
                    let summary = session_summary(state);
                    state.command_note(summary);
                    return Ok(None);
                }
                [_, "delete"] => (
                    Command::DeleteSession {
                        session: session_id(state).ok_or("Session is not ready.")?,
                        target: None,
                    },
                    Pending::DeleteSession,
                ),
                [_, "trash"] => (Command::ListSessionTrash, Pending::SessionTrash),
                _ => return Err(format!("Usage: {}", spec.usage)),
            },
            CommandKind::Usage => {
                self.settings = Some(crate::settings::Window::default());
                self.settings_tab = Some(crate::settings::TAB_AUTH);
                self.settings_section = Some("Usage");
                (Command::GetSettings, Pending::Settings)
            }
            CommandKind::Compact => {
                if self.compact_pending.is_some() && state.manual_compaction {
                    return Err("Compaction is in progress.".into());
                }
                self.compact_pending = None;
                state.manual_compaction = true;
                state.manual_compaction_started = Some(std::time::Instant::now());
                state.manual_compaction_stage = None;
                (Command::Compact, Pending::Compact)
            }
            _ => return self.submit_c(spec, words, trimmed, state),
        };
        self.finish_command(spec, command, pending, state)
    }
    fn set_send_mode(
        &mut self,
        spec: &CommandSpec,
        words: &[&str],
        state: &mut ClientState,
    ) -> Result<(), String> {
        match words {
            [_] => {
                return Err(format!(
                    "Add {} after a message, or use {} always to change the send mode.",
                    spec.name, spec.name,
                ));
            }
            [_, "always"] => {}
            _ => return Err(format!("Usage: {}", spec.usage)),
        }
        self.send_mode = if spec.kind == CommandKind::SendQueue {
            state.command_note("Send mode: queue.");
            SendMode::Queue
        } else {
            state.command_note("Send mode: steer (Enter steers the active turn).");
            SendMode::Steer
        };
        Ok(())
    }

    fn submit_accounts(
        &mut self,
        spec: &CommandSpec,
        words: &[&str],
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        let provider = match words {
            [_] => None,
            [_, provider] if spore_protocol::providers::is_known(provider) => {
                Some((*provider).to_owned())
            }
            _ => return Err(format!("Usage: {}", spec.usage)),
        };
        if provider.is_none() {
            self.settings = Some(crate::settings::Window::default());
            self.settings_tab = Some(crate::settings::TAB_AUTH);
            self.settings_section = Some("Providers");
            return Ok(Some(Action {
                command: Command::GetSettings,
                pending: Pending::Settings,
            }));
        }
        self.account_provider = provider.clone();
        self.finish_command(
            spec,
            Command::ListAccounts { provider },
            Pending::Accounts,
            state,
        )
    }

    fn submit_branch(
        &mut self,
        spec: &CommandSpec,
        trimmed: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        if state.pages.detached {
            state.note("Detached pages cannot be branched; open a prompt page first.");
            return Ok(None);
        }
        let Some(session) = session_id(state) else {
            state.note("Session is not ready; no branch was created.");
            return Ok(None);
        };
        let Some(page) = current_page(state) else {
            state.note("No confirmed page is selected; no branch was created.");
            return Ok(None);
        };
        let name = trimmed.strip_prefix(spec.name).unwrap_or_default().trim();
        if !name.is_empty() && !valid_branch_label(name) {
            return Err("Branch name must be 1-80 printable characters without / or \\.".into());
        }
        self.finish_command(
            spec,
            Command::BranchSession {
                session,
                page,
                name: (!name.is_empty()).then(|| name.to_owned()),
            },
            Pending::Branch,
            state,
        )
    }

    fn submit_rewind(
        &mut self,
        spec: &CommandSpec,
        trimmed: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        let Some(session) = session_id(state) else {
            state.note("Session is not ready; no rewind was started.");
            return Ok(None);
        };
        let page = trimmed.strip_prefix(spec.name).unwrap_or_default().trim();
        let (command, pending) = if page.is_empty() {
            (Command::SessionTree { session }, Pending::RewindPicker)
        } else {
            let page = page
                .parse::<u64>()
                .ok()
                .filter(|page| *page > 0)
                .ok_or_else(|| format!("Usage: {}", spec.usage))?;
            (Command::RewindSession { session, page }, Pending::Rewind)
        };
        self.finish_command(spec, command, pending, state)
    }

    fn goal_command(spec: &CommandSpec, words: &[&str]) -> Result<(Command, Pending), String> {
        let result = match words {
            [_] | [_, "status"] => (
                Command::GoalStatus,
                Pending::Goal {
                    set: false,
                    resume: false,
                },
            ),
            [_, "clear"] => (
                Command::GoalClear,
                Pending::Goal {
                    set: false,
                    resume: false,
                },
            ),
            [_, "resume"] => (
                Command::GoalResume,
                Pending::Goal {
                    set: false,
                    resume: true,
                },
            ),
            [_, "pause"] => (
                Command::GoalPause,
                Pending::Goal {
                    set: false,
                    resume: false,
                },
            ),
            [_, "list"] => (Command::GoalList, Pending::GoalList),
            [_, "save", name] => (
                Command::GoalSave {
                    name: (*name).into(),
                },
                Pending::GoalSave,
            ),
            [_, "select"] => (Command::GoalList, Pending::GoalManage),
            [_, "select", name] => (
                Command::GoalSelect {
                    name: (*name).into(),
                },
                Pending::Goal {
                    set: true,
                    resume: false,
                },
            ),
            [_, "update", name, objective @ ..] if !objective.is_empty() => (
                Command::GoalUpdate {
                    name: (*name).into(),
                    objective: objective.join(" "),
                },
                Pending::GoalUpdate,
            ),
            [_, "delete", name] => (
                Command::GoalDelete {
                    name: (*name).into(),
                },
                Pending::GoalDelete,
            ),
            [_, "set", objective @ ..] if !objective.is_empty() => (
                Command::GoalSet {
                    objective: objective.join(" "),
                },
                Pending::Goal {
                    set: true,
                    resume: false,
                },
            ),
            _ => return Err(format!("Usage: {}", spec.usage)),
        };
        Ok(result)
    }

    fn submit_c(
        &mut self,
        spec: &'static CommandSpec,
        words: Vec<&str>,
        trimmed: &str,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        let (command, pending) = match spec.kind {
            CommandKind::Goal => Self::goal_command(spec, &words)?,
            CommandKind::Delegate => match words.as_slice() {
                [_] => (Command::SetDelegation { enabled: None }, Pending::Delegate),
                [_, "on"] => (
                    Command::SetDelegation {
                        enabled: Some(true),
                    },
                    Pending::Delegate,
                ),
                [_, "off"] => (
                    Command::SetDelegation {
                        enabled: Some(false),
                    },
                    Pending::Delegate,
                ),
                [_, "status"] => {
                    let enabled = state.snapshot["delegation"]["enabled"]
                        .as_bool()
                        .unwrap_or(false);
                    state.command_note(if enabled {
                        "Sub-agents: ON"
                    } else {
                        "Sub-agents: OFF"
                    });
                    return Ok(None);
                }
                _ => return Err(format!("Usage: {}", spec.usage)),
            },
            CommandKind::Adhd => match words.as_slice() {
                [_] => {
                    let enabled = state.snapshot["adhd"].as_bool().unwrap_or(false);
                    (Command::SetAdhd { enabled: !enabled }, Pending::State)
                }
                [_, "on"] => (Command::SetAdhd { enabled: true }, Pending::State),
                [_, "off"] => (Command::SetAdhd { enabled: false }, Pending::State),
                [_, "status"] => {
                    state.command_note(if state.snapshot["adhd"].as_bool().unwrap_or(false) {
                        "ADHD ON"
                    } else {
                        "ADHD OFF"
                    });
                    return Ok(None);
                }
                _ => return Err(format!("Usage: {}", spec.usage)),
            },
            CommandKind::SendQueue | CommandKind::SendSteer => {
                return self.set_send_mode(spec, &words, state).map(|()| None);
            }
            CommandKind::Accounts => return self.submit_accounts(spec, &words, state),
            CommandKind::Branch => return self.submit_branch(spec, trimmed, state),
            CommandKind::Rewind => return self.submit_rewind(spec, trimmed, state),
            CommandKind::Tree => {
                if words.len() != 1 {
                    return Err(format!("Usage: {}", spec.usage));
                }
                let Some(session) = session_id(state) else {
                    state.note("Session is not ready; no tree was loaded.");
                    return Ok(None);
                };
                (Command::SessionTree { session }, Pending::Tree)
            }
            CommandKind::Stats => {
                if words.len() != 1 {
                    return Err(format!("Usage: {}", spec.usage));
                }
                (Command::Stats, Pending::Stats)
            }
            // Every other kind is handled by an earlier stage.
            _ => unreachable!("command kind handled by an earlier stage"),
        };
        self.finish_command(spec, command, pending, state)
    }
    /// Hold a branch or rewind for confirmation when it would move work.
    fn finish_command(
        &mut self,
        spec: &CommandSpec,
        command: Command,
        pending: Pending,
        state: &mut ClientState,
    ) -> Result<Option<Action>, String> {
        let action = Action { command, pending };
        let needs_confirmation = matches!(spec.kind, CommandKind::Branch | CommandKind::Rewind)
            && (state.busy || !state.queued.is_empty() || !self.attachments.is_empty());
        if needs_confirmation {
            let mut prompt = String::new();
            if state.busy {
                prompt.push_str(
                    "A turn is active. The server will refuse to branch until it finishes. ",
                );
            }
            if !state.queued.is_empty() {
                prompt.push_str(&format!(
                    "{} queued follow-up(s) will move to the new branch. ",
                    state.queued.len()
                ));
            }
            if !self.attachments.is_empty() {
                prompt.push_str(&format!(
                    "{} pending attachment(s) will be kept. ",
                    self.attachments.len()
                ));
            }
            prompt.push_str("Continue?");
            self.confirmation = Some(Confirmation { prompt, action });
            return Ok(None);
        }
        Ok(Some(action))
    }
    /// Ignore stale replies after a menu has been dismissed.
    pub fn receive(&mut self, message: &Value, state: &mut ClientState) {
        let source = self
            .pending_command
            .as_ref()
            .filter(|(id, _)| message["id"].as_str() == Some(id.as_str()))
            .map(|(_, command)| command.clone());
        if source.is_some() {
            self.pending_command = None;
        }
        let previous = std::mem::replace(&mut state.command_source, source);
        self.receive_inner(message, state);
        state.command_source = previous;
    }

    fn receive_inner(&mut self, message: &Value, state: &mut ClientState) {
        if self.goal_completion_pending.is_some()
            && message["id"].as_str() == self.goal_completion_pending.as_deref()
        {
            self.goal_completion_pending = None;
            if let Some(goals) = message["result"]["goals"].as_array() {
                state.goal_templates = goals.clone();
            }
            return;
        }
        if self.quota_pending.is_some() && message["id"].as_str() == self.quota_pending.as_deref() {
            self.quota_pending = None;
            // Failed or malformed background replies leave the cache untouched.
            if message.get("error").is_none()
                && let Ok(accounts) = serde_json::from_value::<Vec<UsageAccount>>(
                    message["result"]["accounts"].clone(),
                )
            {
                state.remember_quota(&accounts);
                if let Some(window) = self.settings.as_mut() {
                    window.update_usage(&state.usage_accounts);
                }
            }
            return;
        }
        if self
            .compact_pending
            .as_ref()
            .is_some_and(|(id, _)| message["id"].as_str() == Some(id.as_str()))
        {
            let command = self.compact_pending.take().and_then(|(_, command)| command);
            let previous = std::mem::replace(&mut state.command_source, command);
            state.compaction_answered();
            self.receive_compact(message, state, Pending::Compact);
            state.command_source = previous;
            return;
        }
        if message["id"].as_str() != self.pending.as_ref().map(|p| p.0.as_str()) {
            return;
        }
        let Some((_, pending)) = self.pending.take() else {
            return;
        };
        if matches!(pending, Pending::DeletePickedSession) {
            let Some((owner, target, mut picker)) = self.session_deletion.take() else {
                return;
            };
            // The request id and owning session both have to match. A reply
            // from a previous view cannot replace the current picker.
            if state.snapshot["session"] != owner {
                return;
            }
            if message.get("error").is_none() && message["result"]["trashed"] == target {
                picker.items.retain(|choice| {
                    !matches!(&choice.action,
                    ChoiceAction::Send(Command::Resume { session }, _) if session == &target)
                });
                picker.selected = picker
                    .selected
                    .min(picker.visible().len().saturating_sub(1));
                state.note(format!("Session {target} moved to trash for 7 days."));
            } else {
                state.note(
                    message["error"]["message"]
                        .as_str()
                        .unwrap_or("Session deletion was not confirmed."),
                );
            }
            self.mode = Mode::Picker(picker);
            return;
        }
        self.mode = Mode::Chat;
        if matches!(pending, Pending::Model | Pending::AccountSelect)
            && message["result"]["deferred"] == true
        {
            state.command_note(
                "Selection queued for the next interaction. The current turn is unchanged.",
            );
            self.return_picker = None;
            if matches!(pending, Pending::AccountSelect) && self.account_provider.is_some() {
                self.mode =
                    Mode::Picker(self.account_picker(&state.accounts, self.account_focus.as_ref()));
            }
            return;
        }
        if matches!(
            pending,
            Pending::Mode | Pending::Delegate | Pending::ApprovalPolicy | Pending::State
        ) && message["result"]["deferred"] == true
        {
            // The server saved the value. The running turn keeps its own
            // settings, so the footer must not claim the change yet.
            state.command_note("Saved. The change applies when the current turn ends.");
            return;
        }
        self.dispatch(message, state, pending);
    }
    /// Route a reply to the handler of the request it answers.
    fn dispatch(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        match pending {
            Pending::Favorite { .. } => self.receive_favorite(message, state, pending),
            Pending::Page { .. } => self.receive_page(message, state, pending),
            Pending::Settings => self.receive_settings(message, state, pending),
            Pending::AuthUsage => self.receive_auth_usage(message, state, pending),
            Pending::Usage => self.receive_usage(message, state, pending),
            Pending::Compact => self.receive_compact(message, state, pending),
            Pending::Accounts | Pending::AccountSelect | Pending::AccountLogout => {
                self.receive_accounts(message, state, pending)
            }
            Pending::Delegate => self.receive_delegate(message, state, pending),
            Pending::Steer => self.receive_steer(message, state, pending),
            Pending::ApprovalPolicy => self.receive_approval_policy(message, state, pending),
            Pending::Sandbox => self.receive_sandbox(message, state),
            Pending::Thinking => self.receive_thinking(message, state, pending),
            Pending::Mode => self.receive_mode(message, state, pending),
            Pending::Tree | Pending::RewindPicker => self.receive_tree(message, state, pending),
            Pending::Jobs | Pending::Services | Pending::Agents => {
                self.receive_operations(message, state, pending)
            }
            Pending::JobOutput => self.receive_job_output(message, state, pending),
            Pending::JobCancel => self.receive_job_cancel(message, state),
            Pending::AgentDetail => self.receive_agent_detail(message, state, pending),
            _ => self.receive_result(message, state, pending),
        }
    }
    fn receive_favorite(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        let Pending::Favorite {
            prompt_id,
            favorite,
        } = pending
        else {
            return;
        };
        state.pages.favorite_pending = false;
        let expected = self.favorite_session.take();
        if let Some(error) = message.get("error") {
            state.note(error["message"].as_str().unwrap_or("Favorite save failed"));
            return;
        }
        let value = &message["result"];
        if expected.as_deref() != value["session_id"].as_str()
            || value["session_id"] != state.snapshot["session"]
        {
            return;
        }
        match serde_json::from_value::<spore_protocol::Page>(value["page"].clone()) {
            Ok(page) if page.prompt_id == prompt_id && page.favorite == favorite => {
                if state.pages.prompt_id == Some(prompt_id) {
                    state.pages.favorite = favorite;
                }
                if state.snapshot["page"]["prompt_id"] == prompt_id {
                    state.snapshot["page"]["favorite"] = serde_json::json!(favorite);
                }
                state.note(if favorite {
                    "Favorite saved."
                } else {
                    "Favorite removed."
                });
            }
            _ => state.note("Invalid favorite confirmation; saved state is unknown."),
        }
    }
    fn receive_page(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if let Pending::Page {
            latest, submission, ..
        } = pending
        {
            let session = self.page_session.take();
            if submission != state.submissions {
                // The page was requested before a later submission. That turn
                // owns the transcript now and its live entries are newer than
                // this page, so applying it would freeze the view until yet
                // another page load.
                state.pages.top_pending = false;
                return;
            }
            if message.get("error").is_some() {
                state.pages.top_pending = false;
                state.note(
                    message["error"]["message"]
                        .as_str()
                        .unwrap_or("History request failed"),
                );
            } else {
                if let Err(error) = state.load_page(&message["result"], latest, session) {
                    state.note(error);
                    return;
                }
                // Shell output from the live transcript joins the page it was
                // run on once that page is read back.
                state.attach_live_execs();
                state.attach_live_commands();
                if let Some(notice) = message["result"]["notice"].as_str() {
                    state.note(notice);
                }
            }
        }
    }
    fn receive_settings(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if matches!(pending, Pending::Settings) {
            if message.get("error").is_none()
                && serde_json::from_value::<spore_protocol::settings::Snapshot>(
                    message["result"].clone(),
                )
                .is_ok()
            {
                state.preferences.read(&message["result"]);
            }
            if let Some(window) = &mut self.settings {
                let applied = window.saving;
                window.saving = false;
                if let Some(error) = message.get("error") {
                    self.settings_error(applied, error);
                } else {
                    self.settings_snapshot(message, applied);
                }
            }
        }
    }
    /// Show a settings error, retrying a save rejected for a stale revision.
    fn settings_error(&mut self, applied: bool, error: &Value) {
        let Some(window) = self.settings.as_mut() else {
            return;
        };
        let reason = error["message"]
            .as_str()
            .unwrap_or("Settings request failed");
        // The server rejects a save whose revision moved. Refresh the snapshot
        // and save again instead of asking for a restart.
        if applied && !self.settings_retried && reason.contains("reload before applying") {
            self.settings_retried = true;
            self.settings_retry = SettingsRetry::Reload;
            window.message = "Settings changed on the server. Reloading and saving again.".into();
        } else {
            window.message = reason.into();
        }
    }
    /// Load a settings snapshot, keeping drafts when this was a read.
    fn settings_snapshot(&mut self, message: &Value, applied: bool) {
        let Ok(snapshot) = serde_json::from_value(message["result"].clone()) else {
            if let Some(window) = self.settings.as_mut() {
                window.message = "Invalid settings snapshot".into();
            }
            return;
        };
        let Some(window) = self.settings.as_mut() else {
            return;
        };
        let drafts = if applied {
            None
        } else {
            Some(std::mem::take(&mut window.drafts))
        };
        window.load(snapshot);
        if let Some(drafts) = drafts {
            window.drafts = drafts;
        }
        if let Some(tab) = self.settings_tab.take() {
            window.open_group(tab);
        }
        if let Some(section) = self.settings_section.take() {
            window.select_section(section);
        }
        if let Some(section) = self.settings_section_name.take() {
            window.select_section(section);
        }
        if applied {
            self.settings_retried = false;
            // The server defers a save made while a turn owns the agent; its
            // message says when the values apply.
            window.message = message["result"]["message"]
                .as_str()
                .map(sanitize)
                .unwrap_or_else(|| {
                    "Saved. Startup defaults apply when the server restarts; interface changes apply now.".into()
                });
        }
    }
    fn receive_auth_usage(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if matches!(pending, Pending::AuthUsage)
            && let Some(window) = self.settings.as_mut()
        {
            // A failed response must not restart the automatic request on
            // every event-loop iteration. Success clears this in set_usage.
            // The user can retry with r, or invalidate changed accounts.
            window.usage_requested = true;
            if let Some(error) = message.get("error") {
                window.message = sanitize(
                    error["message"]
                        .as_str()
                        .unwrap_or("Could not load account quotas"),
                );
            } else if let Some(accounts) = message["result"].get("accounts") {
                match serde_json::from_value::<Vec<spore_protocol::UsageAccount>>(accounts.clone())
                {
                    Ok(accounts) => {
                        // Keep the active windows so the status line can show
                        // them next to the route that spends them.
                        state.remember_quota(&accounts);
                        window.set_usage(state.usage_accounts.clone());
                        window.message.clear();
                    }
                    Err(_) => window.message = "Account quota response is invalid".into(),
                }
            } else {
                window.message = "Account quota response is invalid".into();
            }
        }
    }
    fn receive_usage(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if matches!(pending, Pending::Usage) {
            if let Some(error) = message.get("error") {
                state.note(error["message"].as_str().unwrap_or("Usage request failed"));
                return;
            }
            let accounts = match serde_json::from_value::<Vec<UsageAccount>>(
                message["result"]["accounts"].clone(),
            ) {
                Ok(accounts) => accounts,
                Err(_) => {
                    state.note("Invalid usage response.");
                    return;
                }
            };
            state.remember_quota(&accounts);
            let accounts = state.usage_accounts.clone();
            self.mode = Mode::Picker(Picker {
                title: "Usage".into(),
                items: Vec::new(),
                selected: 0,
                kind: PickerKind::Usage,
                filter: String::new(),
                searching: false,
                rail: Rail::default(),
                focus: RailFocus::Models,
                usage: Some(UsagePanel::from_accounts(&accounts)),
                expanded: false,
            });
        }
    }
    fn receive_compact(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if matches!(pending, Pending::Compact) {
            if let Some(error) = message.get("error") {
                state.note(
                    error["message"]
                        .as_str()
                        .unwrap_or("Compaction request failed"),
                );
                return;
            }
            let result = &message["result"];
            if result["accepted"] == true {
                state.command_note("Compaction started.");
            } else if result["compacted"] == true && result["projected"] == true {
                state.command_note("Context compacted.");
            } else if result["compacted"] == true {
                state.command_note(format!(
                    "Context compacted through page {}.",
                    result["through"].as_u64().unwrap_or(0)
                ));
            } else {
                state.command_note("Nothing to compact: no older interaction.");
            }
        }
    }
    fn account_selected(
        &mut self,
        value: &Value,
        accounts: &[AccountSummary],
        state: &mut ClientState,
    ) {
        let provider = value["selected"]["provider"].as_str().unwrap_or_default();
        let account_id = value["selected"]["account_id"].as_str();
        let label = accounts
            .iter()
            .find(|account| {
                account.provider == provider
                    && account_id.is_some_and(|id| account.account_id == id)
            })
            .map(account_label);
        state.command_note(match label {
            Some(label) => format!("Active account switched: {provider} · {label}"),
            None => format!("Active account switched: {provider}"),
        });
        self.account_focus = None;
        self.mode = if self.account_provider.is_some() {
            Mode::Picker(self.account_picker(accounts, None))
        } else {
            Mode::Chat
        };
    }

    fn receive_accounts(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if !matches!(
            pending,
            Pending::Accounts | Pending::AccountSelect | Pending::AccountLogout
        ) {
            return;
        }
        let parsed = message["result"]["accounts"].as_array().and_then(|_| {
            serde_json::from_value::<Vec<AccountSummary>>(message["result"]["accounts"].clone())
                .ok()
        });
        let accounts = match pending {
            Pending::AccountLogout | Pending::AccountSelect => (!state.accounts.is_empty())
                .then(|| state.accounts.clone())
                .or(parsed),
            _ => parsed.or_else(|| (!state.accounts.is_empty()).then(|| state.accounts.clone())),
        }
        .unwrap_or_default();
        if let Some(error) = message.get("error") {
            state.note(
                error["message"]
                    .as_str()
                    .unwrap_or("Account request failed"),
            );
            if accounts.is_empty() && self.account_provider.is_none() {
                self.mode = Mode::Chat;
            } else {
                self.mode =
                    Mode::Picker(self.account_picker(&accounts, self.account_focus.as_ref()));
            }
            return;
        }
        if matches!(pending, Pending::AccountSelect) {
            self.account_selected(&message["result"], &accounts, state);
            return;
        }
        if matches!(pending, Pending::AccountLogout)
            && let Some((provider, account_id)) = self.account_focus.as_ref()
        {
            let label = accounts
                .iter()
                .find(|account| account.provider == *provider && account.account_id == *account_id)
                .map(account_label);
            state.command_note(match label {
                Some(label) => format!("Logged out: {provider} · {label}"),
                None => format!("Logged out: {provider}"),
            });
        }
        if accounts.is_empty() && self.account_provider.is_none() {
            self.mode = Mode::Chat;
            state.note("No accounts available.");
            return;
        }
        self.mode = Mode::Picker(self.account_picker(&accounts, self.account_focus.as_ref()));
    }
    fn receive_delegate(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if matches!(pending, Pending::Delegate) {
            if let Some(error) = message.get("error") {
                state.note(
                    error["message"]
                        .as_str()
                        .unwrap_or("Delegation change failed"),
                );
                return;
            }
            let enabled = message["result"]["enabled"].as_bool().unwrap_or(false);
            state.snapshot["delegation"]["enabled"] = serde_json::json!(enabled);
            state.command_note(if enabled {
                "Sub-agents: ON"
            } else {
                "Sub-agents: OFF"
            });
        }
    }
    fn receive_steer(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if matches!(pending, Pending::Steer) {
            if let Some(error) = message.get("error") {
                state.note(
                    error["message"]
                        .as_str()
                        .unwrap_or("Steering request failed"),
                );
                return;
            }
            let applied = message["result"]["applied"].as_bool().unwrap_or(false);
            let queued = message["result"]["queued"].as_bool().unwrap_or(false);
            state.command_note(if applied {
                "Steering applied."
            } else if queued {
                "Steering queued for the current turn."
            } else {
                "Steering request accepted."
            });
        }
    }
    /// Report the running backend, the stored choice, and the configured
    /// default. The running backend keeps its environment, so the stored
    /// choice binds the next session or resume.
    fn receive_sandbox(&mut self, message: &Value, state: &mut ClientState) {
        if let Some(error) = message.get("error") {
            state.note(
                error["message"]
                    .as_str()
                    .unwrap_or("Sandbox backend change failed"),
            );
            return;
        }
        let value = &message["result"];
        let running = value["backend"].as_str().unwrap_or("unknown");
        let next = value["next"].as_str().unwrap_or(running);
        let configured = value["configured"].as_str().unwrap_or("unknown");
        if value["applied"] == true {
            // The environment was rebuilt, so the transcript is reloaded from
            // the journal and the footer takes the new isolation value.
            self.history_requested = false;
            state.command_note(format!(
                "Sandbox backend: {running}. Configured default: {configured}."
            ));
            return;
        }
        let text = if running == next {
            format!("Sandbox backend: {running}. Configured default: {configured}.")
        } else {
            format!(
                "Sandbox backend: {running}. Stored choice: {next}. Configured default: {configured}. The running backend could not be replaced; retry with /sandbox {next}."
            )
        };
        state.command_note(text);
    }
    fn receive_approval_policy(
        &mut self,
        message: &Value,
        state: &mut ClientState,
        pending: Pending,
    ) {
        if matches!(pending, Pending::ApprovalPolicy) {
            if let Some(error) = message.get("error") {
                state.note(
                    error["message"]
                        .as_str()
                        .unwrap_or("Approval policy change failed"),
                );
                return;
            }
            if let Some(entries) = message["result"]["entries"].as_array() {
                let path = message["result"]["path"].as_str().unwrap_or("");
                state.command_note(profile_note(entries, path));
                return;
            }
            let policy = message["result"]["approval_policy"]
                .as_str()
                .unwrap_or("lax");
            state.snapshot["approval_policy"] = serde_json::json!(policy);
            state.command_note(format!("Approval policy: {policy}."));
        }
    }
    fn receive_thinking(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if matches!(pending, Pending::Thinking) {
            if let Some(error) = message.get("error") {
                state.note(
                    error["message"]
                        .as_str()
                        .unwrap_or("Thinking level change failed"),
                );
            } else {
                state.snapshot["reasoning_effort"] = message["result"]["reasoning_effort"].clone();
                let level = state.snapshot["reasoning_effort"]
                    .as_str()
                    .unwrap_or("default");
                state.command_note(format!("Thinking level: {level}."));
            }
        }
    }
    fn receive_mode(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if matches!(pending, Pending::Mode) {
            if let Some(error) = message.get("error") {
                state.note(
                    error["message"]
                        .as_str()
                        .unwrap_or("Tool mode change failed"),
                );
                return;
            }
            let mode = message["result"]["mode"]
                .as_str()
                .unwrap_or("ask")
                .to_ascii_uppercase();
            state.snapshot["mode"] = serde_json::json!(mode.to_ascii_lowercase());
            state.command_note(format!("Tool mode: {mode}."));
        }
    }
    fn receive_tree(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if matches!(pending, Pending::Tree | Pending::RewindPicker) {
            if let Some(error) = message.get("error") {
                state.note(
                    error["message"]
                        .as_str()
                        .unwrap_or("Session tree request failed"),
                );
                return;
            }
            let view = tree_picker(
                &message["result"],
                if matches!(pending, Pending::RewindPicker) {
                    TreeRows::Pages
                } else {
                    TreeRows::Both
                },
            );
            if view.items.is_empty() {
                state.note("No session pages are available.");
                return;
            }
            self.mode = Mode::Picker(view);
        }
    }
    fn receive_operations(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if matches!(pending, Pending::Jobs | Pending::Services | Pending::Agents) {
            if let Some(error) = message.get("error") {
                state.note(
                    error["message"]
                        .as_str()
                        .unwrap_or("Operations request failed"),
                );
                return;
            }
            let kind = match pending {
                Pending::Jobs => OpsKind::Jobs,
                Pending::Services => OpsKind::Services,
                _ => OpsKind::Agents,
            };
            let Some(rows) = parse_ops_rows(&message["result"], kind) else {
                state.note(format!("Invalid {} response.", kind.title().to_lowercase()));
                return;
            };
            let session = session_id(state);
            self.rebuild_ops(kind, rows, session);
        }
    }
    /// Report a user-requested job cancellation. The job completion carries
    /// the instruction that the agent must not retry the work.
    fn receive_job_cancel(&mut self, message: &Value, state: &mut ClientState) {
        if let Some(error) = message.get("error") {
            state.note(
                error["message"]
                    .as_str()
                    .unwrap_or("Job cancel request failed"),
            );
            return;
        }
        let id = message["result"]["job"]["id"].as_str().unwrap_or("job");
        state.note(format!(
            "Job {id} cancel requested by the user. It must not retry on its own."
        ));
    }
    fn receive_job_output(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if !matches!(pending, Pending::JobOutput) {
            return;
        }
        if let Some(error) = message.get("error") {
            state.note(
                error["message"]
                    .as_str()
                    .unwrap_or("Job output request failed"),
            );
            return;
        }
        let value = &message["result"];
        // A refresh of the open view keeps its jobs panel and scroll.
        let refreshed = self.agent_view.take().filter(|view| view.job);
        let (panel, row) = match refreshed {
            Some(view) => (
                view.back,
                Some((view.summary, view.scroll, view.follow, view.bottom)),
            ),
            None => (self.ops_panel.take(), None),
        };
        let selected = match (&row, &panel) {
            (Some((summary, ..)), _) => Some(JobEntry {
                session_id: summary.session_id.clone(),
                id: summary.id.clone(),
                kind: spore_protocol::JobKind::Job,
                status: JobStatus::Running,
                exit_code: None,
                command: summary.task.clone(),
                started_at: summary.started_at,
                finished_at: summary.finished_at,
            }),
            (None, Some(panel)) => panel.selected_row().and_then(|row| match row {
                OpsRow::Job(job) => Some(job.clone()),
                OpsRow::Agent(_) => None,
            }),
            (None, None) => None,
        };
        let Some(mut job) = selected else {
            self.ops_panel = panel;
            return;
        };
        // The server's summary is newer than the list row.
        if let Ok(fresh) = serde_json::from_value::<JobStatus>(value["job"]["status"].clone()) {
            job.status = fresh;
        }
        if let Some(finished) = value["job"]["finished_at"].as_u64() {
            job.finished_at = finished;
        }
        let (scroll, follow, bottom) = row
            .map(|(_, scroll, follow, bottom)| (scroll, follow, bottom))
            .unwrap_or((0, true, std::cell::Cell::new(0)));
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let running = job.status == JobStatus::Running;
        let (stdout, stderr) = (
            text(&value["output"]["stdout"]),
            text(&value["output"]["stderr"]),
        );
        let mut output = stdout;
        if running && output.is_empty() {
            output = "Running. No output yet.".into();
        } else if output.is_empty() && stderr.is_empty() && value["error"].is_null() {
            output = "(no output)".into();
        }
        let error = [stderr, text(&value["error"])]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        self.ops_hits.borrow_mut().clear();
        self.agent_view = Some(AgentView {
            summary: AgentSummary {
                session_id: job.session_id,
                id: job.id,
                task: job.command,
                status: format!("{:?}", job.status).to_lowercase(),
                started_at: job.started_at,
                finished_at: job.finished_at,
                output,
                output_truncated: value["output"]["truncated"].as_bool() == Some(true),
                error: (!error.is_empty()).then_some(error),
            },
            transcript: Vec::new(),
            scroll,
            job: true,
            back: panel,
            follow: running && follow,
            bottom,
        });
        self.job_refresh_at = running.then(|| Instant::now() + std::time::Duration::from_secs(1));
    }
    fn receive_agent_detail(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if matches!(pending, Pending::AgentDetail) {
            if let Some(error) = message.get("error") {
                state.note(
                    error["message"]
                        .as_str()
                        .unwrap_or("Agent detail request failed"),
                );
                return;
            }
            let value = &message["result"];
            let Ok(summary) = serde_json::from_value::<AgentSummary>(value["agent"].clone()) else {
                state.note("Invalid agent detail response.");
                return;
            };
            let transcript =
                serde_json::from_value::<Vec<AgentMessage>>(value["transcript"].clone())
                    .unwrap_or_default();
            self.close_ops();
            self.agent_view = Some(AgentView {
                summary,
                transcript,
                scroll: 0,
                job: false,
                back: None,
                follow: false,
                bottom: std::cell::Cell::new(0),
            });
        }
    }
    fn result_failed(&mut self, state: &mut ClientState, pending: Pending, message: &Value) {
        if matches!(
            pending,
            Pending::Goal { .. }
                | Pending::GoalList
                | Pending::GoalManage
                | Pending::GoalEdit
                | Pending::GoalSave
                | Pending::GoalUpdate
                | Pending::GoalDelete
        ) {
            let reason = message["error"]["message"]
                .as_str()
                .filter(|text| !text.is_empty())
                .unwrap_or("Goal request failed.");
            state.command_block(reason);
        }
        if self.btw_pending && matches!(pending, Pending::Turn) {
            // No side page was written, so its origin must not attach to a
            // later answer.
            self.btw_pending = false;
            state.pages.clear_pending_detached();
        }
        if matches!(pending, Pending::Login | Pending::Challenge) {
            self.restore_account_picker();
        }
        if matches!(pending, Pending::Login) {
            self.login_attempt = None;
        }
        if matches!(pending, Pending::State | Pending::Turn)
            && state.busy
            && state.active_turn.is_none()
        {
            // Only a failed turn the client alone owns ends the busy state.
            // A rejected side request must not mark a running main turn done.
            state.busy = false;
            state.status = "Ready".into();
        }
        self.return_picker = None;
    }

    fn receive_turn_identity(&mut self, value: &Value, state: &mut ClientState, pending: Pending) {
        let detached = value["detached"].as_bool() == Some(true);
        if detached && let Some(session) = value["session"].as_str().filter(|s| !s.is_empty()) {
            // The side answer lands in the session its own agent writes, so the
            // reader can page into it without the primary session ever owning it.
            self.btw_pending = false;
            state.pages.detach(session);
            state.save_detached_pages();
        } else if self.btw_pending && matches!(pending, Pending::Turn) {
            // The turn completed without a detached page, so the origin captured
            // for it is stale.
            self.btw_pending = false;
            state.pages.clear_pending_detached();
        }
        if detached
            && value["session"]
                .as_str()
                .is_some_and(|session| !session.is_empty())
            && let Some(turn_id) = value["turn_id"].as_str().filter(|t| !t.is_empty())
        {
            // A detached continuation is rejected at the composer until this
            // turn finishes, even while its page stays on screen.
            state.detached_turn = Some(turn_id.to_owned());
            if let Some(session) = value["session"].as_str() {
                state.pages.begin_stream(session, turn_id);
            }
        }
        if let Some(turn_id) = value["turn_id"].as_str()
            && !turn_id.is_empty()
            && state.active_turn.is_none()
        {
            // A detached side turn never takes over the turn the composer
            // reports; only an idle client adopts the accepted turn id.
            state.active_turn = Some(turn_id.to_owned());
        } else if detached
            && let Some(turn_id) = value["turn_id"].as_str().filter(|t| !t.is_empty())
        {
            // A primary turn is already streaming. Keep the side turn out of this
            // view; the side answer is read from its own page instead.
            state.side_turn = Some(turn_id.to_owned());
        }
    }

    /// Handle the reply of a request that has no dedicated handler.
    fn receive_result(&mut self, message: &Value, state: &mut ClientState, pending: Pending) {
        if message.get("error").is_some() {
            if matches!(pending, Pending::Turn)
                && let Some((text, attachments)) = self.submitted_prompt.take()
            {
                self.pending_composer = Some(text);
                if self.attachments.is_empty() {
                    self.attachments = attachments;
                }
            }
            self.result_failed(state, pending, message);
            return;
        }
        if matches!(pending, Pending::Turn) {
            self.submitted_prompt = None;
        }
        let value = &message["result"];
        self.receive_turn_identity(value, state, pending);
        let show_result = matches!(pending, Pending::Login | Pending::Model);
        match pending {
            Pending::State
            | Pending::Exec
            | Pending::Turn
            | Pending::Settings
            | Pending::Page { .. }
            | Pending::Favorite { .. }
            | Pending::Accounts
            | Pending::AccountSelect
            | Pending::AccountLogout
            | Pending::Usage
            | Pending::AuthUsage
            | Pending::QuotaRefresh
            | Pending::GoalCompletions
            | Pending::Compact
            | Pending::Delegate
            | Pending::Steer
            | Pending::Mode
            | Pending::Thinking
            | Pending::ApprovalPolicy
            | Pending::Sandbox
            | Pending::Tree
            | Pending::RewindPicker
            | Pending::Jobs
            | Pending::Services
            | Pending::Agents
            | Pending::JobOutput
            | Pending::JobCancel
            | Pending::AgentDetail => {}
            Pending::Stats => {
                let report = stats_report(value);
                state.local_block("command", report.clone());
                // The transcript can sit on an older page, so the report also
                // opens in the scrollable overlay. `local_block` clears the
                // overlay scroll, so open it after the block.
                state.overlay_text = Some(report);
                state.help_scroll = Some(0);
                state.note(stats_summary(value));
            }
            Pending::Storage => report_storage(state, value),
            Pending::ApiProxy => {
                if state.proxy_polling {
                    state.proxy_polling = false;
                    if state.proxy_status.is_some() {
                        state.proxy_status = Some(value.clone());
                    }
                } else {
                    state.proxy_status = Some(value.clone());
                    state.proxy_scroll = 0;
                    let enabled = value["enabled"].as_bool().unwrap_or(false);
                    let port = value["port"].as_u64().unwrap_or(0);
                    state.command_note(if enabled {
                        format!("API proxy running on 127.0.0.1:{port}. Esc closes status.")
                    } else {
                        "API proxy stopped. Esc closes status.".into()
                    });
                }
            }
            Pending::Goal { set, resume } => {
                self.receive_goal(state, value, set);
                if resume && value["status"] == "active" {
                    state.goal_resume_page = true;
                }
            }
            Pending::GoalSync => {
                state.goal = value["status"].is_string().then(|| value.clone());
            }
            Pending::GoalList => {
                let goals = value["goals"].as_array().cloned().unwrap_or_default();
                state.goal_templates = goals.clone();
                let names = goals
                    .iter()
                    .filter_map(|goal| goal["name"].as_str())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
                    .join(", ");
                state.command_note(if names.is_empty() {
                    "No goal templates.".into()
                } else {
                    format!("Goal templates: {names}")
                });
            }
            Pending::GoalManage => {
                let goals = value["goals"].as_array().cloned().unwrap_or_default();
                state.goal_templates = goals.clone();
                self.open_goal_picker(&goals);
            }
            Pending::GoalEdit => {
                let name = self.goal_edit_name.take();
                let goal = name.as_deref().and_then(|name| {
                    value["goals"]
                        .as_array()?
                        .iter()
                        .find(|goal| goal["name"].as_str() == Some(name))
                });
                match (name, goal.and_then(|goal| goal["objective"].as_str())) {
                    (Some(name), Some(objective)) => {
                        self.mode = Mode::Chat;
                        self.pending_composer = Some(format!("/goal update {name} {objective}"));
                        state.command_note(
                            "Edit the objective text, then press Enter to save the template.",
                        );
                    }
                    _ => state.command_note("No editable goal template with this name exists."),
                }
            }
            Pending::GoalSave => {
                self.goal_completion_requested = false;
                let name = value["name"].as_str().unwrap_or("goal");
                state.command_note(format!("Goal template saved: {name}"));
            }
            Pending::GoalUpdate => {
                self.goal_completion_requested = false;
                let name = value["name"].as_str().unwrap_or("goal");
                state.command_note(format!("Goal template updated: {name}"));
            }
            Pending::GoalDelete => {
                self.goal_completion_requested = false;
                let name = value["deleted"].as_str().unwrap_or("goal");
                state.command_note(format!("Goal template deleted: {name}"));
            }
            Pending::Permissions => self.receive_permissions(value, state),
            Pending::PermissionList => {
                let payload = value["permissions"].clone();
                let mut menu = permissions::State::from_result(&payload);
                menu.message = None;
                if let Some(list) = self.permission_start.take() {
                    menu.set_tab(
                        permissions::List::ALL[list.min(permissions::List::ALL.len() - 1)],
                    );
                }
                self.permissions = Some(menu);
                self.open_permissions(state);
            }
            Pending::Branch | Pending::Rewind => {
                self.history_requested = false;
                let branch = &value["branch"];
                let label = branch["label"]
                    .as_str()
                    .filter(|label| !label.is_empty())
                    .map(|label| format!(" · {label}"))
                    .unwrap_or_default();
                state.command_note(format!(
                    "{}: {} · page {}{label}",
                    if matches!(pending, Pending::Rewind) {
                        "Rewound"
                    } else {
                        "Branched"
                    },
                    value["session"].as_str().unwrap_or(""),
                    branch["page"].as_u64().unwrap_or(0),
                ));
            }
            Pending::RestoreSession => {
                state.command_note(format!(
                    "Restored session {} to /resume.",
                    value["restored"].as_str().unwrap_or("")
                ));
            }
            Pending::NewSession | Pending::Resume | Pending::DeleteSession => {
                self.history_requested = false;
                state.notes.clear();
                let label = match pending {
                    Pending::NewSession => "New session",
                    Pending::DeleteSession => "Session moved to trash for 7 days. New session",
                    _ => "Resumed session",
                };
                state.command_note(format!(
                    "{label}: {}",
                    value["session"].as_str().unwrap_or("")
                ));
            }
            // Picker deletion replies are handled before the mode is reset.
            Pending::DeletePickedSession => {}
            Pending::Model => {
                let provider = value["provider"].as_str();
                let model = value["model"].as_str();
                let route = route_label(provider, model);
                // The reply is the applied route as a full snapshot, and
                // `ClientState::handle` applies it right after this. Writing
                // `provider` and `model` here by hand left `route_role` behind,
                // so the footer could name a route that was not serving.
                if value.get("deferred").is_some() {
                    state.command_note(format!("Model selection queued: {route}"));
                } else {
                    state.command_note(format!("Primary model: {route}"));
                }
            }
            Pending::Login => {
                self.login_attempt = None;
                self.restore_account_picker();
                // The manager reopens with every provider, so the new row shows
                // beside the others instead of alone in a provider view.
                self.account_provider = None;
                state.command_note(
                    value["message"]
                        .as_str()
                        .unwrap_or("Signed in. Use /model to select a route."),
                );
            }
            Pending::Challenge => self.receive_challenge(message, state, value),
            Pending::Sessions | Pending::SessionTrash | Pending::Models => {
                self.receive_menu(state, value, pending)
            }
        }
        if show_result
            && let Some(window) = &mut self.settings
            && let Some(note) = &state.command_note
        {
            window.message = note.clone();
        }
    }
    fn receive_goal(&mut self, state: &mut ClientState, value: &Value, set: bool) {
        if value.get("cleared").and_then(Value::as_bool) == Some(true) {
            state.goal = None;
            state.command_note("Goal cleared.");
            return;
        }
        if value.is_null() {
            state.goal = None;
            state.command_note("No goal is recorded.");
            return;
        }
        let Some(status) = value["status"].as_str() else {
            state.command_note("Invalid goal response.");
            return;
        };
        let objective = value["objective"].as_str().unwrap_or("");
        state.goal = Some(value.clone());
        let note = goal_result_note(value).unwrap_or_else(|| "Invalid goal response.".into());
        state.command_block(note);
        if set && status == "active" {
            self.deferred_prompt = Some(format!(
                "{objective}\n\n<goal-controller>\nContinue working autonomously until the objective is complete or a real blocker prevents progress. Do not ask for confirmation between steps. Context-window pressure, a large scope, and unfinished coverage are not blockers. Save progress, evidence, and the next step in a durable checkpoint. The host compacts context automatically and continues active goals across turns. No model-callable compaction tool is required. If a turn must end with work pending, emit neither terminal marker. The host will start the next turn. Resume from the checkpoint after compaction. Do not confuse the context window with the cumulative goal token budget. Preserve goal budgets and security controls. Report an actual compaction failure with its observed error, not a predicted lack of context. A blocked subtask does not block independent work. Record its blocker and continue other authorized steps. Emit GOAL_BLOCKED only when no further authorized progress is possible. If the user asks to stop, pause, or finish this iteration and then stop, honor the request. Answer the message and save a checkpoint. End with `GOAL_PAUSED: <reason>` on the final line. Do not pause for quoted examples or requests to continue. When the objective is complete, end your final response with exactly `GOAL_COMPLETE: <durable output>`.  Use `GOAL_BLOCKED: <short reason>` only for an observed blocker that prevents further authorized progress, such as missing access, approval, credentials, hardware, or a user-only decision.\n</goal-controller>"
            ));
        }
    }
    /// Validate a login challenge and open the matching login mode.
    fn receive_challenge(&mut self, message: &Value, state: &mut ClientState, value: &Value) {
        let Some(provider) = value["provider"]
            .as_str()
            .filter(|provider| spore_protocol::providers::is_known(provider))
        else {
            state.note("Invalid login provider.");
            return;
        };
        let (url, user_code, expires_in) = match challenge_target(value) {
            Ok(target) => target,
            Err(reason) => {
                state.note(reason);
                return;
            }
        };
        self.login_attempt = message["id"]
            .as_str()
            .filter(|_| url.is_some() || user_code.is_some())
            .map(str::to_owned);
        if let Some(notice) = value["notice"].as_str() {
            state.note(notice);
        }
        if matches!(provider, "commandcode" | "commandcode-sub") {
            self.open_login_url = url.clone();
        }
        self.mode = Mode::Login {
            provider: provider.into(),
            url,
            automatic: value["method"] == "compatible_endpoint"
                || value["automatic"].as_bool().unwrap_or(false),
            user_code,
            expires_in,
        };
    }
    /// Build the session or model picker from a menu reply.
    fn receive_menu(&mut self, state: &mut ClientState, value: &Value, pending: Pending) {
        let trash = matches!(pending, Pending::SessionTrash);
        let sessions = matches!(pending, Pending::Sessions | Pending::SessionTrash);
        let Some(values) = value[if sessions { "sessions" } else { "models" }].as_array() else {
            state.note("Invalid menu response.");
            return;
        };
        let mut items: Vec<_> = values
            .iter()
            .take(if sessions { 128 } else { 2048 })
            .filter_map(|item| menu_choice(item, sessions, state))
            .collect();
        if items.is_empty() {
            state.note("No entries available.");
            return;
        }
        let focus = if sessions {
            None
        } else {
            self.model_focus.take()
        };
        let mut selected = if sessions {
            values
                .iter()
                .take(items.len())
                .position(|v| v["current"] != true)
                .unwrap_or(0)
        } else {
            model_selection(&items, value, focus.as_ref())
        };
        // The proxy route can follow whatever the session runs, which no model
        // row represents.
        let following =
            !sessions && self.default_model_key.as_deref() == Some("api_proxy.provider_model");
        if following {
            selected += 1;
            items.insert(
                0,
                Choice {
                    label: "current (follow the session model)".into(),
                    model: None,
                    action: ChoiceAction::DefaultModel(
                        "api_proxy.provider_model".into(),
                        Value::String("current".into()),
                    ),
                },
            );
        }
        self.return_picker = None;
        self.mode = Mode::Picker(Picker {
            title: if trash {
                "Session trash · select to restore · kept for 7 days"
            } else if sessions {
                "Resume session · X trash (confirmation required)"
            } else {
                "Select model · API routes use API billing"
            }
            .into(),
            items,
            selected,
            kind: if sessions {
                PickerKind::Sessions
            } else {
                PickerKind::Models
            },
            filter: String::new(),
            searching: false,
            rail: Rail::default(),
            focus: RailFocus::Models,
            usage: None,
            expanded: false,
        });
    }
    /// Public instructions only; never include entered codes or API keys.
    pub fn instructions(&self) -> Vec<String> {
        if let Some(confirmation) = &self.confirmation {
            return vec![
                confirmation.prompt.clone(),
                "Enter/y confirms · Esc/n keeps the current session".into(),
            ];
        }
        match &self.mode {
            Mode::Chat => vec![],
            Mode::Waiting(message) => vec![message.clone()],
            Mode::ModelInput { provider } => vec![format!("Add model · Provider: {provider} · enter Model ID below"),"Enter saves this pair. Select the saved model to use it. Esc goes back.".into()],
            Mode::Picker(p) => std::iter::once(p.title.clone())
                .chain(p.items.iter().map(|c| c.label.clone()))
                .collect(),
            Mode::Login {
                provider,
                url: Some(url),
                user_code: Some(code),
                expires_in,
                ..
            } => vec![
                format!("Log in to {provider} subscription · approve in your browser"),
                format!("Open: {url}"),
                format!("Code: {code}"),
                expires_in
                    .map(|seconds| format!("Waiting for browser approval · code expires in {seconds}s"))
                    .unwrap_or_else(|| "Waiting for browser approval".into()),
                "This login finishes automatically. Input is hidden. Esc cancels.".into(),
            ],
            Mode::Login {
                provider,
                url: Some(url),
                user_code: None,
                ..
            } if provider == "commandcode" || provider == "commandcode-sub" => vec![
                "Log in to Command Code · sign in on the site, then copy a Provider API key".into(),
                format!("Open: {url}"),
                "Paste the API key below. Input is hidden. O open · X copy · Esc cancel".into(),
            ],
            Mode::Login {
                provider,
                url: Some(url),
                automatic,
                ..
            } => vec![
                format!("Log in to {provider} · Ctrl+O open · Ctrl+X copy URL · Esc cancel"),
                url.clone(),
                if *automatic { "Waiting for browser approval. You can also paste the redirect URL below. Input is hidden." } else { "Paste the full redirect URL or code#state below. Input is hidden." }.into(),
            ],
            Mode::Login { provider, url: None, automatic, .. } if provider == "openai-compatible" => {
                if *automatic {
                    vec!["Enter the OpenAI-compatible API endpoint below. Esc cancels.".into(), "Use HTTPS, or HTTP for localhost.".into()]
                } else {
                    vec!["Enter the optional API key below. Input is hidden.".into(), "Press Enter without a key to continue. Esc cancels.".into()]
                }
            }
            Mode::Login {
                provider,
                url: None,
                ..
            } => vec![
                format!("Enter your {provider} API key below. Input is hidden. Esc cancels."),
                "This route uses API billing, not subscription access.".into(),
            ],
        }
    }
}

/// Report the result of a storage clean pass in one command note.
fn report_storage(state: &mut ClientState, value: &Value) {
    let count = |key: &str| value[key].as_u64().unwrap_or(0);
    let (sessions, scratch, tools) = (
        count("sessions_deleted"),
        count("shell_entries_deleted"),
        count("tools_pruned"),
    );
    if sessions == 0 && scratch == 0 && tools == 0 {
        state.command_note("Storage clean: nothing to remove.");
        return;
    }
    let mut line = format!(
        "Storage clean: {} freed · {sessions} session(s) · {scratch} scratch dir(s) · {tools} archived output(s)",
        crate::proxy_panel::human_bytes(count("bytes_freed")),
    );
    let live = count("live_skipped");
    if live > 0 {
        line.push_str(&format!(" · kept {live} live"));
    }
    if count("errors") > 0 {
        line.push_str(&format!(" · {} failed", count("errors")));
    }
    state.command_note(line);
}

type ChallengeTarget = (Option<String>, Option<String>, Option<u64>);

/// The login URL, device code, and expiry of a challenge reply. The error is
/// the note to show when the reply is not valid.
fn challenge_target(value: &Value) -> Result<ChallengeTarget, &'static str> {
    match value["method"].as_str() {
        Some("api_key")
            if matches!(
                value["provider"].as_str(),
                Some("commandcode" | "commandcode-sub")
            ) && value["url"] == "https://commandcode.ai/studio" =>
        {
            Ok((Some("https://commandcode.ai/studio".into()), None, None))
        }
        Some("api_key" | "compatible_endpoint" | "compatible_key") => Ok((None, None, None)),
        Some("device") => {
            let url = ["url", "verification_url"]
                .into_iter()
                .filter_map(|field| value[field].as_str())
                .find(|url| {
                    url.len() <= 4096
                        && !url.chars().any(char::is_control)
                        && (url.starts_with("https://") || url.starts_with("http://"))
                })
                .ok_or("Invalid device login URL.")?;
            let code = value["user_code"]
                .as_str()
                .filter(|code| {
                    !code.is_empty() && code.len() <= 256 && !code.chars().any(char::is_control)
                })
                .ok_or("Invalid device login code.")?;
            let expires = value["expires_in"]
                .as_u64()
                .filter(|seconds| *seconds > 0)
                .ok_or("Invalid device login expiry.")?;
            Ok((Some(url.into()), Some(code.into()), Some(expires)))
        }
        Some("oauth") => {
            let url = value["url"]
                .as_str()
                .filter(|url| {
                    url.len() <= 4096
                        && !url.chars().any(char::is_control)
                        && (url.starts_with("https://auth.openai.com/oauth/authorize?")
                            || url.starts_with("https://claude.ai/oauth/authorize?"))
                })
                .ok_or("Invalid login URL.")?;
            Ok((Some(url.into()), None, None))
        }
        _ => Err("Invalid login method."),
    }
}

/// One row of the session or model picker, or `None` for an unusable entry.
/// Resident set size of this client process, in KiB.
pub fn client_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        line.strip_prefix("VmRSS:")
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse().ok())
    })
}

/// Human-readable memory report. Every number comes from the server reply.
fn stats_report(value: &Value) -> String {
    fn size(bytes: u64) -> String {
        if bytes >= 1024 * 1024 * 1024 {
            format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
        } else if bytes >= 1024 * 1024 {
            format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
        } else {
            format!("{} KiB", bytes / 1024)
        }
    }
    let number = |key: &str| value[key].as_u64().unwrap_or(0);
    // A share of the whole cannot exceed the whole. A load difference can be
    // larger than the current size after a shrink, so clamp it.
    let share = |bytes: u64, rss: u64| {
        if rss == 0 {
            String::new()
        } else {
            let percent = (100.0 * bytes as f64 / rss as f64).min(100.0);
            format!(" · {percent:.0}% of RSS")
        }
    };
    let rss = number("rss_bytes");
    let retained = number("retained_bytes");
    let in_memory = number("in_memory_bytes");
    let kind = |label: &str, bytes: u64| {
        if bytes == 0 {
            String::new()
        } else {
            format!("  - {label}: {}{}", size(bytes), share(bytes, rss))
        }
    };
    let mut lines = vec![
        "Spore memory".to_string(),
        format!(
            "- spore-server: pid {} · {}{}",
            value["server"]["pid"],
            size(rss),
            share(retained, rss)
        ),
        format!(
            "- spore-tui: pid {} · {}",
            value["parent"]["pid"],
            value["parent"]["rss_kib"]
                .as_u64()
                .map(|kib| size(kib * 1024))
                .unwrap_or_else(|| "unavailable".into())
        ),
        format!(
            "- journal on disk: {} · {} records",
            size(number("journal_bytes")),
            number("records")
        ),
        format!(
            "- parsed records: at least {} in memory · {} serialized",
            size(in_memory),
            size(retained)
        ),
    ];
    for row in [
        kind("messages", number("message_bytes")),
        kind("tool output", number("tool_bytes")),
        kind("context checkpoints", number("checkpoint_bytes")),
        kind("reasoning", number("reasoning_bytes")),
        kind("usage", number("usage_bytes")),
        kind("other", number("other_bytes")),
    ] {
        if !row.is_empty() {
            lines.push(row);
        }
    }
    // The estimate above is a lower bound. This row is a difference of the
    // resident size between two moments of the load, so it names that moment.
    let measured_records = number("records_rss_bytes");
    let measured_cache = number("cache_rss_bytes");
    if measured_records > 0 {
        lines.push(format!(
            "- resident growth at load: {}{}",
            size(measured_records),
            share(measured_records, rss)
        ));
    }
    if measured_cache > 0 {
        lines.push(format!(
            "- display cache copy: {}{}",
            size(measured_cache),
            share(measured_cache, rss)
        ));
    }
    // The peak never falls, so it explains a high reading that already passed.
    let peak = number("peak_rss_bytes");
    if peak > 0 {
        lines.push(format!("- peak resident size: {}", size(peak)));
    }
    let accounted = in_memory
        .max(measured_records)
        .saturating_add(measured_cache);
    let other = rss.saturating_sub(accounted);
    lines.push(format!(
        "- runtime, allocator, and free pages: {}{}",
        size(other),
        share(other, rss)
    ));
    // The allocator counters separate a live heap from pages it keeps for reuse.
    // A large free half means a trim can return memory, so the reading is not
    // a live leak.
    let heap_in_use = number("heap_in_use");
    let heap_free = number("heap_free");
    if heap_in_use > 0 {
        lines.push(format!("  - live heap: {}", size(heap_in_use)));
    }
    if heap_free > 0 {
        lines.push(format!(
            "  - free heap kept by the allocator: {}",
            size(heap_free)
        ));
    }
    lines.push(format!("- pages: {}", number("pages")));
    lines.join("\n")
}

/// One-line summary for the strip above the composer.
fn stats_summary(value: &Value) -> String {
    let number = |key: &str| value[key].as_u64().unwrap_or(0);
    let mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
    format!(
        "Memory: server {:.0} MiB ({:.1} MB records) · client {} KiB · journal {:.1} MB / {} records · {} pages",
        mib(number("rss_bytes")),
        mib(number("in_memory_bytes")),
        number("client_rss_kib"),
        mib(number("journal_bytes")),
        number("records"),
        number("pages")
    )
}

fn menu_choice(item: &Value, sessions: bool, state: &ClientState) -> Option<Choice> {
    let id = item["id"].as_str()?;
    let (label, command, model) = if sessions {
        // The timestamp replaces the directory path: the workspace is already
        // the scope of this list, while activity is what the user sorts by.
        let when = safe_text(item["last_message_local"].as_str().unwrap_or(""), 80)
            .unwrap_or_else(|| "unknown · no prompt yet".into());
        let preview = safe_text(item["preview"].as_str().unwrap_or(""), 80);
        let label = safe_text(item["label"].as_str().unwrap_or(""), 80);
        let description = preview
            .or(label)
            .or_else(|| safe_text(id, 80))
            .unwrap_or_default();
        let messages = item["messages"].as_u64().unwrap_or(0);
        let pages = item["pages"].as_u64().unwrap_or(0);
        let current = if item["current"] == true {
            " · current"
        } else {
            ""
        };
        (
            format!(
                "{when} · {} · {description} · {pages} pages · {messages} msgs{current}",
                safe_text(id, 80).unwrap_or_default()
            ),
            if item["deleted_at"].as_u64().is_some() {
                Command::RestoreSession { session: id.into() }
            } else {
                Command::Resume { session: id.into() }
            },
            None,
        )
    } else {
        let provider = item["provider"].as_str()?;
        let mut label = item["label"].as_str().unwrap_or(id).to_owned();
        if state.snapshot["fallback"].as_str() == Some(format!("{provider}/{id}").as_str()) {
            label.push_str(
                if crate::theme::Theme::current(state.preferences.colors).ascii {
                    " · [F] fallback"
                } else {
                    " · ⚡ fallback"
                },
            );
        }
        (
            label,
            Command::SelectModel {
                provider: provider.into(),
                model: id.into(),
            },
            Some(ModelMeta::parse(item, provider, id)),
        )
    };
    Some(Choice {
        label: sanitize(&label),
        model,
        action: ChoiceAction::Send(
            command,
            if sessions && item["deleted_at"].as_u64().is_some() {
                Pending::RestoreSession
            } else if sessions {
                Pending::Resume
            } else {
                Pending::Model
            },
        ),
    })
}

/// Which model row to select first: the one just added, the one the user was
/// on, or the current route.
fn model_selection(items: &[Choice], value: &Value, focus: Option<&(String, String)>) -> usize {
    let matches_pair = |choice: &Choice, provider: &Value, id: &Value| {
        choice.model.as_ref().is_some_and(|model| {
            provider.as_str() == Some(model.provider.as_str())
                && id.as_str() == Some(model.model_id.as_str())
        })
    };
    items
        .iter()
        .position(|choice| matches_pair(choice, &value["added"]["provider"], &value["added"]["id"]))
        .or_else(|| {
            items.iter().position(|choice| {
                focus.is_some_and(|(provider, id)| {
                    choice
                        .model
                        .as_ref()
                        .is_some_and(|model| &model.provider == provider && &model.model_id == id)
                })
            })
        })
        .or_else(|| {
            items
                .iter()
                .position(|choice| choice.model.as_ref().is_some_and(|model| model.current))
        })
        .unwrap_or(0)
}

/// One compact line for the stored command profile. The file keeps the full
/// history; the note stays within the single-line command result limit.
fn profile_note(entries: &[serde_json::Value], path: &str) -> String {
    let mut pass = 0;
    let mut ask = 0;
    let mut block = 0;
    for entry in entries {
        match entry["lax"].as_str() {
            Some("pass") => pass += 1,
            Some("ask") => ask += 1,
            Some("block") => block += 1,
            _ => {}
        }
    }
    let mut note = format!(
        "approval profile: {} commands · lax pass/ask/block {pass}/{ask}/{block} · file {path}",
        entries.len()
    );
    for entry in entries.iter().rev().take(3) {
        let mode = entry["mode"].as_str().unwrap_or("?");
        let verdict = entry["lax"].as_str().unwrap_or("?");
        let mut command = entry["command"]
            .as_str()
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if command.chars().count() > 40 {
            command = command.chars().take(39).collect::<String>();
            command.push('…');
        }
        note.push_str(&format!(" · [{mode} {verdict}] {command}"));
    }
    note
}

#[cfg(test)]
mod profile_note_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn counts_verdicts_and_shows_the_newest_three() {
        let entries = vec![
            json!({"mode": "off", "lax": "pass", "command": "ls -la"}),
            json!({"mode": "off", "lax": "ask", "command": "npm test"}),
            json!({"mode": "lax", "lax": "ask", "command": "python x.py"}),
            json!({"mode": "strict", "lax": "block", "command": "rm -rf /"}),
            json!({"mode": "off", "lax": "pass", "command": "pwd"}),
        ];
        let note = profile_note(&entries, "/state/approval-profile.jsonl");
        assert!(note.contains("5 commands"));
        assert!(note.contains("lax pass/ask/block 2/2/1"));
        assert!(note.contains("/state/approval-profile.jsonl"));
        assert!(note.contains("[off pass] pwd"));
        assert!(note.contains("[strict block] rm -rf /"));
        assert!(!note.contains("ls -la"));
    }

    #[test]
    fn long_commands_are_shortened_and_whitespace_is_flat() {
        let entries = vec![json!({
            "mode": "lax",
            "lax": "ask",
            "command": format!("echo {}\nmore", "x".repeat(80)),
        })];
        let note = profile_note(&entries, "file");
        assert!(!note.contains('\n'));
        assert!(note.contains('…'));
    }
}

#[cfg(test)]
mod quota_refresh_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn refreshes_every_minute_and_retries_failures_on_the_same_schedule() {
        let mut ui = Interaction::default();
        let mut state = ClientState {
            ready: true,
            snapshot: json!({"provider": "claude"}),
            ..ClientState::default()
        };
        let start = Instant::now();
        assert!(ui.quota_refresh_at_time(&state, start).is_some());
        assert_eq!(
            ui.quota_refresh_deadline(&state),
            Some(start + Duration::from_secs(60))
        );
        assert!(
            ui.quota_refresh_at_time(&state, start + Duration::from_secs(59))
                .is_none()
        );
        assert!(
            ui.quota_refresh_at_time(&state, start + Duration::from_secs(60))
                .is_some()
        );
        ui.track("quota".into(), Pending::QuotaRefresh);
        // An in-flight refresh prevents another request, even when due.
        assert!(ui.quota_refresh_deadline(&state).is_none());
        assert!(
            ui.quota_refresh_at_time(&state, start + Duration::from_secs(120))
                .is_none()
        );
        ui.receive(
            &json!({"id": "quota", "error": {"message": "unavailable"}}),
            &mut state,
        );
        assert!(
            ui.quota_refresh_at_time(&state, start + Duration::from_secs(119))
                .is_none()
        );
        assert!(
            ui.quota_refresh_at_time(&state, start + Duration::from_secs(120))
                .is_some()
        );
    }

    #[test]
    fn a_server_restart_drops_the_unanswered_refresh() {
        let mut ui = Interaction::default();
        let mut state = ClientState {
            ready: true,
            snapshot: json!({"provider": "claude"}),
            ..ClientState::default()
        };
        let start = Instant::now();
        assert!(ui.quota_refresh_at_time(&state, start).is_some());
        ui.track("lost".into(), Pending::QuotaRefresh);
        state.ready = false;
        assert!(ui.quota_refresh_at_time(&state, start).is_none());
        state.ready = true;
        assert!(
            ui.quota_refresh_at_time(&state, start + Duration::from_secs(60))
                .is_some()
        );
    }
}
