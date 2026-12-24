//! Local settings drafts. Secrets never enter this state.
use crate::footer::{Segment, StatusPreset};
use crate::theme::{Theme, ThemeName, Token};
use crate::{Editor, sanitize};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};
use serde_json::Value;
use spore_protocol::settings::{GROUPS, MINIMAL_TOOL_CHOICES, Setting, Snapshot, Update};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

mod catalog;
mod editors;
mod extensions;
mod store;

use editors::draw_editor;

/// Display tabs are independent of the stable protocol groups.
pub const TAB_LABELS: [&str; 7] = [
    "General",
    "Auth & Models",
    "AI Capabilities",
    "Sandbox",
    "API Proxy",
    "Extensions",
    "Experimental",
];
/// General contains the Interface section and its live preview.
pub const TAB_INTERFACE: usize = 0;
/// The merged tab owns provider and usage sections and model shortcuts.
pub const TAB_AUTH: usize = 1;
pub const TAB_MODEL: usize = 1;
/// The capabilities tab owns the tool sections and the Compaction section.
pub const TAB_CAPABILITIES: usize = 2;
/// Sandbox owns the execution backend and its mounts.
pub const TAB_SANDBOX: usize = 3;
pub const TAB_API_PROXY: usize = 4;
pub const TAB_EXTENSIONS: usize = 5;
/// Experimental owns session-only risk switches. They are never saved.
pub const TAB_EXPERIMENTAL: usize = 6;

#[derive(Clone)]
pub struct Preferences {
    /// Master color switch. The selected theme only chooses a palette.
    pub colors: bool,
    pub vim: bool,
    pub composer_line_numbers: bool,
    pub theme: ThemeName,
    pub tool_details: bool,
    pub footer_details: bool,
    pub status_preset: StatusPreset,
    pub status_segments: Vec<Segment>,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            colors: true,
            vim: false,
            composer_line_numbers: false,
            theme: ThemeName::Dark,
            tool_details: false,
            footer_details: true,
            status_preset: StatusPreset::Compact,
            status_segments: crate::footer::COMPACT_SEGMENTS.to_vec(),
        }
    }
}
impl Preferences {
    /// One preferences path for every theme consumer. Call sites that only pass
    /// `colors` still resolve the saved theme through `Theme::current` defaults.
    pub fn theme(&self) -> Theme {
        Theme::from_choice(self.colors, self.theme)
    }

    pub fn read(&mut self, value: &Value) {
        for entry in value["entries"].as_array().into_iter().flatten() {
            let Some(key) = entry["key"].as_str() else {
                continue;
            };
            self.read_entry(key, &entry["value"]);
            if key == "interface.theme"
                && entry["value"].as_str().and_then(ThemeName::parse).is_some()
            {
                crate::theme::set_active_theme(Some(self.theme));
            }
        }
    }

    fn read_segments(&mut self, value: &Value) {
        let Some(items) = value.as_array() else {
            return;
        };
        let names = items.iter().filter_map(Value::as_str);
        let segments = crate::footer::sanitize_segment_names(names);
        // Malformed entries keep the previous list. An intentional empty list is valid.
        if !segments.is_empty() || items.is_empty() {
            self.status_segments = segments;
        }
    }

    fn read_entry(&mut self, key: &str, value: &Value) {
        match key {
            "interface.composer_mode" => {
                if let Some(mode) = value
                    .as_str()
                    .filter(|mode| matches!(*mode, "default" | "vim"))
                {
                    self.vim = mode == "vim";
                }
            }
            "interface.composer_line_numbers" => {
                if let Some(value) = value.as_bool() {
                    self.composer_line_numbers = value;
                }
            }
            "interface.colors" => {
                if let Some(value) = value.as_bool() {
                    self.colors = value;
                }
            }
            "interface.tool_details" => {
                if let Some(value) = value.as_bool() {
                    self.tool_details = value;
                }
            }
            "interface.footer_details" => {
                if let Some(value) = value.as_bool() {
                    self.footer_details = value;
                }
            }
            "interface.theme" => {
                if let Some(theme) = value.as_str().and_then(ThemeName::parse) {
                    self.theme = theme;
                }
            }
            "interface.status_preset" => {
                if let Some(preset) = value.as_str().and_then(StatusPreset::parse) {
                    self.status_preset = preset;
                }
            }
            "interface.status_segments" => self.read_segments(value),
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Focus {
    Sections,
    #[default]
    Fields,
}

/// Interface entries own their editor kind in the protocol. This also keeps
/// older or mocked snapshots from treating theme/preset/segment values as
/// booleans.
fn kind_of(entry: &Setting) -> &str {
    if entry.key.starts_with("interface.") {
        spore_protocol::settings::kind(&entry.key)
    } else {
        &entry.kind
    }
}
fn choices_of(entry: &Setting) -> Vec<Value> {
    if matches!(entry.key.as_str(), "git.name" | "git.email") {
        vec![
            Value::Null,
            Value::String(String::new()),
            Value::String("Custom".into()),
        ]
    } else if entry.key == "compact_after_tokens" {
        let mut values: Vec<Value> = [0, 64_000, 128_000, 256_000, 512_000]
            .into_iter()
            .map(Value::from)
            .collect();
        values.push(Value::String("Custom".into()));
        values
    } else if entry.choices.is_empty() && entry.key.starts_with("interface.") {
        spore_protocol::settings::choices(&entry.key)
    } else {
        entry.choices.clone()
    }
}

fn setting_value_label(key: &str, value: &Value) -> String {
    if matches!(key, "git.name" | "git.email") {
        if value.is_null() {
            return "Inherit (Default)".into();
        }
        if value.as_str() == Some("") {
            return "Empty".into();
        }
    }
    if key == "compact_after_tokens"
        && let Some(tokens) = value.as_u64()
    {
        return if tokens == 0 {
            "Disabled (0)".into()
        } else if tokens % 1_000 == 0 {
            format!("{}k", tokens / 1_000)
        } else {
            tokens.to_string()
        };
    }
    display_value(value)
}

fn parse_compaction_tokens(text: &str) -> Option<u64> {
    let text = text.trim();
    let (digits, multiplier) = text
        .strip_suffix(['k', 'K'])
        .map_or((text, 1), |digits| (digits, 1_000));
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()?.checked_mul(multiplier)
}

/// Auth providers list Subscription routes first, then API-key routes.
/// `opencode-go` offers both and stays under Subscription.
fn auth_rank(key: &str) -> u8 {
    match key.strip_prefix("auth.") {
        Some(provider) => u8::from(
            !spore_protocol::providers::PROVIDERS
                .iter()
                .any(|entry| entry.name == provider && entry.login.is_subscription()),
        ),
        None => 0,
    }
}

/// Heading rows drawn above entries of the Auth providers list, as
/// `(entry index, heading)`. Empty outside that list.
fn auth_headings(entries: &[&Setting], searching: bool) -> Vec<(usize, &'static str)> {
    if searching || entries.is_empty() || !entries.iter().all(|e| e.key.starts_with("auth.")) {
        return Vec::new();
    }
    let mut headings = Vec::new();
    let mut last = None;
    for (index, entry) in entries.iter().enumerate() {
        let rank = auth_rank(&entry.key);
        if last != Some(rank) {
            last = Some(rank);
            headings.push((index, if rank == 0 { "Subscription:" } else { "API:" }));
        }
    }
    headings
}

/// Rail section that owns the storage policy rows.
pub const STORAGE_SECTION: &str = "Storage";

/// Tab that holds [`STORAGE_SECTION`], resolved from the protocol key mapping so
/// a group rename cannot silently strand `/storage` on another tab.
pub fn storage_tab() -> usize {
    key_tab(spore_protocol::settings::STORAGE_KEYS[0])
}

/// Tab that owns the API proxy controls.
pub fn api_proxy_tab() -> usize {
    key_tab("api_proxy.port")
}

fn key_tab(key: &str) -> usize {
    ui_group(spore_protocol::settings::group(key)).unwrap_or(0)
}

/// Map a settings group onto a tab. Protocol groups stay stable, and only the
/// presentation merges: Interface joins General, Compaction joins AI
/// Capabilities, and every other group owns its own tab.
fn ui_group(group: &str) -> Option<usize> {
    if group == "Extensions" {
        return Some(TAB_EXTENSIONS);
    }
    if group == "Experimental" {
        return Some(TAB_EXPERIMENTAL);
    }
    GROUPS.iter().position(|candidate| *candidate == group)?;
    Some(match group {
        "General" | "Interface" => TAB_INTERFACE,
        "Auth & Models" => TAB_AUTH,
        "AI Capabilities" | "Compaction" => TAB_CAPABILITIES,
        "Sandbox" => TAB_SANDBOX,
        "API Proxy" => TAB_API_PROXY,
        _ => return None,
    })
}

fn section(key: &str) -> &'static str {
    match key {
        "agent_backend" => "General",
        "pinned_model" => "Default Models",
        k if spore_protocol::settings::DEFAULT_MODEL_KEYS.contains(&k) => "Default Models",
        k if spore_protocol::settings::STORAGE_KEYS.contains(&k) => STORAGE_SECTION,
        k if k.starts_with("interface.") => "Interface",
        "adhd" => "Interface",
        k if k.starts_with("git.") => "Git",
        k if k.starts_with("api_proxy.") => "API Proxy",
        k if k.starts_with("extensions.") => "Extensions",
        k if k.starts_with("auth.") => "Providers",
        k if k.starts_with("skills.") => "Skills",
        k if k.starts_with("compact_") => "Compaction",
        "workspace" | "state_dir" => "Workspace",
        "auto_resume" | "profile" => "Startup",
        "provider" | "model" => "Model",
        "fallback"
        | "roles"
        | "endpoint"
        | "provider_retries"
        | "provider_rotation"
        | "auto_continue_on_quota"
        | "reasoning_effort" => "Routing",
        "tools"
        | "modules"
        | "defer_optional_tools"
        | "web_network"
        | "mode"
        | "permission_mode" => "Tools",
        "context_prune" | "stale_tool_chars" | "instruction_files" | "deferred_tools"
        | "resources" => "Context",
        "delegation_enabled"
        | "max_subagents"
        | "prewalk"
        | "prewalk_into"
        | "advisor"
        | "project_trust"
        | "post_edit_diagnostics"
        | "background_checks"
        | "script" => "Automation",
        "job_budget_ms" => "Automation",
        "sandbox_cpu_cores" | "sandbox_memory_mb" | "sandbox_scratch_mb" => "Isolation",
        "credentials_aws" | "credentials_gcloud" | "credentials_kubernetes" => "Credentials",
        k if k.starts_with("permissions.") => "File Permissions",
        "goals.manage" => "Goal templates",
        "backend"
        | "container_image"
        | "sandbox_network"
        | "sandbox_ssh_agent"
        | "sandbox_read_only_home"
        | "read_only_roots"
        | "writable_roots" => "Isolation",
        "sandbox_scan_limit" => "Tool limits",
        "shell_environment" | "shell_home" => "Shell",
        "quota" => "Tool execution limits",
        k if k.starts_with("quota.") => "Tool execution limits",
        _ => "Other",
    }
}
/// UI tab for an entry. Interface keys always belong to General; other entries
/// use the server group, falling back to the protocol key mapping.
fn tab_of(entry: &Setting) -> usize {
    (entry.key.starts_with("interface.").then_some(TAB_INTERFACE))
        .or_else(|| ui_group(&entry.group))
        .or_else(|| ui_group(spore_protocol::settings::group(&entry.key)))
        .unwrap_or(0)
}
fn display_value(value: &Value) -> String {
    spore_protocol::settings::display_value(value)
}

/// Tools preset exposed as a derived label. Only the exact sets below are
/// named profiles; every other enabled set is Custom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolProfile {
    Default,
    Minimal,
    Custom,
}
/// The tools that a fresh installation enables, shared with the harness
/// default and the server `--tools-profile default` value.
pub use spore_protocol::settings::DEFAULT_TOOLS;
/// Headings of the two tool-list sections.
const MINIMAL_TOOL_HEADING: &str = "Minimal";
const OPTIONAL_TOOL_HEADING: &str = "Optional";
pub use spore_protocol::settings::MINIMAL_TOOL_CHOICES as MINIMAL_TOOLS;

fn same_tool_set(given: &[&str], expected: &[&str]) -> bool {
    if given.len() != expected.len() {
        return false;
    }
    let mut given = given.to_vec();
    let mut expected = expected.to_vec();
    given.sort_unstable();
    expected.sort_unstable();
    given == expected
}

impl ToolProfile {
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Minimal => "Minimal",
            Self::Custom => "Custom",
        }
    }
    /// Exact tool names for a preset. Custom has no preset array.
    pub fn tools(self) -> &'static [&'static str] {
        match self {
            Self::Default => &DEFAULT_TOOLS,
            Self::Minimal => &MINIMAL_TOOLS,
            Self::Custom => &[],
        }
    }
    /// Exact, order-insensitive set comparison. Extras, unknown names, and
    /// duplicates are Custom.
    pub fn from_tools(tools: &[Value]) -> Self {
        let names = tools.iter().filter_map(Value::as_str).collect::<Vec<_>>();
        if names.len() != tools.len() {
            return Self::Custom;
        }
        if same_tool_set(&names, &DEFAULT_TOOLS) {
            Self::Default
        } else if same_tool_set(&names, &MINIMAL_TOOLS) {
            Self::Minimal
        } else {
            Self::Custom
        }
    }
}

