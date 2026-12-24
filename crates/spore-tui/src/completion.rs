//! Slash-command, skill, and filesystem completion for the chat composer.
//!
//! The popup is non-modal: it only owns navigation, insertion, and dismissal
//! keys while it is open. Text editing stays with the composer.
use crate::{
    Editor,
    commands::{COMMAND_SPECS, CommandContext, CommandSpec, command_spec, filter_suggestions},
    components::ellipsize,
    theme::{Theme, Token},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};
use std::{
    env, fs,
    path::{Component, Path, PathBuf},
};
use unicode_width::UnicodeWidthStr;

mod arguments;

const MAX_HEIGHT: usize = 8;
const PAGE: usize = 5;
/// The popup never shows more than this many entries from one directory level.
const MAX_FILE_MATCHES: usize = 256;
/// One directory listing stops after visiting this many entries.
const MAX_SCAN_ENTRIES: usize = 4096;
/// Longest filesystem path (or query) accepted for completion.
const MAX_PATH_BYTES: usize = 4096;
/// Names never completed, at any level. Other dot-prefixed names such as
/// `.agent-work` are ordinary entries and complete normally.
const EXCLUDED_NAMES: [&str; 3] = [".git", "target", "node_modules"];

/// A skill advertised by the harness snapshot. Only display metadata crosses
/// the protocol boundary; paths and skill text are never sent to the client.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillSpec {
    pub name: String,
    pub description: String,
    pub model_invocable: bool,
}

/// Which completions the current token asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Trigger {
    /// `//` anywhere: commands only.
    Command,
    /// Finite arguments after a known slash command.
    Argument,
    /// `/` at the start of the composer: commands and skills.
    #[default]
    Combined,
    /// `/` after other text: skills only.
    Skill,
    /// `@` at a word boundary: workspace or absolute files and directories.
    File,
    /// `./`, `../`, or `~/` at a word boundary: filesystem paths.
    Path,
}

/// Filesystem base named by a path token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathScope {
    Workspace,
    Root,
    Parent,
    Home,
    /// `/fs ` arguments: paths are workspace-relative and insert without a
    /// trigger prefix; the `/fs ` command token itself stays in the composer.
    Fs,
}

/// Leading type column in one completion row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompletionKind {
    #[default]
    Command,
    Argument,
    Skill,
    FileSystem,
}

impl CompletionKind {
    /// Text shown before the row's ` | ` separator.
    pub fn label(self) -> &'static str {
        match self {
            Self::Command => "Command",
            Self::Argument => "Option",
            Self::Skill => "Skill",
            Self::FileSystem => "FS",
        }
    }

    /// Type color. Selected rows override it with the shared selection style.
    fn token(self) -> Token {
        match self {
            Self::Command | Self::Argument => Token::Cyan,
            Self::Skill => Token::Violet,
            Self::FileSystem => Token::Teal,
        }
    }
}

/// One row in the completion popup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompletionItem {
    /// Short display name: `model`, `skill:bug-analysis`, or `./src/main.rs`.
    pub label: String,
    /// Exact text replacing the token: `/model`, `//model`,
    /// `/skill:bug-analysis`, `@src/main.rs`, `./src/`, or `~/notes.md`.
    pub insert: String,
    pub kind: CompletionKind,
    pub is_skill: bool,
    /// True only for regular file candidates; directories keep it false.
    pub is_file: bool,
    /// Lower values rank first: bare/command prefix, full `skill:` prefix,
    /// then fuzzy matches.
    priority: u8,
}

impl CompletionItem {
    /// Type column text. Filesystem rows are labeled by their actual kind.
    pub fn kind_label(&self) -> &'static str {
        match self.kind {
            CompletionKind::FileSystem if self.is_file => "File",
            CompletionKind::FileSystem => "Directory",
            other => other.label(),
        }
    }
}

/// Input revision and token identity of one filesystem snapshot.
#[derive(PartialEq, Eq)]
struct FsSnapshot {
    revision: u64,
    query: String,
    trigger: Trigger,
    scope: Option<PathScope>,
    workspace: Option<PathBuf>,
    home: Option<PathBuf>,
}