fn tools_summary(value: &Value) -> String {
    let tools = value.as_array().map(Vec::as_slice).unwrap_or(&[]);
    let profile = ToolProfile::from_tools(tools);
    format!("{} · {} enabled", profile.label(), tools.len())
}
/// Case-insensitive fuzzy match. Contiguous matches rank above subsequences.
fn fuzzy_score(haystack: &str, query: &str) -> Option<i32> {
    let needle = query
        .chars()
        .flat_map(char::to_lowercase)
        .collect::<Vec<_>>();
    if needle.is_empty() {
        return Some(0);
    }
    let hay = haystack
        .chars()
        .flat_map(char::to_lowercase)
        .collect::<Vec<_>>();
    if hay.len() >= needle.len()
        && let Some(start) = hay
            .windows(needle.len())
            .position(|window| window == needle.as_slice())
    {
        return Some(2_000 + needle.len() as i32 * 10 - start as i32);
    }
    let mut cursor = 0;
    let mut last = None;
    let mut score = 0;
    let mut run = 0;
    for wanted in needle {
        let offset = hay[cursor..].iter().position(|c| *c == wanted)?;
        let found = cursor + offset;
        if let Some(previous) = last {
            if found == previous + 1 {
                run += 1;
                score += 10 + run.min(8) * 2;
            } else {
                run = 0;
                score += 1;
            }
        } else {
            score += 2;
        }
        last = Some(found);
        cursor = found + 1;
    }
    Some(score - (hay.len() as i32 / 40).min(20))
}
/// Every whitespace-separated token must match at least one visible field.
fn entry_score(entry: &Setting, value: &Value, query: &str) -> Option<i32> {
    let title = spore_protocol::settings::title(&entry.key);
    let value = display_value(value);
    let fields = [
        (entry.key.as_str(), 400),
        (title.as_str(), 300),
        (entry.description.as_str(), 200),
        (value.as_str(), 100),
    ];
    let mut total = 0;
    for token in query.split_whitespace() {
        total += fields
            .iter()
            .filter_map(|(text, weight)| fuzzy_score(text, token).map(|score| score + weight))
            .max()?;
    }
    if query.trim().is_empty() {
        Some(0)
    } else {
        Some(total)
    }
}

#[derive(Clone, Debug)]
pub struct ChoiceMenu {
    pub key: String,
    pub title: String,
    pub current: Option<usize>,
    pub selected: usize,
    pub choices: Vec<Value>,
    pub filter: String,
}
impl ChoiceMenu {
    /// Indices of choices matching the current filter, in original order.
    pub fn visible(&self) -> Vec<usize> {
        let needle = self.filter.trim().to_lowercase();
        self.choices
            .iter()
            .enumerate()
            .filter(|(_, choice)| {
                needle.is_empty()
                    || setting_value_label(&self.key, choice)
                        .to_lowercase()
                        .contains(&needle)
            })
            .map(|(index, _)| index)
            .collect()
    }
    pub(super) fn focus_current(&mut self) {
        self.selected = self
            .current
            .and_then(|current| self.visible().iter().position(|index| *index == current))
            .unwrap_or(0);
    }
    pub fn selected_choice(&self) -> Option<&Value> {
        let visible = self.visible();
        visible
            .get(self.selected.min(visible.len().saturating_sub(1)))
            .and_then(|index| self.choices.get(*index))
    }
}

/// Multi-select list menu. Checked rows are applied in the menu's stable
/// choice order. Unknown values in the current setting are not offered.
#[derive(Clone, Debug)]
pub struct CheckMenu {
    pub key: String,
    pub title: String,
    pub selected: usize,
    pub choices: Vec<Value>,
    pub checked: Vec<bool>,
    pub filter: String,
    /// Short dependency feedback, also shown after applying.
    pub note: String,
}
impl CheckMenu {
    /// Indices of choices matching the current filter, in original order.
    pub fn visible(&self) -> Vec<usize> {
        let needle = self.filter.trim().to_lowercase();
        self.choices
            .iter()
            .enumerate()
            .filter(|(_, choice)| {
                needle.is_empty() || display_value(choice).to_lowercase().contains(&needle)
            })
            .map(|(index, _)| index)
            .collect()
    }
    fn choice_group(&self, index: usize) -> bool {
        self.key == "tools"
            && self.choices[index]
                .as_str()
                .is_some_and(|name| !MINIMAL_TOOL_CHOICES.contains(&name))
    }
    pub fn selected_choice(&self) -> Option<usize> {
        let visible = self.visible();
        visible
            .get(self.selected.min(visible.len().saturating_sub(1)))
            .copied()
    }
    pub fn checked_count(&self) -> usize {
        self.checked.iter().filter(|checked| **checked).count()
    }
    /// Derived profile for the tools menu; other list menus have none.
    pub fn profile(&self) -> Option<ToolProfile> {
        if self.key != "tools" {
            return None;
        }
        let tools = self
            .choices
            .iter()
            .zip(&self.checked)
            .filter(|(_, checked)| **checked)
            .map(|(choice, _)| choice.clone())
            .collect::<Vec<_>>();
        Some(ToolProfile::from_tools(&tools))
    }
    /// Cycle Default -> Minimal -> Default. Custom starts at Default. The preset
    /// replaces the checked set exactly, without adding dependency tools.
    pub fn cycle_profile(&mut self) {
        if self.key != "tools" {
            return;
        }
        let next = match self.profile() {
            Some(ToolProfile::Default) => ToolProfile::Minimal,
            _ => ToolProfile::Default,
        };
        let wanted = next.tools();
        for (choice, checked) in self.choices.iter().zip(self.checked.iter_mut()) {
            *checked = choice.as_str().is_some_and(|name| wanted.contains(&name));
        }
        self.note = format!("{} profile applied.", next.label());
    }
    fn checked_name(&self, name: &str) -> bool {
        choice_index(&self.choices, name).is_some_and(|index| self.checked[index])
    }
    fn set_name(&mut self, name: &str, value: bool) -> bool {
        let Some(index) = choice_index(&self.choices, name) else {
            return false;
        };
        let changed = self.checked[index] != value;
        self.checked[index] = value;
        changed
    }
    /// The tools menu splits its rows into a `Minimal` and an `Optional`
    /// section. A heading is returned for the first row of each section only.
    pub fn section_start(&self, index: usize) -> Option<&'static str> {
        if self.key != "tools" {
            return None;
        }
        self.choices.get(index)?;
        let group = self.choice_group(index);
        (self
            .visible()
            .into_iter()
            .find(|candidate| self.choice_group(*candidate) == group)
            == Some(index))
        .then_some(if group {
            OPTIONAL_TOOL_HEADING
        } else {
            MINIMAL_TOOL_HEADING
        })
    }
    /// Optional rows stay disabled until `discover_tools` is checked, so the
    /// menu never offers a schema that cannot be advertised.
    pub fn row_enabled(&self, index: usize) -> bool {
        if self.key != "tools" {
            return true;
        }
        let Some(name) = self.choices.get(index).and_then(Value::as_str) else {
            return true;
        };
        MINIMAL_TOOL_CHOICES.contains(&name)
            || name == "discover_tools"
            || self.checked_name("discover_tools")
    }
    /// Toggle one row, applying tool dependencies immediately so removing
    /// `bash` clears `jobs` and `checks` instead of re-adding them on apply.
    /// A toggle on a disabled optional row enables discovery and that row
    /// together, so the press never dead-ends.
    pub fn toggle(&mut self, index: usize) {
        let Some(name) = self.choices.get(index).and_then(Value::as_str) else {
            return;
        };
        let name = name.to_owned();
        if self.key == "tools" && !self.row_enabled(index) {
            self.set_name("discover_tools", true);
            self.checked[index] = true;
            self.note = format!("Added discover_tools and {name}.");
            self.apply_tool_dependency(&name, true);
            return;
        }
        let next = !self.checked[index];
        self.checked[index] = next;
        if self.key == "tools" {
            if name == "discover_tools" && !next {
                self.clear_optional_tools();
            }
            self.apply_tool_dependency(&name, next);
        }
    }
    /// Turn off every optional row. Without discovery their schemas cannot be
    /// advertised, so the menu keeps the block real instead of saving them.
    fn clear_optional_tools(&mut self) {
        let mut cleared = Vec::new();
        for index in 0..self.choices.len() {
            let Some(name) = self.choices[index].as_str() else {
                continue;
            };
            if MINIMAL_TOOL_CHOICES.contains(&name) || name == "discover_tools" {
                continue;
            }
            if self.checked[index] {
                self.checked[index] = false;
                cleared.push(name.to_owned());
            }
        }
        if !cleared.is_empty() {
            self.note = format!(
                "Cleared {} because discover_tools is off.",
                cleared.join(", ")
            );
        }
    }
    /// Turn `bash` off together with the tools that need it, or turn those tools
    /// on together with `bash`.
    fn apply_tool_dependency(&mut self, name: &str, next: bool) {
        if name == "bash" {
            if !next {
                self.clear_bash_dependents();
            }
        } else if next && matches!(name, "checks" | "jobs" | "service") {
            self.add_tool_dependency(name);
        }
    }
    fn clear_bash_dependents(&mut self) {
        let mut cleared = Vec::new();
        for dependent in ["jobs", "service", "checks"] {
            if self.set_name(dependent, false) {
                cleared.push(dependent);
            }
        }
        if !cleared.is_empty() {
            self.note = format!("Cleared {} because bash is off.", cleared.join(" and "));
        }
    }
    fn add_tool_dependency(&mut self, name: &str) {
        let mut added = Vec::new();
        if name == "checks" && self.set_name("jobs", true) {
            added.push("jobs");
        }
        if self.set_name("bash", true) {
            added.push("bash");
        }
        if !added.is_empty() {
            self.note = format!("Added {} for {name}.", added.join(" and "));
        }
    }
    /// Make the tool selection satisfy its dependencies and say what changed.
    fn normalize_tools(&mut self) {
        if !self.checked_name("discover_tools") {
            self.clear_optional_tools();
        }
        let mut added = Vec::new();
        let mut cleared = Vec::new();
        if !self.checked_name("bash") {
            for dependent in ["jobs", "service", "checks"] {
                if self.set_name(dependent, false) {
                    cleared.push(dependent);
                }
            }
        }
        if self.checked_name("checks") && self.set_name("jobs", true) {
            added.push("jobs");
        }
        if (self.checked_name("checks")
            || self.checked_name("jobs")
            || self.checked_name("service"))
            && self.set_name("bash", true)
        {
            added.push("bash");
        }
        let mut notes = Vec::new();
        if !added.is_empty() {
            notes.push(format!("Added {} for tool dependencies.", added.join(", ")));
        }
        if !cleared.is_empty() {
            notes.push(format!(
                "Cleared {} because bash is off.",
                cleared.join(", ")
            ));
        }
        if !notes.is_empty() {
            self.note = notes.join(" ");
        }
    }

    /// Values to send, in choices order. Tool dependencies are normalized so
    /// the resulting update still passes protocol validation.
    fn apply_values(&mut self) -> Vec<Value> {
        if self.key == "tools" {
            self.normalize_tools();
        }
        self.choices
            .iter()
            .zip(&self.checked)
            .filter(|(_, checked)| **checked)
            .map(|(choice, _)| choice.clone())
            .collect()
    }
}

fn choice_index(choices: &[Value], name: &str) -> Option<usize> {
    choices
        .iter()
        .position(|choice| choice.as_str() == Some(name))
}

/// Half-open hit testing, matching ratatui's `Rect` contract.
fn hit_at(hits: &std::cell::RefCell<Vec<(usize, Rect)>>, column: u16, row: u16) -> Option<usize> {
    hits.borrow().iter().rev().find_map(|(index, rect)| {
        (column >= rect.x && column < rect.right() && row >= rect.y && row < rect.bottom())
            .then_some(*index)
    })
}

/// Absolute directory suggestions for one comma-separated path token.
/// Relative tokens resolve against the workspace and `~` against HOME; only
/// directories whose names start with the token's leaf are offered.
fn directory_suggestions(
    token: &str,
    workspace: Option<&Path>,
    home: Option<&Path>,
) -> Vec<String> {
    let (base, rest) = if let Some(rest) = token.strip_prefix("~/") {
        let Some(home) = home else {
            return Vec::new();
        };
        (home.to_path_buf(), rest)
    } else if token == "~" {
        let Some(home) = home else {
            return Vec::new();
        };
        (home.to_path_buf(), "")
    } else if let Some(rest) = token.strip_prefix('/') {
        (PathBuf::from("/"), rest)
    } else {
        let Some(workspace) = workspace else {
            return Vec::new();
        };
        (workspace.to_path_buf(), token)
    };
    let (directory_part, leaf) = match rest.rfind('/') {
        Some(index) => rest.split_at(index + 1),
        None => ("", rest),
    };
    let directory = if directory_part.is_empty() {
        base
    } else {
        base.join(directory_part.trim_end_matches('/'))
    };
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return Vec::new();
    };
    let leaf = leaf.to_lowercase();
    let mut names = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            entry.path().is_dir().then_some(name)
        })
        .filter(|name| name.to_lowercase().starts_with(&leaf))
        .collect::<Vec<_>>();
    names.sort_by(|left, right| {
        left.to_lowercase()
            .cmp(&right.to_lowercase())
            .then_with(|| left.cmp(right))
    });
    names.truncate(8);
    names
        .into_iter()
        .map(|name| format!("{}/", directory.join(name).display()))
        .collect()
}

#[derive(Default)]
pub struct Window {
    pub snapshot: Option<Snapshot>,
    pub group: usize,
    /// Index of the selected section in the active tab's section rail.
    pub section: usize,
    pub selected: usize,
    pub focus: Focus,
    pub details: bool,
    pub detail_scroll: u16,
    pub catalog_expanded: std::collections::BTreeSet<String>,
    pub catalog_column: usize,
    pub exit_choice: usize,
    pub drafts: BTreeMap<String, Value>,
    /// Query text. `search_editor` holds the same text plus its cursor.
    pub search: Option<String>,
    pub search_editor: Editor,
    pub menu: Option<ChoiceMenu>,
    pub checks: Option<CheckMenu>,
    pub list_y: std::cell::Cell<u16>,
    pub list_start: std::cell::Cell<usize>,
    /// Directory suggestions for the read-only paths editor, and the next
    /// suggestion Tab will insert. Empty for every other editor.
    pub path_suggestions: Vec<String>,
    pub path_suggestion: usize,
    /// Click targets from the last frame, cleared and refilled by each draw.
    /// Rows store their index in the pane/menu and a one-line rectangle.
    pub tab_hits: std::cell::RefCell<Vec<(usize, Rect)>>,
    pub rail_hits: std::cell::RefCell<Vec<(usize, Rect)>>,
    pub field_hits: std::cell::RefCell<Vec<(usize, Rect)>>,
    pub preview_area: std::cell::Cell<Option<Rect>>,
    pub check_hits: std::cell::RefCell<Vec<(usize, Rect)>>,
    pub choice_hits: std::cell::RefCell<Vec<(usize, Rect)>>,
    pub editing: Option<(String, Editor)>,
    pub confirm_discard: bool,
    pub saving: bool,
    pub requested: bool,
    pub message: String,
    /// Context usage shown by the Interface preview, when known.
    pub context_used: u64,
    pub context_limit: u64,
    pub usage: Option<crate::usage_panel::UsagePanel>,
    pub usage_requested: bool,
}
pub enum Effect {
    None,
    Close,
    Apply(Update),
    /// Ask the server to install a known extension, then refresh the snapshot.
    InstallExtension(String),
    Models,
    Goals,
    /// Open the permission menu on one list, named by the row.
    Permissions(String),
    Login,
    Accounts(String),
    Usage,
    /// Ask before the session switches into or out of YOLO.
    Yolo,
}

/// Editor key dispatch shared by the inline editor and the search input.
/// Returns true when the key changed text or cursor position.
fn editor_key(editor: &mut Editor, key: KeyEvent, digits_only: bool, limit: usize) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    if let KeyCode::Char(c) = key.code
        && !ctrl
        && !alt
    {
        return insert_character(editor, c, digits_only, limit);
    }
    if ctrl && !alt && ctrl_edit(editor, key.code) {
        return true;
    }
    if alt && !ctrl && alt_edit(editor, key.code) {
        return true;
    }
    navigation_edit(editor, key.code, ctrl, alt, shift)
}

fn insert_character(editor: &mut Editor, c: char, digits_only: bool, limit: usize) -> bool {
    if c.is_control() || (digits_only && !c.is_ascii_digit()) {
        return false;
    }
    if limit > 0 && editor.text().chars().count() >= limit {
        return false;
    }
    editor.insert(c);
    true
}

/// Emacs-style Ctrl shortcuts. Returns false for an unbound key.
fn ctrl_edit(editor: &mut Editor, code: KeyCode) -> bool {
    match code {
        KeyCode::Char('a') => editor.home(),
        KeyCode::Char('e') => editor.end(),
        KeyCode::Char('b') => editor.left(),
        KeyCode::Char('f') => editor.right(),
        KeyCode::Char('w') => editor.kill_word_left(),
        KeyCode::Char('u') => editor.kill_to_line_start(),
        KeyCode::Char('k') => editor.kill_to_line_end(),
        KeyCode::Char('y') => editor.yank(),
        _ => return false,
    }
    true
}

/// Alt word shortcuts. Returns false for an unbound key.
fn alt_edit(editor: &mut Editor, code: KeyCode) -> bool {
    match code {
        KeyCode::Char('b') => editor.word_left(),
        KeyCode::Char('f') => editor.word_right(),
        KeyCode::Char('d') => editor.kill_word_right(),
        _ => return false,
    }
    true
}

/// Arrow, home, end, delete, and undo keys with their modifiers.
fn navigation_edit(editor: &mut Editor, code: KeyCode, ctrl: bool, alt: bool, shift: bool) -> bool {
    match code {
        KeyCode::Char('z') | KeyCode::Char('Z') if ctrl => {
            if shift {
                editor.redo();
            } else {
                editor.undo();
            }
        }
        KeyCode::Backspace if alt || ctrl => editor.kill_word_left(),
        KeyCode::Delete if ctrl => editor.kill_word_right(),
        KeyCode::Left if shift => editor.select_left(),
        KeyCode::Right if shift => editor.select_right(),
        KeyCode::Home if shift => editor.select_home(),
        KeyCode::End if shift => editor.select_end(),
        KeyCode::Left if ctrl || alt => editor.word_left(),
        KeyCode::Right if ctrl || alt => editor.word_right(),
        KeyCode::Home => editor.home(),
        KeyCode::End => editor.end(),
        KeyCode::Left => editor.left(),
        KeyCode::Right => editor.right(),
        KeyCode::Backspace => editor.backspace(),
        KeyCode::Delete => editor.delete(),
        _ => return false,
    }
    true
}

impl Window {
    /// Resolve unsaved appearance choices without publishing them to the live UI.
    pub fn preview_preferences(&self, saved: &Preferences) -> Preferences {
        let mut preferences = saved.clone();
        if let Some(snapshot) = &self.snapshot {
            for entry in &snapshot.entries {
                if entry.key.starts_with("interface.") {
                    preferences.read_entry(&entry.key, self.value_of(entry));
                }
            }
        }
        for (key, value) in &self.drafts {
            if key.starts_with("interface.") {
                preferences.read_entry(key, value);
            }
        }
        preferences
    }