#[derive(Default)]
pub struct Completion {
    open: bool,
    trigger: Trigger,
    query: String,
    matches: Vec<CompletionItem>,
    selected: usize,
    token_start: usize,
    scope: Option<PathScope>,
    dismissed_text: Option<String>,
    goal_templates: Vec<serde_json::Value>,
    reasoning_efforts: Option<Vec<serde_json::Value>>,
    /// True when the directory snapshot stopped at [`MAX_SCAN_ENTRIES`].
    partial: bool,
    /// Identity of the snapshot behind the current filesystem matches.
    snapshot: Option<FsSnapshot>,
}

impl Completion {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn trigger(&self) -> Trigger {
        self.trigger
    }

    pub fn matches(&self) -> &[CompletionItem] {
        &self.matches
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Whether the current directory snapshot reached the entry cap.
    pub fn is_partial(&self) -> bool {
        self.partial
    }

    /// Discard the snapshot so the next refresh reads the directory again.
    pub fn invalidate(&mut self) {
        self.snapshot = None;
    }

    /// Header, visible rows, and the scroll/hint footer (or empty state).
    pub fn popup_height(&self) -> u16 {
        (self.matches.len() + 2).min(MAX_HEIGHT) as u16
    }

    /// Visible match range. The selection is always kept in view.
    pub fn visible_window(&self) -> (usize, usize) {
        let rows = self.popup_height().saturating_sub(2) as usize;
        if rows == 0 || self.matches.is_empty() {
            return (0, 0);
        }
        let start = self.selected.saturating_sub(rows - 1);
        (start, (start + rows).min(self.matches.len()))
    }

    /// Recompute the completion from the editor. `allowed` is false whenever a
    /// modal, overlay, or non-chat mode owns focus.
    pub fn refresh(&mut self, editor: &Editor, allowed: bool, skills: &[SkillSpec]) {
        self.refresh_with_workspace(editor, allowed, skills, None);
    }

    /// Refresh with server-owned template names and supported thinking levels.
    pub fn refresh_for_state(
        &mut self,
        editor: &Editor,
        allowed: bool,
        state: &crate::ClientState,
    ) {
        self.goal_templates = state.goal_templates.clone();
        self.reasoning_efforts = state.snapshot["reasoning_efforts"].as_array().cloned();
        let workspace = state.snapshot["workspace"].as_str().map(Path::new);
        self.refresh_with_workspace(editor, allowed, &state.skills, workspace);
    }

    /// Resolve relative tokens against the snapshot workspace.
    /// Absolute `@/` tokens use filesystem root without requiring a workspace.
    /// An unusable workspace closes relative completion rather than guessing.
    pub fn refresh_with_workspace(
        &mut self,
        editor: &Editor,
        allowed: bool,
        skills: &[SkillSpec],
        workspace: Option<&Path>,
    ) {
        let home = env::var_os("HOME").map(PathBuf::from);
        self.refresh_with_home(editor, allowed, skills, workspace, home.as_deref());
    }

    /// Testable form of [`Self::refresh_with_workspace`] with an explicit home
    /// directory, so tests never mutate the process environment.
    #[doc(hidden)]
    pub fn refresh_with_home(
        &mut self,
        editor: &Editor,
        allowed: bool,
        skills: &[SkillSpec],
        workspace: Option<&Path>,
        home: Option<&Path>,
    ) {
        if !allowed {
            self.open = false;
            return;
        }
        let text = editor.text();
        if self.dismissed_text.as_deref() == Some(text.as_str()) {
            self.open = false;
            return;
        }
        self.dismissed_text = None;
        let cursor = editor.before_cursor().chars().count();
        let Some(token) = token_at(&text, cursor) else {
            self.open = false;
            return;
        };
        if !self.open
            || token.query != self.query
            || token.trigger != self.trigger
            || token.scope != self.scope
        {
            self.selected = 0;
        }
        self.token_start = token.start;
        self.query = token.query.clone();
        self.trigger = token.trigger;
        self.scope = token.scope;
        if matches!(token.trigger, Trigger::File | Trigger::Path) {
            // A filesystem snapshot is reused until the input, scope, or
            // workspace changes. Ctrl+R asks for a fresh read explicitly.
            let identity = FsSnapshot {
                revision: editor.revision(),
                query: token.query.clone(),
                trigger: token.trigger,
                scope: token.scope,
                workspace: workspace.map(Path::to_path_buf),
                home: home.map(Path::to_path_buf),
            };
            if self.snapshot.as_ref() == Some(&identity) {
                return;
            }
            let Some((items, partial)) = file_items(&token, workspace, home) else {
                self.matches.clear();
                self.snapshot = None;
                self.open = false;
                return;
            };
            self.snapshot = Some(identity);
            self.partial = partial;
            self.matches = items;
        } else if token.trigger == Trigger::Argument {
            self.matches = arguments::items(
                &self.query,
                &self.goal_templates,
                self.reasoning_efforts.as_deref(),
            );
        } else {
            self.matches = rank(&self.query, self.trigger, skills);
        }
        if self.matches.is_empty() {
            self.selected = 0;
            // The `@` menu keeps an explicit empty state. Path menus, skills,
            // and `//` commands close on a miss. The line-start combined menu
            // also keeps its empty state for unknown text.
            if token.trigger == Trigger::File {
                self.open = true;
                return;
            }
            if token.trigger != Trigger::Combined {
                self.open = false;
                return;
            }
        } else if self.selected >= self.matches.len() {
            self.selected = self.matches.len() - 1;
        }
        self.open = true;
    }

    /// Handle a key the popup owns. Returns true when the key was consumed.
    pub fn handle_key(&mut self, key: KeyEvent, editor: &mut Editor) -> bool {
        if !self.open {
            return false;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Up if !alt => self.move_selection(-1),
            KeyCode::Down if !alt => self.move_selection(1),
            KeyCode::PageUp if !alt => self.move_selection(-(PAGE as isize)),
            KeyCode::PageDown if !alt => self.move_selection(PAGE as isize),
            KeyCode::Tab if !control && !alt => {
                self.accept(editor);
            }
            KeyCode::Esc if !alt => self.dismiss(editor),
            KeyCode::Char('r') if control => self.invalidate(),
            _ => return false,
        }
        true
    }

    pub fn move_selection(&mut self, delta: isize) {
        let len = self.matches.len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        if delta == 1 {
            self.selected = (self.selected + 1) % len;
        } else if delta == -1 {
            self.selected = if self.selected == 0 {
                len - 1
            } else {
                self.selected - 1
            };
        } else {
            self.selected = self
                .selected
                .saturating_add_signed(delta)
                .min(len.saturating_sub(1));
        }
    }

    /// Replace the typed token with the selected completion. The cursor stays
    /// after the insertion while any suffix text is preserved. No prompt is
    /// submitted.
    pub fn accept(&mut self, editor: &mut Editor) -> bool {
        let Some(item) = self.matches.get(self.selected).cloned() else {
            self.dismiss(editor);
            return false;
        };
        let text = editor.text();
        let cursor = editor.before_cursor().chars().count();
        let start = self.token_start.min(cursor);
        let chars: Vec<char> = text.chars().collect();
        let mut insertion = item.insert;
        let mut suffix_start = cursor;
        if matches!(
            item.kind,
            CompletionKind::Command | CompletionKind::Argument | CompletionKind::Skill
        ) && !insertion.ends_with('=')
        {
            insertion.truncate(insertion.trim_end_matches(' ').len());
            let separator = chars.get(cursor).copied().filter(|c| c.is_whitespace());
            insertion.push(separator.unwrap_or(' '));
            if separator.is_some() {
                suffix_start += 1;
            }
        }
        let inserted = editor.replace_range(start, suffix_start, &insertion);
        debug_assert_eq!(
            editor.before_cursor().chars().count(),
            start.saturating_add(inserted)
        );
        // A completed subcommand can expose the next finite argument slot.
        self.dismissed_text = if matches!(
            item.kind,
            CompletionKind::Command | CompletionKind::Argument
        ) || (self.scope == Some(PathScope::Root)
            && item.kind == CompletionKind::FileSystem
            && !item.is_file)
        {
            None
        } else {
            Some(editor.text())
        };
        self.open = false;
        true
    }

    /// Close the popup but keep the composer text untouched.
    pub fn dismiss(&mut self, editor: &Editor) {
        self.dismissed_text = Some(editor.text());
        self.open = false;
    }
}

struct InputToken {
    start: usize,
    trigger: Trigger,
    query: String,
    scope: Option<PathScope>,
}

fn token_at(text: &str, cursor: usize) -> Option<InputToken> {
    let chars: Vec<char> = text.chars().collect();
    if cursor > chars.len() {
        return None;
    }
    let line_begin = line_begin(&chars, cursor);
    if let Some(token) = fs_token(&chars, cursor, line_begin) {
        return Some(token);
    }
    if let Some(token) = arguments::token(&chars, cursor) {
        return Some(token);
    }
    if let Some(token) = absolute_quoted_token(&chars, line_begin, cursor) {
        return Some(token);
    }
    let mut start = cursor;
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    if start == cursor {
        return None;
    }
    path_token(&chars, start, cursor).or_else(|| command_token(&chars, start, cursor))
}

/// Decode the quoted absolute paths produced by filesystem insertion.
fn absolute_quoted_token(chars: &[char], line_begin: usize, cursor: usize) -> Option<InputToken> {
    let start = (line_begin..cursor).rev().find(|&start| {
        start + 3 <= cursor
            && (start == 0 || chars[start - 1].is_whitespace())
            && chars.get(start..start + 3) == Some(&['@', '"', '/'])
    })?;
    let mut query = String::new();
    let mut index = start + 3;
    while index < cursor {
        match chars[index] {
            '"' => {
                if index + 1 != cursor {
                    return None;
                }
                break;
            }
            '\\' => {
                index += 1;
                let escaped = *chars.get(index).filter(|_| index < cursor)?;
                if !matches!(escaped, '\\' | '"') {
                    return None;
                }
                query.push(escaped);
            }
            character => query.push(character),
        }
        index += 1;
    }
    file_token(start, Trigger::File, PathScope::Root, query)
}

/// Index of the first character of the line that holds `cursor`.
fn line_begin(chars: &[char], cursor: usize) -> usize {
    let mut line_begin = cursor;
    while line_begin > 0 && chars[line_begin - 1] != '\n' {
        line_begin -= 1;
    }
    line_begin
}

/// `/fs ` treats the rest of the line as a workspace path argument. The
/// completion replaces only the argument; submitting /fs inserts the path.
fn fs_token(chars: &[char], cursor: usize, line_begin: usize) -> Option<InputToken> {
    let mut fs_start = line_begin;
    while fs_start < cursor && chars[fs_start].is_whitespace() {
        fs_start += 1;
    }
    if chars.get(fs_start..fs_start.saturating_add(4)) != Some(&['/', 'f', 's', ' '])
        || cursor < fs_start + 4
    {
        return None;
    }
    let query: String = chars[fs_start + 4..cursor]
        .iter()
        .collect::<String>()
        .trim_start()
        .to_owned();
    file_token(fs_start + 4, Trigger::Path, PathScope::Fs, query)
}

/// Token that starts with a path prefix: `@`, `./`, `../`, or `~/`.
fn path_token(chars: &[char], start: usize, cursor: usize) -> Option<InputToken> {
    let token = &chars[start..cursor];
    if chars[start] == '@' {
        let (scope, offset) = if token.get(1) == Some(&'/') {
            (PathScope::Root, 2)
        } else {
            (PathScope::Workspace, 1)
        };
        let query: String = token[offset..].iter().collect();
        return file_token(start, Trigger::File, scope, query);
    }
    let head = (chars[start], token.get(1).copied(), token.get(2).copied());
    match head {
        ('.', Some('/'), _) => {
            let query: String = token[2..].iter().collect();
            file_token(start, Trigger::Path, PathScope::Workspace, query)
        }
        ('.', Some('.'), Some('/')) => {
            let query: String = token[3..].iter().collect();
            file_token(start, Trigger::Path, PathScope::Parent, query)
        }
        ('~', Some('/'), _) => {
            let query: String = token[2..].iter().collect();
            file_token(start, Trigger::Path, PathScope::Home, query)
        }
        _ => None,
    }
}

/// Token that starts with `/`: a command, a skill, or both when it opens the line.
fn command_token(chars: &[char], start: usize, cursor: usize) -> Option<InputToken> {
    if chars[start] != '/' {
        return None;
    }
    let line_start = chars[..start]
        .iter()
        .all(|character| character.is_whitespace());
    let (trigger, query_start) = match (chars[..cursor].get(start + 1), line_start) {
        (Some('/'), _) => (Trigger::Command, 2),
        (_, true) => (Trigger::Combined, 1),
        (_, false) => (Trigger::Skill, 1),
    };
    let query: String = chars[start + query_start..cursor].iter().collect();
    if query.chars().any(char::is_whitespace) {
        return None;
    }
    Some(InputToken {
        start,
        trigger,
        query,
        scope: None,
    })
}

fn file_token(
    start: usize,
    trigger: Trigger,
    scope: PathScope,
    query: String,
) -> Option<InputToken> {
    if query.len() > MAX_PATH_BYTES || query.chars().any(char::is_control) {
        return None;
    }
    Some(InputToken {
        start,
        trigger,
        query,
        scope: Some(scope),
    })
}

/// Build filesystem rows for an `@`, `./`, `../`, or `~/` token. `None` means
/// the base cannot be used (missing workspace, bad path, or escaping query), so
/// the popup closes instead of showing stale or unsafe entries.
fn file_items(
    token: &InputToken,
    workspace: Option<&Path>,
    home: Option<&Path>,
) -> Option<(Vec<CompletionItem>, bool)> {
    let scope = token.scope?;
    let base = match scope {
        PathScope::Root => PathBuf::from("/"),
        PathScope::Workspace | PathScope::Fs => canonical_directory(workspace?)?,
        PathScope::Parent => canonical_directory(workspace?)?.parent()?.to_path_buf(),
        PathScope::Home => {
            canonical_directory(workspace?)?;
            canonical_directory(home?)?
        }
    };
    if query_escapes(&token.query) {
        return None;
    }
    let prefix = match (token.trigger, scope) {
        (Trigger::File, PathScope::Root) => "@/",
        (Trigger::File, _) => "@",
        (Trigger::Path, PathScope::Workspace) => "./",
        (Trigger::Path, PathScope::Parent) => "../",
        (Trigger::Path, PathScope::Home) => "~/",
        (Trigger::Path, PathScope::Fs) => "",
        _ => return None,
    };
    Some(scan_files(&base, &token.query, prefix))
}

fn canonical_directory(path: &Path) -> Option<PathBuf> {
    let canonical = fs::canonicalize(path).ok()?;
    canonical.is_dir().then_some(canonical)
}

/// Reject a query that climbs above its token base or names an absolute path.
/// This is a lexical check; directory resolution also refuses symlinks.
fn query_escapes(query: &str) -> bool {
    let mut depth = 0usize;
    for component in Path::new(query).components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            Component::RootDir | Component::Prefix(_) => return true,
        }
    }
    false
}