    fn limit(&self, key: &str) -> usize {
        self.snapshot
            .as_ref()
            .and_then(|s| s.entries.iter().find(|entry| entry.key == key))
            .map(|entry| entry.max_length)
            .filter(|limit| *limit > 0)
            .unwrap_or(256)
    }
    fn field_visible(&self, entry: &Setting) -> bool {
        if entry.key.starts_with("extensions.") && !extensions::KEYS.contains(&entry.key.as_str()) {
            return false;
        }
        if entry.key == "quota" {
            return false;
        }
        let has_slots = self.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.entries.iter().any(|entry| {
                spore_protocol::settings::DEFAULT_MODEL_KEYS.contains(&entry.key.as_str())
            })
        });
        !has_slots
            || !matches!(
                entry.key.as_str(),
                "provider"
                    | "model"
                    | "fallback"
                    | "reasoning_effort"
                    | "default_models"
                    | "provider_rotation"
            )
    }

    fn tab_entries(&self, group: usize) -> Vec<&Setting> {
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        let mut entries = snapshot
            .entries
            .iter()
            .filter(|entry| self.field_visible(entry) && tab_of(entry) == group)
            .collect::<Vec<_>>();
        entries.sort_by(|a, b| {
            if group == TAB_EXTENSIONS {
                return extensions::KEYS
                    .iter()
                    .position(|key| *key == a.key)
                    .cmp(&extensions::KEYS.iter().position(|key| *key == b.key));
            }
            let priority = |entry: &Setting| {
                u8::from(group == TAB_CAPABILITIES && section(&entry.key) != "General")
            };
            (
                priority(a),
                section(&a.key),
                auth_rank(&a.key),
                a.order,
                &a.key,
            )
                .cmp(&(
                    priority(b),
                    section(&b.key),
                    auth_rank(&b.key),
                    b.order,
                    &b.key,
                ))
        });
        entries
    }
    /// Unique sections of the active tab, in the order their entries appear.
    pub fn sections(&self) -> Vec<&'static str> {
        if self.search.is_some() {
            return Vec::new();
        }
        if self.group == TAB_EXTENSIONS {
            return vec!["Extensions"];
        }
        if self.group == TAB_AUTH {
            let mut sections: Vec<&'static str> = Vec::new();
            for entry in self.tab_entries(self.group) {
                let name = section(&entry.key);
                if sections.last().copied() != Some(name) {
                    sections.push(name);
                }
            }
            for name in ["Providers", "Usage"] {
                if !sections.contains(&name) {
                    sections.push(name);
                }
            }
            return sections;
        }
        let mut sections: Vec<&'static str> = Vec::new();
        for entry in self.tab_entries(self.group) {
            let name = section(&entry.key);
            if sections.last().copied() != Some(name) {
                sections.push(name);
            }
        }
        sections
    }
    /// Rows of an Auth section. Providers shows credential entries; Usage is
    /// drawn from the usage panel and has no setting rows.
    fn auth_entries(&self, name: &str) -> Vec<&Setting> {
        if name != "Providers" {
            return Vec::new();
        }
        self.tab_entries(self.group)
            .into_iter()
            .filter(|entry| entry.key.starts_with("auth."))
            .collect()
    }
    pub fn active_section(&self) -> Option<&'static str> {
        let sections = self.sections();
        sections
            .get(self.section.min(sections.len().saturating_sub(1)))
            .copied()
    }
    pub fn entries(&self) -> Vec<&Setting> {
        let Some(_snapshot) = &self.snapshot else {
            return Vec::new();
        };
        if let Some(raw) = self.search.as_deref() {
            let query = raw.trim();
            let mut scored = self
                .snapshot
                .as_ref()
                .unwrap()
                .entries
                .iter()
                .filter_map(|entry| {
                    if !self.field_visible(entry) {
                        return None;
                    }
                    if query.is_empty() {
                        Some((0, entry))
                    } else {
                        entry_score(entry, self.value_of(entry), query).map(|score| (score, entry))
                    }
                })
                .collect::<Vec<_>>();
            scored.sort_by(|(a_score, a), (b_score, b)| {
                b_score.cmp(a_score).then_with(|| {
                    (tab_of(a), section(&a.key), a.order, &a.key).cmp(&(
                        tab_of(b),
                        section(&b.key),
                        b.order,
                        &b.key,
                    ))
                })
            });
            return scored.into_iter().map(|(_, entry)| entry).collect();
        }
        let sections = self.sections();
        if sections.is_empty() {
            return Vec::new();
        }
        let active = sections[self.section.min(sections.len() - 1)];
        if self.group == TAB_AUTH && matches!(active, "Providers" | "Usage") {
            return self.auth_entries(active);
        }
        self.tab_entries(self.group)
            .into_iter()
            .filter(|entry| section(&entry.key) == active)
            .collect()
    }
    pub fn search_matches(&self) -> Option<usize> {
        self.search.as_ref().map(|_| self.entries().len())
    }
    /// Match counts per tab while searching, used by the tab bar badges.
    pub fn search_counts(&self) -> [usize; TAB_LABELS.len()] {
        let mut counts = [0; TAB_LABELS.len()];
        if self.search.is_some() {
            for entry in self.entries() {
                counts[tab_of(entry)] += 1;
            }
        }
        counts
    }
    fn switch_group(&mut self, forward: bool) {
        self.group = if forward {
            (self.group + 1) % TAB_LABELS.len()
        } else {
            (self.group + TAB_LABELS.len() - 1) % TAB_LABELS.len()
        };
        self.section = 0;
        self.selected = 0;
    }
    fn begin_search(&mut self, seed: Option<char>) {
        self.search_editor.clear();
        if let Some(c) = seed
            && !c.is_control()
        {
            self.search_editor.insert(c);
        }
        self.search = Some(self.search_editor.text());
        self.selected = 0;
    }
    fn sync_search_editor(&mut self) {
        let text = self.search.as_deref().unwrap_or_default();
        if text != self.search_editor.text() {
            self.search_editor.clear();
            for c in text.chars() {
                self.search_editor.insert(c);
            }
        }
    }
    fn sync_search_from_editor(&mut self) {
        self.search = Some(self.search_editor.text());
        self.selected = 0;
    }
    /// Append pasted text to the open settings search. A closed search stays
    /// closed, so paste never starts one behind the user's back.
    pub fn paste_search(&mut self, text: &str) {
        if self.search.is_none() {
            return;
        }
        for character in text.chars().filter(|c| !c.is_control()) {
            if self.search_editor.text().chars().count() >= 128 {
                break;
            }
            self.search_editor.insert(character);
        }
        self.sync_search_from_editor();
    }
    fn jump_search_tab(&mut self, forward: bool) {
        let entries = self.entries();
        let mut tabs = entries
            .iter()
            .map(|entry| tab_of(entry))
            .collect::<Vec<_>>();
        tabs.sort_unstable();
        tabs.dedup();
        if tabs.is_empty() {
            return;
        }
        let target = if forward {
            tabs.iter()
                .find(|tab| **tab > self.group)
                .copied()
                .unwrap_or(tabs[0])
        } else {
            tabs.iter()
                .rev()
                .find(|tab| **tab < self.group)
                .copied()
                .unwrap_or(*tabs.last().unwrap())
        };
        let selected = entries
            .iter()
            .position(|entry| tab_of(entry) == target)
            .unwrap_or(0);
        self.group = target;
        self.selected = selected;
    }
    fn jump_to_search_result(&mut self) {
        let Some(entry) = self
            .entries()
            .get(self.selected)
            .map(|entry| (*entry).clone())
        else {
            return;
        };
        let group = tab_of(&entry);
        let target_section = section(&entry.key);
        self.search = None;
        self.search_editor.clear();
        self.group = group;
        self.section = self
            .sections()
            .iter()
            .position(|name| *name == target_section)
            .unwrap_or(0);
        self.selected = if self.catalog_visible() {
            let target = entry
                .key
                .strip_suffix(".agent_visible")
                .or_else(|| entry.key.strip_suffix(".invocation"))
                .or_else(|| entry.key.strip_suffix(".user_visible"))
                .map(|name| format!("{name}.enabled"))
                .unwrap_or_else(|| entry.key.clone());
            self.catalog_rows()
                .iter()
                .position(|row| row.entry.key == target)
                .unwrap_or(0)
        } else {
            self.entries()
                .iter()
                .position(|candidate| candidate.key == entry.key)
                .unwrap_or(0)
        };
        self.focus = Focus::Fields;
    }
    fn open_choices(&mut self, entry: &Setting, value: &Value) {
        let choices = choices_of(entry);
        if choices.is_empty() {
            return;
        }
        let current = choices
            .iter()
            .position(|choice| choice == value)
            .or_else(|| {
                matches!(
                    entry.key.as_str(),
                    "compact_after_tokens" | "git.name" | "git.email"
                )
                .then_some(choices.len() - 1)
            });
        self.menu = Some(ChoiceMenu {
            key: entry.key.clone(),
            title: format!("Select {}", label(&entry.key)),
            current,
            selected: 0,
            choices,
            filter: String::new(),
        });
        self.menu.as_mut().unwrap().focus_current();
    }
    /// List settings with known choices open a checkbox menu instead of the
    /// comma-separated text editor. Only offered choices survive apply.
    fn open_check_choices(&mut self, entry: &Setting, value: &Value) {
        let choices = choices_of(entry);
        if choices.is_empty() {
            return;
        }
        let current = value.as_array();
        let checked = choices
            .iter()
            .map(|choice| current.is_some_and(|items| items.contains(choice)))
            .collect();
        self.checks = Some(CheckMenu {
            key: entry.key.clone(),
            title: format!("Select {}", label(&entry.key)),
            selected: 0,
            choices,
            checked,
            filter: String::new(),
            note: String::new(),
        });
    }
    fn confirmation_messages(&self) -> Vec<String> {
        self.snapshot
            .as_ref()
            .map(|s| {
                s.entries
                    .iter()
                    .filter(|entry| {
                        self.drafts.get(&entry.key).is_some_and(|value| {
                            value != entry.saved.as_ref().unwrap_or(&entry.value)
                        })
                    })
                    .filter(|entry| {
                        entry.key != "sandbox_ssh_agent"
                            || self.drafts.get(&entry.key) == Some(&Value::Bool(true))
                    })
                    .filter_map(|entry| entry.confirmation.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
    fn workspace_directory(&self) -> Option<PathBuf> {
        let snapshot = self.snapshot.as_ref()?;
        let entry = snapshot
            .entries
            .iter()
            .find(|entry| entry.key == "workspace")?;
        self.value_of(entry).as_str().map(PathBuf::from)
    }
    /// Recompute directory suggestions for the comma token under the editor
    /// cursor. Only `read_only_roots` has path completion.
    fn refresh_path_suggestions(&mut self) {
        self.path_suggestions.clear();
        self.path_suggestion = 0;
        let Some((name, text)) = self
            .editing
            .as_ref()
            .map(|(name, editor)| (name.clone(), editor.text()))
        else {
            return;
        };
        if name != "read_only_roots" {
            return;
        }
        let token = text.rsplit(',').next().unwrap_or("").trim();
        let workspace = self.workspace_directory();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        self.path_suggestions = directory_suggestions(token, workspace.as_deref(), home.as_deref());
    }
    /// Replace the token after the last comma with the next suggestion. Earlier
    /// entries and their spacing stay untouched and the cursor moves to the end.
    fn complete_path_suggestion(&mut self) {
        if self.path_suggestions.is_empty() {
            return;
        }
        let index = self.path_suggestion % self.path_suggestions.len();
        let suggestion = self.path_suggestions[index].clone();
        let Some((name, editor)) = &mut self.editing else {
            return;
        };
        if name != "read_only_roots" {
            return;
        }
        let text = editor.text();
        let head_end = text.rfind(',').map_or(0, |index| index + 1);
        let head = &text[..head_end];
        let tail = &text[head_end..];
        let leading = tail.len() - tail.trim_start().len();
        let updated = format!("{}{}{}", head, &tail[..leading], suggestion);
        editor.clear();
        for character in updated.chars() {
            editor.insert(character);
        }
        self.path_suggestion = (index + 1) % self.path_suggestions.len();
    }
    /// Apply a pointer event and report whether the selection changed.
    pub fn mouse(&mut self, event: MouseEvent) -> bool {
        let before = self.selected;
        let menu_before = self.menu.as_ref().map(|menu| menu.selected);
        let checks_before = self.checks.as_ref().map(|checks| checks.selected);
        match event.kind {
            MouseEventKind::ScrollDown => {
                if let Some(checks) = &mut self.checks {
                    let count = checks.visible().len().max(1);
                    checks.selected = (checks.selected + 1) % count;
                } else if let Some(menu) = &mut self.menu {
                    let count = menu.visible().len().max(1);
                    menu.selected = (menu.selected + 1) % count;
                } else {
                    self.selected = self
                        .selected
                        .saturating_add(1)
                        .min(self.field_count().saturating_sub(1));
                }
            }
            MouseEventKind::ScrollUp => {
                if let Some(checks) = &mut self.checks {
                    let count = checks.visible().len();
                    checks.selected = checks
                        .selected
                        .checked_sub(1)
                        .unwrap_or(count.saturating_sub(1));
                } else if let Some(menu) = &mut self.menu {
                    let count = menu.visible().len();
                    menu.selected = menu
                        .selected
                        .checked_sub(1)
                        .unwrap_or(count.saturating_sub(1));
                } else {
                    self.selected = self.selected.saturating_sub(1);
                }
            }
            MouseEventKind::Down(crossterm::event::MouseButton::Left)
                if self.checks.is_none()
                    && self.menu.is_none()
                    && event.row >= self.list_y.get() =>
            {
                if let Some(index) = hit_at(&self.field_hits, event.column, event.row)
                    && index < self.field_count()
                {
                    self.selected = index;
                }
            }
            _ => {}
        }
        self.selected != before
            || menu_before != self.menu.as_ref().map(|menu| menu.selected)
            || checks_before != self.checks.as_ref().map(|checks| checks.selected)
    }
    /// Map a click from the last drawn frame to the row, section, or tab under
    /// the pointer. Field rows activate exactly like Enter; open menus stay
    /// modal, so clicks on rows behind them are ignored.
    pub fn click(&mut self, column: u16, row: u16) -> Effect {
        if self.checks.is_some() {
            self.click_checks(column, row);
            return Effect::None;
        }
        if self.menu.is_some() {
            return self.click_menu(column, row);
        }
        if let Some(index) = hit_at(&self.tab_hits, column, row) {
            self.select_group(index);
            return Effect::None;
        }
        if let Some(index) = hit_at(&self.rail_hits, column, row) {
            self.section = index;
            self.selected = 0;
            self.focus = Focus::Fields;
            return self.usage_effect();
        }
        if let Some(effect) = self.catalog_click(column, row) {
            return effect;
        }
        if let Some(index) = hit_at(&self.field_hits, column, row) {
            self.selected = index;
            self.focus = Focus::Fields;
            if self.extensions_visible() {
                return Effect::None;
            }
            return self.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        }
        Effect::None
    }

    fn click_checks(&mut self, column: u16, row: u16) {
        let Some(position) = hit_at(&self.check_hits, column, row) else {
            return;
        };
        let Some(mut checks) = self.checks.take() else {
            return;
        };
        checks.selected = position;
        if let Some(index) = checks.selected_choice() {
            checks.toggle(index);
        }
        self.checks = Some(checks);
    }

    fn click_menu(&mut self, column: u16, row: u16) -> Effect {
        let Some(position) = hit_at(&self.choice_hits, column, row) else {
            return Effect::None;
        };
        if let Some(mut menu) = self.menu.take() {
            menu.selected = position;
            self.menu = Some(menu);
        }
        self.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    }

    fn select_group(&mut self, index: usize) {
        if index >= TAB_LABELS.len() {
            return;
        }
        self.group = index;
        self.section = 0;
        self.selected = 0;
        self.focus = Focus::Fields;
    }
    /// Open the merged tab on a named Auth section.
    pub fn open_auth(&mut self, section: &str) {
        self.open_group(TAB_AUTH);
        self.select_section(section);
    }
    /// Open one top-level tab with the first field selected.
    pub fn open_group(&mut self, group: usize) {
        self.group = group.min(TAB_LABELS.len() - 1);
        self.section = 0;
        self.selected = 0;
        self.focus = Focus::Fields;
    }
    /// Select one named section of the active tab when it is visible.
    pub fn select_section(&mut self, name: &str) {
        if let Some(index) = self.sections().iter().position(|section| *section == name) {
            self.section = index;
            self.selected = 0;
            self.focus = Focus::Fields;
        }
    }
    /// Credentials changed outside this window: drop cached counts and quotas.
    pub fn accounts_stale(&mut self) {
        self.requested = false;
        self.usage = None;
        self.usage_requested = false;
    }
    pub fn auth_usage_visible(&self) -> bool {
        self.group == TAB_AUTH && self.active_section() == Some("Usage") && self.search.is_none()
    }
    pub fn set_usage(&mut self, accounts: Vec<spore_protocol::UsageAccount>) {
        self.usage_requested = false;
        self.usage = Some(crate::usage_panel::UsagePanel::from_accounts(&accounts));
        self.selected = self.selected.min(self.field_count().saturating_sub(1));
    }
    /// Apply a background refresh to a loaded Usage tab.
    pub fn update_usage(&mut self, accounts: &[spore_protocol::UsageAccount]) {
        if let Some(usage) = self.usage.as_mut() {
            let open = usage
                .expanded
                .and_then(|index| usage.rows.get(index))
                .map(|row| (row.provider.clone(), row.account.clone()));
            *usage = crate::usage_panel::UsagePanel::from_accounts(accounts);
            usage.expanded = open.and_then(|(provider, account)| {
                usage
                    .rows
                    .iter()
                    .position(|row| row.provider == provider && row.account == account)
            });
            self.selected = self.selected.min(self.field_count().saturating_sub(1));
        }
    }
    pub fn usage_effect(&mut self) -> Effect {
        if self.auth_usage_visible() && self.usage.is_none() && !self.usage_requested {
            self.usage_requested = true;
            Effect::Usage
        } else {
            Effect::None
        }
    }
    fn field_count(&self) -> usize {
        if self.auth_usage_visible() {
            self.usage.as_ref().map_or(0, |usage| usage.len())
        } else if self.catalog_visible() {
            self.catalog_rows().len()
        } else {
            self.entries().len()
        }
    }
    fn move_selection(&mut self, delta: i32) {
        match self.focus {
            Focus::Sections => {
                let count = self.sections().len();
                if count == 0 {
                    return;
                }
                let current = self.section.min(count - 1) as i32;
                self.section = (current + delta).clamp(0, count as i32 - 1) as usize;
                self.selected = 0;
            }
            Focus::Fields => {
                let count = self.field_count();
                if count == 0 {
                    return;
                }
                let current = self.selected.min(count - 1) as i32;
                self.selected = (current + delta).clamp(0, count as i32 - 1) as usize;
            }
        }
    }
    fn edge(&mut self, end: bool) {
        match self.focus {
            Focus::Sections => {
                let count = self.sections().len();
                self.section = if end { count.saturating_sub(1) } else { 0 };
                self.selected = 0;
            }
            Focus::Fields => {
                self.selected = if end {
                    self.field_count().saturating_sub(1)
                } else {
                    0
                };
            }
        }
    }
    fn discard_key(&mut self, key: KeyEvent) -> Effect {
        match key.code {
            KeyCode::Esc | KeyCode::Char('c') => self.confirm_discard = false,
            KeyCode::Char('s') => return self.apply(),
            KeyCode::Char('d') => return Effect::Close,
            KeyCode::Tab | KeyCode::Right | KeyCode::Down => {
                self.exit_choice = (self.exit_choice + 1) % 3
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Up => {
                self.exit_choice = (self.exit_choice + 2) % 3
            }
            KeyCode::Enter => match self.exit_choice {
                0 => return self.apply(),
                1 => return Effect::Close,
                _ => self.confirm_discard = false,
            },
            _ => {}
        }
        Effect::None
    }
    fn search_key(&mut self, key: KeyEvent) -> Effect {
        self.sync_search_editor();
        let last = self.field_count().saturating_sub(1);
        match key.code {
            KeyCode::Esc => {
                self.search = None;
                self.search_editor.clear();
                self.selected = 0;
            }
            KeyCode::Backspace if key.modifiers.is_empty() => {
                self.search_editor.backspace();
                self.sync_search_from_editor();
            }
            KeyCode::Tab => self.jump_search_tab(true),
            KeyCode::BackTab => self.jump_search_tab(false),
            KeyCode::Enter => self.jump_to_search_result(),
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => self.selected = self.selected.saturating_add(1).min(last),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = last,
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(5),
            KeyCode::PageDown => self.selected = self.selected.saturating_add(5).min(last),
            _ => {
                if editor_key(&mut self.search_editor, key, false, 64) {
                    self.sync_search_from_editor();
                }
            }
        }
        Effect::None
    }
    /// Handle a key in the check list. `checks` was taken from the window and
    /// goes back unless the key closes it.
    fn checks_key(&mut self, mut checks: CheckMenu, key: KeyEvent) -> Effect {
        let visible = checks.visible();
        let last = visible.len().saturating_sub(1);
        let mut close = false;
        match key.code {
            KeyCode::Esc => close = true,
            KeyCode::Up | KeyCode::BackTab => {
                checks.selected = checks.selected.checked_sub(1).unwrap_or(last);
            }
            KeyCode::Down | KeyCode::Tab => {
                let count = visible.len().max(1);
                checks.selected = (checks.selected + 1) % count;
            }
            KeyCode::Home => checks.selected = 0,
            KeyCode::End => checks.selected = last,
            KeyCode::PageUp => checks.selected = checks.selected.saturating_sub(5),
            KeyCode::PageDown => {
                checks.selected = checks.selected.saturating_add(5).min(last);
            }
            KeyCode::Char(' ') if key.modifiers.is_empty() => {
                if let Some(index) = checks.selected_choice() {
                    checks.toggle(index);
                }
            }
            KeyCode::Enter => {
                let value = Value::Array(checks.apply_values());
                if (Update {
                    revision: 0,
                    changes: BTreeMap::from([(checks.key.clone(), value.clone())]),
                })
                .validate()
                .is_ok()
                {
                    if !checks.note.is_empty() {
                        self.message = checks.note.clone();
                    }
                    self.drafts.insert(checks.key.clone(), value);
                    return self.apply();
                }
                self.message = "Invalid value. Check allowed choices, tokens, and bounds.".into();
            }
            KeyCode::Char('p')
                if key.modifiers.is_empty()
                    && checks.key == "tools"
                    && checks.filter.is_empty() =>
            {
                checks.cycle_profile();
            }
            KeyCode::Backspace => {
                checks.filter.pop();
                checks.selected = 0;
            }
            KeyCode::Char(c) if filter_char(key, c) => {
                checks.filter.push(c);
                checks.selected = 0;
            }
            _ => {}
        }
        if !close {
            self.checks = Some(checks);
        }
        Effect::None
    }
    /// Handle a key in the choice menu. `menu` was taken from the window and
    /// goes back unless the key closes it.
    fn menu_key(&mut self, mut menu: ChoiceMenu, key: KeyEvent) -> Effect {
        let mut close = false;
        match key.code {
            KeyCode::Esc => close = true,
            KeyCode::Up | KeyCode::BackTab => {
                let count = menu.visible().len();
                menu.selected = menu
                    .selected
                    .checked_sub(1)
                    .unwrap_or(count.saturating_sub(1));
            }
            KeyCode::Down | KeyCode::Tab => {
                let count = menu.visible().len().max(1);
                menu.selected = (menu.selected + 1) % count;
            }
            KeyCode::Home => menu.selected = 0,
            KeyCode::End => menu.selected = menu.visible().len().saturating_sub(1),
            KeyCode::Enter => {
                if let Some(choice) = menu.selected_choice().cloned() {
                    return self.choose_menu_item(menu, choice);
                }
            }
            KeyCode::Backspace => {
                menu.filter.pop();
                menu.selected = 0;
            }
            KeyCode::Char(c) if filter_char(key, c) => {
                menu.filter.push(c);
                menu.selected = 0;
            }
            _ => {}
        }
        if !close {
            self.menu = Some(menu);
        }
        Effect::None
    }
    fn choose_menu_item(&mut self, menu: ChoiceMenu, choice: Value) -> Effect {
        self.message.clear();
        if menu.key == "tools.profile" {
            return self.select_tool_profile(&choice);
        }
        if matches!(menu.key.as_str(), "git.name" | "git.email")
            && choice.as_str() == Some("Custom")
        {
            let mut editor = Editor::default();
            if let Some(value) = self
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.entries.iter().find(|entry| entry.key == menu.key))
                .map(|entry| self.effective_value(entry))
                .and_then(|value| value.as_str().map(str::to_owned))
            {
                for character in value.chars() {
                    editor.insert(character);
                }
            }
            self.editing = Some((menu.key, editor));
            return Effect::None;
        }
        if menu.key == "compact_after_tokens" && choice.as_str() == Some("Custom") {
            let value = self
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.entries.iter().find(|entry| entry.key == menu.key))
                .map(|entry| self.effective_value(entry))
                .unwrap_or(Value::from(0));
            let mut editor = Editor::default();
            for c in display_value(&value).chars() {
                editor.insert(c);
            }
            self.editing = Some((menu.key, editor));
            return Effect::None;
        }
        self.drafts.insert(menu.key.clone(), choice);
        self.apply()
    }
    pub fn key(&mut self, key: KeyEvent) -> Effect {
        if self.saving {
            return if key.code == KeyCode::Esc {
                Effect::Close
            } else {
                Effect::None
            };
        }
        if self.confirm_discard {
            return self.discard_key(key);
        }
        if self.search.is_some() {
            return self.search_key(key);
        }
        if let Some(checks) = self.checks.take() {
            return self.checks_key(checks, key);
        }
        if let Some(menu) = self.menu.take() {
            return self.menu_key(menu, key);
        }
        if self.editing.is_some() {
            return self.editing_key(key);
        }
        if matches!(key.code, KeyCode::Char('f' | '\\')) && key.modifiers.is_empty() {
            self.begin_search(None);
            return Effect::None;
        }
        self.browse_key(key)
    }

    fn save_edited_value(&mut self, name: String, value: Value) -> Effect {
        let mut changes = BTreeMap::from([(name.clone(), value.clone())]);
        self.merge_quota_changes(&mut changes);
        if (Update {
            revision: 0,
            changes,
        })
        .validate()
        .is_err()
        {
            self.message = if name == "git.email" {
                "Invalid email. Use name@example.com or choose Empty for <>."
            } else {
                "Invalid value. Check allowed choices, tokens, and bounds."
            }
            .into();
            return Effect::None;
        }
        self.drafts.insert(name, value);
        self.editing = None;
        self.path_suggestions.clear();
        self.path_suggestion = 0;
        self.apply()
    }

    fn editing_key(&mut self, key: KeyEvent) -> Effect {
        let edit_limit = self
            .editing
            .as_ref()
            .map(|(name, _)| self.limit(name))
            .unwrap_or(0);
        let edit_kind = self
            .editing
            .as_ref()
            .map(|(name, _)| self.kind_of_key(name).to_owned())
            .unwrap_or_default();
        if self
            .editing
            .as_ref()
            .is_some_and(|(name, _)| name == "read_only_roots")
            && key.code == KeyCode::Tab
            && key.modifiers.is_empty()
        {
            self.complete_path_suggestion();
            return Effect::None;
        }
        let mut refresh_paths = false;
        let Some((name, editor)) = &mut self.editing else {
            return Effect::None;
        };
        match key.code {
            KeyCode::Esc => {
                self.editing = None;
                self.message.clear();
                self.path_suggestions.clear();
                self.path_suggestion = 0;
            }
            KeyCode::Enter => {
                let value = parse_edited_value(name, &edit_kind, editor);
                let name = name.clone();
                return self.save_edited_value(name, value);
            }
            _ => {
                if editor_key(
                    editor,
                    key,
                    matches!(edit_kind.as_str(), "number" | "quota-number")
                        && name != "compact_after_tokens",
                    edit_limit,
                ) {
                    self.message.clear();
                    if name == "read_only_roots" {
                        refresh_paths = true;
                    }
                }
            }
        }
        if refresh_paths {
            self.refresh_path_suggestions();
        }
        Effect::None
    }

    fn navigation_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::Sections => Focus::Fields,
                    Focus::Fields => Focus::Sections,
                };
            }
            KeyCode::Left => self.switch_group(false),
            KeyCode::Right => self.switch_group(true),
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::Home => self.edge(false),
            KeyCode::End => self.edge(true),
            KeyCode::PageDown if self.details => {
                self.detail_scroll = self.detail_scroll.saturating_add(2)
            }
            KeyCode::PageUp if self.details => {
                self.detail_scroll = self.detail_scroll.saturating_sub(2)
            }
            KeyCode::PageDown => match self.focus {
                Focus::Sections => self.move_selection(3),
                Focus::Fields => self.move_selection(5),
            },
            KeyCode::PageUp => match self.focus {
                Focus::Sections => self.move_selection(-3),
                Focus::Fields => self.move_selection(-5),
            },
            KeyCode::Enter if self.focus == Focus::Sections => {
                self.focus = Focus::Fields;
                self.selected = 0;
            }
            _ => return false,
        }
        true
    }

    fn restore_selected_default(&mut self) {
        if let Some(entry) = self.entries().get(self.selected).copied().cloned()
            && entry.restriction.is_none()
        {
            self.drafts.insert(entry.key, Value::Null);
            self.message = "Restore default ready. Press a to save it.".into();
        }
    }

    fn clear_selected_model(&mut self) -> Option<Effect> {
        let entry = self.entries().get(self.selected).copied().cloned()?;
        if entry.restriction.is_some() {
            return None;
        }
        if entry.key != "pinned_model"
            && !spore_protocol::settings::DEFAULT_MODEL_KEYS.contains(&entry.key.as_str())
        {
            return None;
        }
        self.drafts.insert(entry.key, Value::Null);
        Some(self.apply())
    }

    fn close_or_discard(&mut self) -> Effect {
        if self.drafts.is_empty() {
            return Effect::Close;
        }
        self.confirm_discard = true;
        self.exit_choice = 2;
        Effect::None
    }

    fn browse_key(&mut self, mut key: KeyEvent) -> Effect {
        if key.modifiers.is_empty() {
            key.code = match key.code {
                KeyCode::Char('h') => KeyCode::Left,
                KeyCode::Char('j') => KeyCode::Down,
                KeyCode::Char('k') => KeyCode::Up,
                KeyCode::Char('l') => KeyCode::Right,
                code => code,
            };
        }
        if let Some(effect) = self.extensions_key(key) {
            return effect;
        }
        if let Some(effect) = self.catalog_key(key) {
            return effect;
        }
        if self.navigation_key(key) {
            self.confirm_discard = false;
            return self.usage_effect();
        }
        match key.code {
            KeyCode::Esc => return self.close_or_discard(),
            KeyCode::Char('m') if self.group == TAB_MODEL && key.modifiers.is_empty() => {
                return Effect::Models;
            }
            KeyCode::Char('y') if self.group == TAB_EXPERIMENTAL && key.modifiers.is_empty() => {
                return Effect::Yolo;
            }
            KeyCode::Char('d') if key.modifiers.is_empty() => {
                self.details = !self.details;
                self.detail_scroll = 0;
            }
            KeyCode::Char('r') if key.modifiers.is_empty() && self.auth_usage_visible() => {
                self.usage_requested = true;
                return Effect::Usage;
            }
            KeyCode::Char(' ') | KeyCode::Enter if self.auth_usage_visible() => {
                if let Some(usage) = self.usage.as_mut() {
                    usage.toggle_expanded(self.selected);
                }
            }
            KeyCode::Char('r') if key.modifiers.is_empty() => self.restore_selected_default(),
            KeyCode::Char('x') if key.modifiers.is_empty() && self.focus == Focus::Fields => {
                if let Some(effect) = self.clear_selected_model() {
                    return effect;
                }
            }
            KeyCode::Char('a') if key.modifiers.is_empty() => return self.apply(),
            KeyCode::Enter => {
                if let Some(entry) = self.selected_setting().cloned() {
                    return self.activate_entry(entry);
                }
            }
            _ => {}
        }
        self.confirm_discard = false;
        self.usage_effect()
    }
}

/// Parse the text of a field editor into its setting value.
fn parse_edited_value(name: &str, edit_kind: &str, editor: &Editor) -> Value {
    match edit_kind {
        "list" if name == "interface.status_segments" => Value::Array(
            crate::footer::sanitize_segment_names(editor.text().split(',').map(str::trim))
                .into_iter()
                .map(|segment| Value::String(segment.as_str().into()))
                .collect(),
        ),
        "list" => Value::Array(
            editor
                .text()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| Value::String(s.into()))
                .collect(),
        ),
        "number" if name == "compact_after_tokens" => parse_compaction_tokens(&editor.text())
            .map(Value::from)
            .unwrap_or_else(|| Value::String(editor.text())),
        "quota-number" if editor.text().trim().is_empty() => Value::Null,
        "number" | "quota-number" => editor
            .text()
            .trim()
            .parse::<u64>()
            .map(Value::from)
            .unwrap_or_else(|_| Value::String(editor.text())),
        _ => Value::String(editor.text()),
    }
}

/// A printable character typed into a menu filter.
fn filter_char(key: KeyEvent, c: char) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        && !c.is_control()
}

pub fn draw_nested(
    frame: &mut Frame,
    interaction: &crate::commands::Interaction,
    editor: &Editor,
    state: &crate::ClientState,
) {
    crate::components::draw(frame, interaction, editor, state);
}