struct PathCandidate {
    label: String,
    insert_path: String,
    dir: bool,
    /// 0 is a name prefix, 1 a contiguous match, and 2 a scattered match.
    relevance: u8,
}

/// List only the immediate children of the directory named by the part of
/// `query` through its last `/`. Entries are sorted by match quality, then
/// directories first, then files, both case-insensitively, and capped at 256 rows.
fn scan_files(base: &Path, query: &str, prefix: &str) -> (Vec<CompletionItem>, bool) {
    let (directory_query, leaf_query) = split_directory(query);
    let Some(directory) = directory_in_base(base, directory_query) else {
        return (Vec::new(), false);
    };
    let lower_leaf = leaf_query.to_lowercase();
    // Inside a named directory the row shows a one-level `./name`; at the base
    // it shows the bare name.
    let display_prefix = if directory_query.is_empty() { "" } else { "./" };
    let Ok(entries) = fs::read_dir(&directory) else {
        return (Vec::new(), false);
    };
    // Bound collection and sorting per snapshot. One extra entry detects that
    // the listing was cut instead of silently reporting a complete list.
    let mut entries: Vec<_> = entries
        .filter_map(Result::ok)
        .take(MAX_SCAN_ENTRIES + 1)
        .collect();
    let partial = entries.len() > MAX_SCAN_ENTRIES;
    entries.truncate(MAX_SCAN_ENTRIES);
    entries.sort_by_key(|entry| entry.file_name().to_string_lossy().to_lowercase());
    let mut candidates: Vec<PathCandidate> = entries
        .into_iter()
        .filter_map(|entry| {
            candidate_for_entry(&entry, directory_query, display_prefix, &lower_leaf)
        })
        .collect();
    candidates.sort_by(compare_candidates);
    candidates.truncate(MAX_FILE_MATCHES);
    (
        candidates
            .into_iter()
            .map(|candidate| completion_item(candidate, prefix))
            .collect(),
        partial,
    )
}