fn truncate(text: &str, width: usize) -> String {
    let text = sanitize(text);
    if width == 0 {
        return String::new();
    }
    if text.width() <= width {
        return text;
    }
    let budget = width.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let cw = UnicodeWidthChar::width(c).unwrap_or(0);
        if used + cw > budget {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.push('…');
    out
}

/// Left label, right-aligned value, with one column of space between them.
fn align_pair(left: &str, right: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let max_left = width.saturating_sub(8).max(width / 2).min(width);
    let left = truncate(left, max_left);
    let left_width = left.width();
    let right = if left_width >= width {
        return left;
    } else {
        truncate(right, width.saturating_sub(left_width + 1))
    };
    let right_width = right.width();
    let gap = width.saturating_sub(left_width + right_width);
    format!("{left}{}{right}", " ".repeat(gap))
}

fn draw_settings_body(
    frame: &mut Frame,
    window: &Window,
    state: &crate::ClientState,
    theme: Theme,
    body: Rect,
) {
    let entries = window.entries();
    if window.search.is_some() {
        draw_fields(frame, window, state, theme, body, &entries);
        return;
    }
    let mut rail_width = (body.width / 4).clamp(20, 26);
    rail_width = rail_width.min(body.width.saturating_sub(24));
    if rail_width < 14 {
        rail_width = body.width.saturating_sub(1).min(14);
    }
    let columns = Layout::horizontal([
        Constraint::Length(rail_width),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .split(body);
    draw_rail(frame, window, theme, columns[0]);
    frame.render_widget(
        Paragraph::new(if theme.ascii { "|" } else { "│" }).style(theme.style(Token::Divider)),
        columns[1],
    );
    draw_fields(frame, window, state, theme, columns[2], &entries);
}

fn draw_edit_state(frame: &mut Frame, window: &Window, theme: Theme, area: Rect) {
    if let Some((name, editor)) = &window.editing {
        draw_editor(frame, window, theme, area, name, editor);
        return;
    }
    let message = if window.saving {
        "Saving..."
    } else {
        &window.message
    };
    frame.render_widget(
        Paragraph::new(sanitize(message)).style(theme.style(Token::Muted)),
        area,
    );
}

pub fn draw(frame: &mut Frame, window: &Window, colors: bool) {
    let mut state = crate::ClientState::default();
    state.preferences.colors = colors;
    state.snapshot = serde_json::json!({"context_limit": window.context_limit});
    state.context_tokens = window.context_used;
    if let Some(snapshot) = &window.snapshot {
        for entry in &snapshot.entries {
            state.snapshot[&entry.key] = entry.value.clone();
        }
    }
    draw_with_state(frame, window, &state);
}

/// Settings use the live session for the footer preview, never startup route defaults.
pub fn draw_with_state(frame: &mut Frame, window: &Window, state: &crate::ClientState) {
    let theme = Theme::current(state.preferences.colors);
    window.preview_area.set(None);
    window.tab_hits.borrow_mut().clear();
    window.rail_hits.borrow_mut().clear();
    window.field_hits.borrow_mut().clear();
    window.check_hits.borrow_mut().clear();
    window.choice_hits.borrow_mut().clear();
    let screen = frame.area();
    // Large centered modal: leave the base conversation visible above it.
    // At 100x40 this is 96x24 at y=8, so rows 0..7 keep rendering chat.
    let rows = screen.height.saturating_sub(16).clamp(18, 30);
    let rect = crate::theme::panel_below(screen, rows, crate::theme::MODAL_RESERVED_TOP);
    let title = if window.drafts.is_empty() {
        "Settings"
    } else {
        "Settings * unsaved"
    };
    let inner = crate::components::panel(frame, rect, title, theme, Token::Border);
    if inner.width < 20 || inner.height < 6 {
        frame.render_widget(
            Paragraph::new("Settings: terminal too small. Resize or Esc.")
                .wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }
    let detail_height = if window.details {
        inner.height.saturating_sub(8).min(6)
    } else {
        0
    };
    let editor_height = if window.editing.is_some() { 7 } else { 1 };
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(detail_height),
        Constraint::Length(editor_height),
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);
    let (tabs, tab_hits) = tab_line(window, theme, rows[0]);
    window.tab_hits.borrow_mut().extend(tab_hits);
    frame.render_widget(Paragraph::new(tabs), rows[0]);
    let divider = theme.separator().repeat(usize::from(inner.width));
    frame.render_widget(
        Paragraph::new(divider).style(theme.style(Token::Divider)),
        rows[1],
    );
    let selected = window.selected_setting();
    draw_settings_body(frame, window, state, theme, rows[2]);
    if detail_height > 0 {
        draw_details(frame, window, theme, rows[3]);
    }
    draw_edit_state(frame, window, theme, rows[4]);
    frame.render_widget(
        Paragraph::new(sanitize(&setting_description(window, selected)))
            .wrap(Wrap { trim: false })
            .style(theme.style(Token::Muted)),
        rows[5],
    );
    frame.render_widget(
        Paragraph::new("Enter change · Tab sections · hjkl arrows · f or \\ Search · Esc close")
            .style(theme.style(Token::Muted)),
        rows[6],
    );
    draw_action_hint(frame, window, theme, rows[7]);
    if let Some(menu) = &window.menu {
        draw_choice_menu(frame, menu, theme, &window.choice_hits);
    }
    if let Some(checks) = &window.checks {
        draw_check_menu(frame, checks, theme, &window.check_hits);
    }
    if window.confirm_discard {
        draw_discard_dialog(frame, window, theme);
    }
}

/// The provenance and effective value of the selected setting.
fn draw_details(frame: &mut Frame, window: &Window, theme: Theme, area: Rect) {
    let details = window.selected_setting().map(|entry| {
        format!(
            "Source: {}\nScope: {}\nApplies: {}\nSaved default: {}\n{}\nActive: {}",
            entry.source,
            entry.scope,
            entry.application,
            entry
                .saved
                .as_ref()
                .map(Value::to_string)
                .unwrap_or_else(|| "not saved".into()),
            entry
                .restriction
                .as_deref()
                .unwrap_or("Startup defaults take effect when the server restarts."),
            window.effective_value(entry)
        )
    });
    frame.render_widget(
        Paragraph::new(sanitize(details.as_deref().unwrap_or("")))
            .wrap(Wrap { trim: false })
            .scroll((window.detail_scroll, 0))
            .style(theme.style(Token::Muted)),
        area,
    );
}

/// The selected setting's description, its risk, or the path suggestions.
fn setting_description(window: &Window, selected: Option<&Setting>) -> String {
    if window
        .editing
        .as_ref()
        .is_some_and(|(name, _)| name == "read_only_roots")
        && !window.path_suggestions.is_empty()
    {
        return window
            .path_suggestions
            .iter()
            .take(2)
            .map(|suggestion| format!("Tab: {suggestion}"))
            .collect::<Vec<_>>()
            .join("\n");
    }
    match selected {
        Some(entry) => {
            let mut text = entry.description.clone();
            if entry.key.starts_with("git.")
                && window
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| {
                        snapshot
                            .entries
                            .iter()
                            .find(|entry| entry.key == "git.name")
                    })
                    .is_some_and(|name| window.effective_value(name).as_str() == Some(""))
            {
                text = format!("Warning: Git name is empty. Git may reject commits. {text}");
            }
            if window.changed(entry)
                && let Some(confirmation) = &entry.confirmation
            {
                text.push_str(" Risk: ");
                text.push_str(confirmation);
            }
            text
        }
        None if window.search.is_some() => {
            "No settings match. Backspace or Esc clears search.".into()
        }
        None if window.snapshot.is_none() => "Loading settings...".into(),
        None => "No settings in this section. Press / to search all settings.".into(),
    }
}

fn draw_action_hint(frame: &mut Frame, window: &Window, theme: Theme, area: Rect) {
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                "a Save",
                if window.drafts.is_empty() {
                    theme.style(Token::Teal)
                } else {
                    theme.selected()
                },
            ),
            Span::styled(
                if window.extensions_visible() {
                    " · i Install · t Toggle"
                } else if window.auth_usage_visible() {
                    " · r Refresh · Space account details"
                } else if window.catalog_visible() && window.active_section() == Some("Skills") {
                    " · Space Details · ←/→ Checkbox · Enter Toggle"
                } else if window.catalog_visible() {
                    " · Space Details · Enter/click Change"
                } else {
                    " · r Default · d Details"
                },
                theme.style(Token::Muted),
            ),
        ])),
        area,
    );
}