/// Keep one directory entry when it is a regular file or directory, its path
/// stays within the byte limits, and its name matches the leaf filter.
fn candidate_for_entry(
    entry: &fs::DirEntry,
    directory_query: &str,
    display_prefix: &str,
    lower_leaf: &str,
) -> Option<PathCandidate> {
    let name = entry.file_name().to_str()?.to_owned();
    if skip_file_name(&name) {
        return None;
    }
    let file_type = entry.file_type().ok()?;
    if file_type.is_symlink() {
        return None;
    }
    let is_dir = file_type.is_dir();
    if !is_dir && !file_type.is_file() {
        return None;
    }
    if entry.path().as_os_str().len() > MAX_PATH_BYTES {
        return None;
    }
    let relative = format!("{directory_query}{name}");
    if relative.len() > MAX_PATH_BYTES {
        return None;
    }
    let relevance = if lower_leaf.is_empty() {
        0
    } else {
        path_relevance(&name, lower_leaf)?
    };
    let suffix = if is_dir { "/" } else { "" };
    Some(PathCandidate {
        label: format!("{display_prefix}{name}{suffix}"),
        insert_path: format!("{relative}{suffix}"),
        dir: is_dir,
        relevance,
    })
}

/// Sort by match quality, then directories before files, then by label.
fn compare_candidates(left: &PathCandidate, right: &PathCandidate) -> std::cmp::Ordering {
    left.relevance
        .cmp(&right.relevance)
        .then_with(|| right.dir.cmp(&left.dir))
        .then_with(|| left.label.to_lowercase().cmp(&right.label.to_lowercase()))
        .then_with(|| left.label.cmp(&right.label))
}

/// Turn a scanned candidate into the row the completion menu shows.
fn completion_item(candidate: PathCandidate, prefix: &str) -> CompletionItem {
    let insert = if prefix == "@/" {
        format!("@{}", quote_path(&format!("/{}", candidate.insert_path)))
    } else {
        format!("{prefix}{}", quote_path(&candidate.insert_path))
    };
    CompletionItem {
        label: candidate.label,
        insert,
        kind: CompletionKind::FileSystem,
        is_skill: false,
        is_file: !candidate.dir,
        priority: 0,
    }
}

/// Split a filesystem query into its directory part (including the final `/`)
/// and the leaf text used to filter that directory's immediate children.
fn split_directory(query: &str) -> (&str, &str) {
    match query.rfind('/') {
        Some(index) => query.split_at(index + 1),
        None => ("", query),
    }
}

/// Resolve the directory part below `base` one component at a time. A symlink,
/// non-directory, or lexical climb above the base rejects the whole path.
fn directory_in_base(base: &Path, query: &str) -> Option<PathBuf> {
    let mut path = base.to_path_buf();
    for component in Path::new(query).components() {
        match component {
            Component::Normal(name) => {
                path.push(name);
                let metadata = fs::symlink_metadata(&path).ok()?;
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return None;
                }
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if path.as_path() == base {
                    return None;
                }
                path.pop();
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(path)
}

fn skip_file_name(name: &str) -> bool {
    matches!(name, "." | "..")
        || name.chars().any(char::is_control)
        || EXCLUDED_NAMES.contains(&name)
}

fn path_relevance(label: &str, lower_query: &str) -> Option<u8> {
    let lower = label.to_lowercase();
    if lower.starts_with(lower_query) {
        Some(0)
    } else if lower.contains(lower_query) {
        Some(1)
    } else {
        subsequence_score(&lower, lower_query).map(|_| 2)
    }
}

/// Quote paths containing whitespace so the inserted token stays one word.
/// Embedded backslashes and quotes are escaped.
fn quote_path(path: &str) -> String {
    if !path.chars().any(char::is_whitespace) {
        return path.to_owned();
    }
    let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// Rank names and aliases by exact match, literal prefix, word prefix, then
/// case-insensitive fuzzy match. Commands precede skills only within a tier.
pub fn rank(query: &str, trigger: Trigger, skills: &[SkillSpec]) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    if trigger != Trigger::Skill {
        items.extend(command_items(query, trigger));
    }
    if trigger != Trigger::Command {
        items.extend(skill_items(query, skills));
    }
    // Prefix matches win across both kinds. On a tie, commands keep their
    // familiar order before skills.
    items.sort_by_key(|item| (item.priority, item.is_skill));
    items
}

fn command_items(query: &str, trigger: Trigger) -> Vec<CompletionItem> {
    let lower = query.to_lowercase();
    let slash_query = format!("/{lower}");
    let mut ranked: Vec<&'static CommandSpec> = Vec::new();
    for name in filter_suggestions(&slash_query, CommandContext::Chat) {
        if let Some(spec) = command_spec(name)
            && !ranked.iter().any(|known| known.name == spec.name)
        {
            ranked.push(spec);
        }
    }
    let mut fuzzy: Vec<_> = COMMAND_SPECS
        .iter()
        .filter(|spec| !ranked.iter().any(|known| known.name == spec.name))
        .filter_map(|spec| {
            let haystack = format!("{} {}", spec.name, spec.description).to_lowercase();
            subsequence_score(&haystack, &lower).map(|score| (score, spec))
        })
        .collect();
    fuzzy.sort_by_key(|(score, _)| *score);
    ranked.extend(fuzzy.into_iter().map(|(_, spec)| spec));
    ranked
        .into_iter()
        .map(|spec| {
            let name = spec.name.strip_prefix('/').unwrap_or(spec.name);
            let mut insert = match trigger {
                Trigger::Command => format!("/{}", spec.name),
                _ => spec.name.to_owned(),
            };
            if trigger == Trigger::Combined && spec.usage.split_whitespace().count() > 1 {
                insert.push(' ');
            }
            let name_lower = name.to_lowercase();
            let priority = spec
                .aliases
                .iter()
                .fold(name_tier(&name_lower, &lower), |priority, alias| {
                    priority.min(name_tier(alias.trim_start_matches('/'), &lower))
                });
            CompletionItem {
                label: name.to_owned(),
                insert,
                kind: CompletionKind::Command,
                is_skill: false,
                is_file: false,
                priority,
            }
        })
        .collect()
}

fn skill_items(query: &str, skills: &[SkillSpec]) -> Vec<CompletionItem> {
    let lower = query.to_lowercase();
    let mut prefix = Vec::new();
    let mut fuzzy = Vec::new();
    for skill in skills {
        let haystack = format!("skill:{} {}", skill.name, skill.description).to_lowercase();
        if haystack.starts_with(&lower) {
            prefix.push(skill);
        } else if let Some(score) = subsequence_score(&haystack, &lower) {
            fuzzy.push((score, skill));
        }
    }
    fuzzy.sort_by_key(|(score, _)| *score);
    prefix
        .into_iter()
        .chain(fuzzy.into_iter().map(|(_, skill)| skill))
        .map(|skill| {
            let name = skill.name.to_lowercase();
            let priority =
                name_tier(&name, &lower).min(name_tier(&format!("skill:{name}"), &lower));
            CompletionItem {
                label: format!("skill:{}", skill.name),
                insert: format!("/skill:{}", skill.name),
                kind: CompletionKind::Skill,
                is_skill: true,
                is_file: false,
                priority,
            }
        })
        .collect()
}

/// Match strength of a name against a query: 0 exact, 1 name prefix, 2 word
/// prefix (`solver` inside `todo-solver`), 3 anywhere else. A word match is
/// what makes `/solver` prefer `skill:todo-solver` over a command whose only
/// claim is a scattered subsequence.
fn name_tier(name: &str, query: &str) -> u8 {
    if query.is_empty() || name == query {
        0
    } else if name.starts_with(query) {
        1
    } else if name
        .split(['-', '_', ':', '.', ' '])
        .any(|word| !word.is_empty() && word.starts_with(query))
    {
        2
    } else {
        3
    }
}

fn subsequence_score(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    let needle: Vec<char> = needle.chars().collect();
    if needle.is_empty() {
        return Some((0, 0));
    }
    let mut needle_index = 0;
    let mut first = None;
    for (index, character) in haystack.chars().enumerate() {
        if character == needle[needle_index] {
            first.get_or_insert(index);
            needle_index += 1;
            if needle_index == needle.len() {
                let start = first.unwrap_or(0);
                let span = index - start + 1;
                return Some((start + span - needle.len(), start));
            }
        }
    }
    None
}

/// Place the popup above the composer, or below it when there is no room.
pub fn popup_rect(area: Rect, composer: Rect, height: u16) -> Rect {
    let height = height.min(area.height);
    let width = composer.width.min(area.width);
    let x = composer.x.min(area.right().saturating_sub(width));
    let y = if composer.y >= height {
        composer.y - height
    } else if composer.bottom().saturating_add(height) <= area.bottom() {
        composer.bottom()
    } else {
        area.bottom().saturating_sub(height)
    };
    Rect {
        x,
        y: y.min(area.bottom().saturating_sub(height)),
        width,
        height,
    }
}

fn title(trigger: Trigger) -> &'static str {
    match trigger {
        Trigger::Command => "Commands",
        Trigger::Argument => "Options",
        Trigger::Combined => "Commands & skills",
        Trigger::Skill => "Skills",
        Trigger::File | Trigger::Path => "Files",
    }
}

/// Render one popup row as `TYPE | NAME`. The type carries its kind color, the
/// separator stays muted, and the name is ellipsized to the remaining width.
/// Very narrow rows degrade to `TYPE |` and then `TYPE`. A selected row uses
/// the shared selection style for every span so the type color never wins.
fn match_row(
    item: &CompletionItem,
    width: usize,
    marker: &str,
    theme: Theme,
    chosen: bool,
) -> Line<'static> {
    // One cell for the marker and one for the space after it.
    const PREFIX_WIDTH: usize = 2;
    let style = |token| {
        if chosen {
            theme.selected()
        } else {
            theme.style(token)
        }
    };
    let mut spans = Vec::new();
    let prefix = if width >= PREFIX_WIDTH {
        format!("{marker} ")
    } else {
        marker.chars().take(width).collect::<String>()
    };
    let remaining = width.saturating_sub(prefix.width());
    spans.push(Span::styled(prefix, style(Token::Text)));
    if remaining == 0 {
        return Line::from(spans);
    }
    let kind = item.kind_label();
    let kind_width = kind.width();
    if remaining <= kind_width {
        spans.push(Span::styled(
            ellipsize(kind, remaining, theme.ascii),
            style(item.kind.token()),
        ));
        return Line::from(spans);
    }
    spans.push(Span::styled(kind.to_owned(), style(item.kind.token())));
    let after_type = remaining - kind_width;
    if after_type >= 2 {
        spans.push(Span::styled(" |".to_owned(), style(Token::Muted)));
        let name_room = after_type - 2;
        if name_room >= 2 {
            spans.push(Span::styled(" ".to_owned(), style(Token::Muted)));
            spans.push(Span::styled(
                ellipsize(&item.label, name_room - 1, theme.ascii),
                style(Token::Text),
            ));
        }
    }
    Line::from(spans)
}