/// Ask whether to save, discard, or keep editing unsaved changes.
fn draw_discard_dialog(frame: &mut Frame, window: &Window, theme: Theme) {
    let dialog = crate::theme::panel_below(frame.area(), 9, crate::theme::MODAL_RESERVED_TOP);
    frame.render_widget(Clear, dialog);
    let block = Block::default()
        .title(" Unsaved edits ")
        .borders(Borders::ALL)
        .style(theme.surface())
        .border_style(theme.style(Token::Warning));
    let inner = block.inner(dialog);
    frame.render_widget(block, dialog);
    let mut lines = vec![Line::from(
        "Save changes, discard them, or continue editing?",
    )];
    for (i, label) in ["s Save", "d Discard", "c Continue editing (Esc)"]
        .iter()
        .enumerate()
    {
        lines.push(Line::styled(
            format!(
                "{} {label}",
                if i == window.exit_choice {
                    theme.marker()
                } else {
                    " "
                }
            ),
            if i == window.exit_choice {
                theme.selected()
            } else {
                theme.style(Token::Text)
            },
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn tab_line(window: &Window, theme: Theme, area: Rect) -> (Line<'static>, Vec<(usize, Rect)>) {
    let counts = window.search_counts();
    let searching = window.search.is_some();
    let mut spans = Vec::new();
    let mut hits = Vec::new();
    let mut x = area.x;
    // Seven tabs do not fit at every width. Narrow the marker and the gap
    // before dropping a label, so the last tab stays reachable.
    let needed: usize = TAB_LABELS
        .iter()
        .map(|label| label.width() + 2)
        .sum::<usize>()
        + (TAB_LABELS.len().saturating_sub(1)) * 2;
    let tight = needed > usize::from(area.width);
    for (index, label) in TAB_LABELS.iter().enumerate() {
        let active = index == window.group;
        let marker = match (active, tight) {
            (true, false) => theme.marker(),
            (false, false) => "  ",
            _ => " ",
        };
        let mut text = format!("{marker}{label}");
        if searching {
            text.push_str(&format!(" ({})", counts[index]));
        }
        let text_width = text.width() as u16;
        let available = area.width.saturating_sub(x.saturating_sub(area.x));
        if available > 0 && area.height > 0 {
            hits.push((index, Rect::new(x, area.y, text_width.min(available), 1)));
        }
        x = x.saturating_add(text_width);
        spans.push(Span::styled(
            text,
            if active {
                theme.accent()
            } else {
                theme.style(Token::Muted)
            },
        ));
        if index + 1 < TAB_LABELS.len() {
            let gap = if tight { " " } else { "  " };
            spans.push(Span::styled(gap, theme.style(Token::Muted)));
            x = x.saturating_add(gap.len() as u16);
        }
    }
    (Line::from(spans), hits)
}

fn draw_rail(frame: &mut Frame, window: &Window, theme: Theme, area: Rect) {
    window.rail_hits.borrow_mut().clear();
    let sections = window.sections();
    let capacity = usize::from(area.height.max(1));
    let mut lines = Vec::new();
    if sections.is_empty() {
        lines.push(Line::styled(
            if window.snapshot.is_none() {
                "Loading settings..."
            } else {
                "No sections"
            },
            theme.style(Token::Muted),
        ));
    }
    for (index, name) in sections.iter().enumerate().take(capacity) {
        let selected = index == window.section.min(sections.len().saturating_sub(1));
        let focused = selected && window.focus == Focus::Sections;
        lines.push(Line::styled(
            truncate(
                &format!("{}{name}", if selected { theme.marker() } else { " " }),
                usize::from(area.width),
            ),
            if focused {
                theme.selected()
            } else if selected {
                theme.style(Token::Cyan)
            } else {
                theme.style(Token::Muted)
            },
        ));
        if area.height > 0 && area.width > 0 {
            window.rail_hits.borrow_mut().push((
                index,
                Rect::new(area.x, area.y.saturating_add(index as u16), area.width, 1),
            ));
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_fields(
    frame: &mut Frame,
    window: &Window,
    state: &crate::ClientState,
    theme: Theme,
    area: Rect,
    entries: &[&Setting],
) {
    window.field_hits.borrow_mut().clear();
    if window.extensions_visible() {
        extensions::draw(frame, window, theme, area);
        return;
    }
    if window.catalog_visible() {
        catalog::draw(frame, window, theme, area);
        return;
    }
    if window.auth_usage_visible() {
        if let Some(usage) = &window.usage {
            *window.field_hits.borrow_mut() =
                crate::usage_panel::draw_embedded(frame, usage, window.selected, theme, area);
        } else {
            frame.render_widget(
                Paragraph::new("Loading account quotas...").style(theme.style(Token::Muted)),
                area,
            );
        }
        return;
    }
    let searching = window.search.is_some();
    let show_preview =
        !searching && window.group == TAB_INTERFACE && window.active_section() == Some("Interface");
    let parts = if show_preview {
        let fields =
            (entries.len().min(usize::from(u16::MAX)) as u16).min(area.height.saturating_sub(4));
        Layout::vertical([
            Constraint::Length(fields),
            Constraint::Length(4),
            Constraint::Min(0),
        ])
        .split(area)
    } else {
        Layout::vertical([Constraint::Min(1)]).split(area)
    };
    draw_field_list(frame, window, theme, parts[0], entries);
    if show_preview && parts.len() > 1 {
        draw_preview(frame, window, state, parts[1]);
    }
}

fn empty_field_message(window: &Window) -> String {
    if window.snapshot.is_none() {
        "Loading settings...".to_string()
    } else if let Some(query) = &window.search {
        format!("No settings match \"{query}\". Esc clears search.")
    } else {
        "No editable controls in this section.".to_string()
    }
}

fn styled_field_row(
    window: &Window,
    entry: &Setting,
    selected: bool,
    theme: Theme,
    width: u16,
) -> Line<'static> {
    let line = field_row(window, entry, window.search.is_some(), selected, theme);
    let style = if selected {
        theme.selected()
    } else if entry.restriction.is_some() {
        theme.style(Token::Disabled)
    } else {
        theme.style(Token::Text)
    };
    Line::styled(align_pair(&line.0, &line.1, usize::from(width)), style)
}

fn draw_field_list(
    frame: &mut Frame,
    window: &Window,
    theme: Theme,
    list_area: Rect,
    entries: &[&Setting],
) {
    let searching = window.search.is_some();
    let capacity = usize::from(list_area.height.max(1));
    let selected_index = window.selected.min(entries.len().saturating_sub(1));
    let headings = auth_headings(entries, searching);
    // Headings take rows, so scroll by visual row rather than entry index.
    let visual = |index: usize| index + headings.iter().filter(|(at, _)| *at <= index).count();
    let top_row = visual(selected_index).saturating_sub(capacity - 1);
    let mut start = 0;
    while start < selected_index && visual(start) < top_row {
        start += 1;
    }
    window.list_y.set(list_area.y);
    window.list_start.set(start);
    let mut lines = Vec::new();
    for (index, entry) in entries.iter().enumerate().skip(start) {
        if lines.len() >= capacity {
            break;
        }
        if let Some((_, heading)) = headings.iter().find(|(at, _)| *at == index) {
            lines.push(Line::styled(*heading, theme.style(Token::Muted)));
            if lines.len() >= capacity {
                break;
            }
        }
        lines.push(styled_field_row(
            window,
            entry,
            index == selected_index,
            theme,
            list_area.width,
        ));
        if list_area.width > 0 {
            window.field_hits.borrow_mut().push((
                index,
                Rect::new(
                    list_area.x,
                    list_area.y.saturating_add((lines.len() - 1) as u16),
                    list_area.width,
                    1,
                ),
            ));
        }
    }
    if entries.is_empty() {
        lines.push(Line::styled(
            empty_field_message(window),
            theme.style(Token::Muted),
        ));
    }
    frame.render_widget(Paragraph::new(lines), list_area);
}

/// The label and value columns of one settings row.
fn field_row(
    window: &Window,
    entry: &Setting,
    searching: bool,
    selected: bool,
    theme: Theme,
) -> (String, String) {
    let mut prefix = String::new();
    if searching {
        prefix.push_str(&format!(
            "{} · {} · ",
            TAB_LABELS[tab_of(entry)],
            section(&entry.key)
        ));
    }
    let marker = if selected { theme.marker() } else { " " };
    let left = format!("{marker} {prefix}{}", label(&entry.key));
    let value = window.effective_value(entry);
    let mut right = if entry.key == "tools" {
        tools_summary(&value)
    } else if entry.key.starts_with("quota.") && value.is_null() {
        "none".into()
    } else {
        setting_value_label(&entry.key, &value)
    };
    if window.changed(entry) {
        right.push_str(" [unsaved]");
    }
    if entry.restriction.is_some() && !entry.key.starts_with("auth.") {
        // Launch-only values are literally read-only; anything else is marked
        // as not applicable so a backend switch never looks blocked.
        right.push_str(if kind_of(entry) == "read-only" {
            " [read-only]"
        } else {
            " [n/a]"
        });
    }
    (left, right)
}

/// Render the actual footer with draft appearance preferences and live session data.
fn draw_preview(frame: &mut Frame, window: &Window, state: &crate::ClientState, area: Rect) {
    window.preview_area.set(Some(area));
    let preferences = window.preview_preferences(&state.preferences);
    let theme = preferences.theme();
    let mut lines = vec![Line::styled("Preview", theme.style(Token::Muted))];
    lines.extend(crate::footer::preview_rows(
        state,
        &preferences,
        usize::from(area.width),
        std::time::Instant::now(),
    ));
    frame.render_widget(Paragraph::new(lines).style(theme.canvas()), area);
}

fn checks_menu_title(
    title: &str,
    choices: usize,
    checked: usize,
    filtered: Option<usize>,
) -> String {
    match filtered {
        Some(visible) => format!("{title} ({visible}/{choices}) · {checked} selected"),
        None => format!("{title} ({choices}) · {checked} selected"),
    }
}

fn choice_row(
    text: &str,
    position: usize,
    selected: usize,
    checked: bool,
    enabled: bool,
    width: u16,
    theme: Theme,
) -> Line<'static> {
    let check = if checked { "[x]" } else { "[ ]" };
    let marker = if position == selected {
        theme.marker()
    } else {
        " "
    };
    let rendered = format!("{marker} {check} {text}");
    let style = if position == selected {
        theme.selected()
    } else if enabled {
        theme.style(Token::Text)
    } else {
        theme.style(Token::Muted)
    };
    Line::styled(truncate(&rendered, usize::from(width)), style)
}

fn draw_check_menu(
    frame: &mut Frame,
    menu: &CheckMenu,
    theme: Theme,
    hits: &std::cell::RefCell<Vec<(usize, Rect)>>,
) {
    hits.borrow_mut().clear();
    let visible = menu.visible();
    let selected = menu.selected.min(visible.len().saturating_sub(1));
    let profile = (menu.key == "tools").then(|| menu.profile().unwrap_or(ToolProfile::Custom));
    let headings = visible
        .iter()
        .filter(|index| menu.section_start(**index).is_some())
        .count();
    // Filter, optional profile header, section headings, optional note, and hint
    // are fixed rows inside the border. Grow the panel so presets never clip a
    // choice row.
    let extras = usize::from(profile.is_some()) + usize::from(!menu.note.is_empty()) + headings;
    let height = (visible.len() as u16)
        .saturating_add(7)
        .saturating_add(extras as u16)
        .max(8);
    let dialog = crate::theme::panel_below(frame.area(), height, crate::theme::MODAL_RESERVED_TOP);
    frame.render_widget(Clear, dialog);
    let title = checks_menu_title(
        &menu.title,
        menu.choices.len(),
        menu.checked_count(),
        (!menu.filter.is_empty()).then_some(visible.len()),
    );
    let block = Block::default()
        .title(format!(" {} ", sanitize(&title)))
        .borders(Borders::ALL)
        .style(theme.surface())
        .border_style(theme.style(Token::Cyan));
    let inner = block.inner(dialog);
    frame.render_widget(block, dialog);
    let mut lines = vec![Line::styled(
        truncate(
            &format!("Filter: {}", menu.filter),
            usize::from(inner.width),
        ),
        theme.style(Token::Muted),
    )];
    if let Some(profile) = profile {
        lines.push(Line::styled(
            truncate(
                &format!("Profile: {}", profile.label()),
                usize::from(inner.width),
            ),
            theme.style(Token::Cyan),
        ));
    }
    let capacity = usize::from(inner.height.saturating_sub(4 + extras as u16).max(1));
    let start = selected.saturating_sub(capacity - 1);
    let mut next_y = inner.y.saturating_add(1 + u16::from(profile.is_some()));
    if visible.is_empty() {
        lines.push(Line::styled(
            "No matching choices",
            theme.style(Token::Muted),
        ));
    }
    for (position, index) in visible.iter().enumerate().skip(start).take(capacity) {
        if let Some(heading) = menu.section_start(*index) {
            lines.push(Line::styled(heading, theme.style(Token::Muted)));
            next_y = next_y.saturating_add(1);
        }
        let choice = &menu.choices[*index];
        lines.push(choice_row(
            &display_value(choice),
            position,
            selected,
            menu.checked[*index],
            menu.row_enabled(*index),
            inner.width,
            theme,
        ));
        let row = next_y;
        next_y = next_y.saturating_add(1);
        if inner.width > 0 && row < inner.bottom() {
            hits.borrow_mut()
                .push((position, Rect::new(inner.x, row, inner.width, 1)));
        }
    }
    if !menu.note.is_empty() {
        lines.push(Line::styled(
            truncate(&menu.note, usize::from(inner.width)),
            theme.style(Token::Warning),
        ));
    }
    let hint = if menu.key == "tools" {
        "Space toggle · p profile · Enter apply · Esc cancel"
    } else {
        "Space toggle · Enter apply · Esc cancel"
    };
    lines.push(Line::styled(
        truncate(hint, usize::from(inner.width)),
        theme.style(Token::Muted),
    ));
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_choice_menu(
    frame: &mut Frame,
    menu: &ChoiceMenu,
    theme: Theme,
    hits: &std::cell::RefCell<Vec<(usize, Rect)>>,
) {
    hits.borrow_mut().clear();
    let visible = menu.visible();
    let selected = menu.selected.min(visible.len().saturating_sub(1));
    let height = (visible.len() as u16).saturating_add(6).max(7);
    let dialog = crate::theme::panel_below(frame.area(), height, crate::theme::MODAL_RESERVED_TOP);
    frame.render_widget(Clear, dialog);
    let title = if menu.filter.is_empty() {
        format!("{} ({})", menu.title, menu.choices.len())
    } else {
        format!("{} ({}/{})", menu.title, visible.len(), menu.choices.len())
    };
    let block = Block::default()
        .title(format!(" {} ", sanitize(&title)))
        .borders(Borders::ALL)
        .style(theme.surface())
        .border_style(theme.style(Token::Cyan));
    let inner = block.inner(dialog);
    frame.render_widget(block, dialog);
    let mut lines = vec![Line::styled(
        truncate(
            &format!("Filter: {}", menu.filter),
            usize::from(inner.width),
        ),
        theme.style(Token::Muted),
    )];
    let capacity = usize::from(inner.height.saturating_sub(3).max(1));
    let start = selected.saturating_sub(capacity - 1);
    let choice_y = inner.y.saturating_add(1);
    if visible.is_empty() {
        lines.push(Line::styled(
            "No matching choices",
            theme.style(Token::Muted),
        ));
    }
    for (position, index) in visible.iter().enumerate().skip(start).take(capacity) {
        let choice = &menu.choices[*index];
        let current = if menu.current == Some(*index) {
            "  current"
        } else {
            ""
        };
        let text = format!(
            "{} {}{current}",
            if position == selected {
                theme.marker()
            } else {
                " "
            },
            setting_value_label(&menu.key, choice)
        );
        lines.push(Line::styled(
            truncate(&text, usize::from(inner.width)),
            if position == selected {
                theme.selected()
            } else {
                theme.style(Token::Text)
            },
        ));
        let row = choice_y.saturating_add((position - start) as u16);
        if inner.width > 0 && row < inner.bottom() {
            hits.borrow_mut()
                .push((position, Rect::new(inner.x, row, inner.width, 1)));
        }
    }
    lines.push(Line::styled(
        "↑↓ move · Enter select · Esc back",
        theme.style(Token::Muted),
    ));
    frame.render_widget(Paragraph::new(lines), inner);
}

fn label(key: &str) -> String {
    if let Some((name, field)) = key
        .strip_prefix("skills.")
        .and_then(|key| key.rsplit_once('.'))
    {
        let label = match field {
            "enabled" => "Active",
            "invocation" => "Current invocation",
            "user_visible" => "User visible",
            _ => "Visible to agent",
        };
        return format!("{name} — {label}");
    }
    match key {
        "quota.max_processes" => "Max concurrent processes".into(),
        "quota.memory_bytes" => "Memory limit (bytes)".into(),
        "quota.cpu_millis" => "CPU limit (millicores)".into(),
        "quota.tmp_bytes" => "Temporary storage limit (bytes)".into(),
        _ => spore_protocol::settings::title(key),
    }
}

#[cfg(test)]
mod ssh_agent_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ssh_agent_enabling_requires_confirmation_but_disabling_and_reset_do_not() {
        let entry: Setting = serde_json::from_value(json!({
            "key": "sandbox_ssh_agent",
            "group": "Sandbox",
            "value": false,
            "saved": null,
            "source": "active configuration",
            "scope": "user default",
            "application": "applied by an automatic restart",
            "restriction": null,
            "choices": [false, true],
            "confirmation": "SSH agent risk",
            "kind": "boolean",
            "default": false
        }))
        .unwrap();
        assert_eq!(section(&entry.key), section("sandbox_network"));
        assert_eq!(tab_of(&entry), TAB_SANDBOX);
        let mut window = Window {
            snapshot: Some(Snapshot {
                revision: 0,
                entries: vec![entry],
            }),
            ..Default::default()
        };
        assert!(window.confirmation_messages().is_empty());
        window
            .drafts
            .insert("sandbox_ssh_agent".into(), json!(true));
        assert_eq!(window.confirmation_messages(), vec!["SSH agent risk"]);
        window.snapshot.as_mut().unwrap().entries[0].saved = Some(json!(true));
        assert!(
            window.confirmation_messages().is_empty(),
            "unchanged true is not a new grant"
        );
        for value in [json!(false), Value::Null] {
            window.drafts.insert("sandbox_ssh_agent".into(), value);
            assert!(window.confirmation_messages().is_empty());
        }
    }
}