fn header_line(completion: &Completion, theme: Theme) -> Line<'static> {
    let suffix = if completion.matches.len() == 1 {
        ""
    } else {
        "es"
    };
    Line::styled(
        format!(
            "{} · {} match{}",
            title(completion.trigger),
            completion.matches.len(),
            suffix
        ),
        theme.style(Token::Cyan),
    )
}

fn empty_line(completion: &Completion, theme: Theme) -> Line<'static> {
    let empty = match completion.trigger {
        Trigger::Skill => "No matching skills",
        Trigger::File | Trigger::Path => "No matching files",
        Trigger::Command | Trigger::Combined => "No matching commands",
        Trigger::Argument => "No matching options",
    };
    Line::styled(empty, theme.style(Token::Muted))
}

fn match_lines(completion: &Completion, width: usize, theme: Theme) -> Vec<Line<'static>> {
    let (start, end) = completion.visible_window();
    let mut lines = Vec::new();
    for (index, item) in completion
        .matches
        .iter()
        .enumerate()
        .skip(start)
        .take(end - start)
    {
        let chosen = index == completion.selected;
        let marker = if chosen { theme.marker() } else { " " };
        lines.push(match_row(item, width, marker, theme, chosen));
    }
    lines
}

fn footer_line(completion: &Completion, theme: Theme) -> Line<'static> {
    let (start, end) = completion.visible_window();
    let cut = if completion.is_partial() {
        " · partial list · Ctrl+R refresh"
    } else {
        ""
    };
    let footer = if end - start < completion.matches.len() {
        format!(
            "{}-{}/{} · ↑↓ scroll{}",
            start + 1,
            end,
            completion.matches.len(),
            cut
        )
    } else {
        format!("Tab insert · Enter send · Esc close{cut}")
    };
    let text = if theme.ascii {
        footer.replace('↑', "Up").replace('↓', "Down")
    } else {
        footer
    };
    Line::styled(text, theme.style(Token::Muted))
}

pub fn draw(frame: &mut Frame, completion: &Completion, area: Rect, colors: bool) {
    if !completion.is_open() || area.width == 0 || area.height == 0 {
        return;
    }
    let theme = Theme::current(colors);
    frame.render_widget(Clear, area);
    let mut lines = vec![header_line(completion, theme)];
    if completion.matches.is_empty() {
        lines.push(empty_line(completion, theme));
    } else {
        lines.extend(match_lines(completion, area.width as usize, theme));
        lines.push(footer_line(completion, theme));
    }
    frame.render_widget(Paragraph::new(lines).style(theme.surface()), area);
}
