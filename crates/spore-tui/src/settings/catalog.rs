//! Inline tool and skill catalogs. All changes use the existing settings path.
use super::*;

pub(super) struct Row<'a> {
    pub entry: &'a Setting,
    pub tool: Option<String>,
}

impl Row<'_> {
    fn group(&self) -> &str {
        if let Some(tool) = self.tool.as_deref() {
            if MINIMAL_TOOL_CHOICES.contains(&tool) {
                "Core tools"
            } else {
                "Optional tools"
            }
        } else if skill_name(&self.entry.key).is_some() {
            &self.entry.source
        } else {
            "Configuration"
        }
    }
    fn name(&self) -> String {
        self.tool
            .as_deref()
            .or_else(|| skill_name(&self.entry.key))
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if self.entry.key == "tools" {
                    "Profile".into()
                } else {
                    label(&self.entry.key)
                }
            })
    }
}

impl Window {
    pub(super) fn activate_entry(&mut self, entry: Setting) -> Effect {
        if entry.key.starts_with("auth.") {
            if let Some(provider) = entry
                .key
                .strip_prefix("auth.")
                .filter(|provider| spore_protocol::providers::is_known(provider))
            {
                return Effect::Accounts(provider.into());
            }
            return Effect::Login;
        }
        if let Some(reason) = &entry.restriction {
            self.message = reason.clone();
            return Effect::None;
        }
        if matches!(entry.key.as_str(), "provider" | "model" | "pinned_model")
            || spore_protocol::settings::DEFAULT_MODEL_KEYS.contains(&entry.key.as_str())
            || entry.key == "api_proxy.provider_model"
        {
            return Effect::Models;
        }
        let value = self.effective_value(&entry);
        let kind = self.kind_of_key(&entry.key).to_owned();
        if kind == "boolean" {
            self.drafts
                .insert(entry.key, Value::Bool(!value.as_bool().unwrap_or(false)));
            return self.apply();
        }
        if !choices_of(&entry).is_empty() {
            if kind == "list" {
                self.open_check_choices(&entry, &value);
            } else {
                self.open_choices(&entry, &value);
            }
            return Effect::None;
        }
        let mut editor = Editor::default();
        let text = match (kind.as_str(), &value) {
            ("list", Value::Array(items)) => items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(","),
            (_, Value::String(text)) => text.clone(),
            (_, Value::Number(number)) => number.to_string(),
            _ => String::new(),
        };
        for c in text.chars() {
            editor.insert(c);
        }
        self.editing = Some((entry.key.clone(), editor));
        if entry.key == "read_only_roots" {
            self.refresh_path_suggestions();
        }
        Effect::None
    }

    pub(super) fn catalog_visible(&self) -> bool {
        self.search.is_none()
            && self.group == 2
            && matches!(self.active_section(), Some("Tools" | "Skills"))
    }

    pub(super) fn catalog_rows(&self) -> Vec<Row<'_>> {
        let mut rows = Vec::new();
        for entry in self.entries() {
            if entry.key.ends_with(".agent_visible")
                || entry.key.ends_with(".user_visible")
                || entry.key.ends_with(".invocation")
            {
                continue;
            }
            if entry.key == "tools" {
                rows.push(Row { entry, tool: None });
                for choice in choices_of(entry) {
                    if let Some(name) = choice.as_str() {
                        rows.push(Row {
                            entry,
                            tool: Some(name.into()),
                        });
                    }
                }
            } else {
                rows.push(Row { entry, tool: None });
            }
        }
        if self.active_section() == Some("Skills") {
            rows.sort_by(|left, right| {
                alphabetical(left.group(), right.group())
                    .then_with(|| alphabetical(&left.name(), &right.name()))
                    .then_with(|| left.entry.key.cmp(&right.entry.key))
            });
        }
        rows
    }

    fn skill_invocation(&self, entry: &Setting) -> Option<&Setting> {
        let name = skill_name(&entry.key)?;
        self.snapshot
            .as_ref()?
            .entries
            .iter()
            .find(|item| item.key == format!("skills.{name}.invocation"))
    }

    fn skill_visibility(&self, entry: &Setting, field: &str) -> bool {
        let Some(name) = skill_name(&entry.key) else {
            return false;
        };
        let enabled = self.effective_value(entry).as_bool() == Some(true);
        enabled
            && self
                .snapshot
                .as_ref()
                .and_then(|snapshot| {
                    snapshot
                        .entries
                        .iter()
                        .find(|item| item.key == format!("skills.{name}.{field}"))
                })
                .map(|item| self.effective_value(item).as_bool() == Some(true))
                .unwrap_or(field == "user_visible")
    }

    fn toggle_skill_visibility(&mut self, entry: Setting, field: &str) -> Effect {
        let Some(name) = skill_name(&entry.key) else {
            return Effect::None;
        };
        let key = format!("skills.{name}.{field}");
        let restriction = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.entries.iter().find(|item| item.key == key))
            .and_then(|item| item.restriction.clone())
            .or(entry.restriction.clone());
        if let Some(reason) = restriction {
            self.message = reason;
            return Effect::None;
        }
        let next = !self.skill_visibility(&entry, field);
        if next && self.effective_value(&entry).as_bool() != Some(true) {
            let other = if field == "agent_visible" {
                "user_visible"
            } else {
                "agent_visible"
            };
            self.drafts
                .insert(format!("skills.{name}.{other}"), Value::Bool(false));
            self.drafts.insert(entry.key.clone(), Value::Bool(true));
        }
        self.drafts.insert(key, Value::Bool(next));
        self.apply()
    }

    pub(super) fn catalog_click(&mut self, column: u16, row: u16) -> Option<Effect> {
        if !self.catalog_visible() || self.saving || self.confirm_discard || self.editing.is_some()
        {
            return None;
        }
        let index = hit_at(&self.field_hits, column, row)?;
        let rows = self.catalog_rows();
        let entry = rows.get(index)?.entry.clone();
        skill_name(&entry.key)?;
        let rect = self
            .field_hits
            .borrow()
            .iter()
            .find(|(i, _)| *i == index)?
            .1;
        self.selected = index;
        self.focus = Focus::Fields;
        let (agent, user) = column_widths(usize::from(rect.width));
        let start = rect.x + rect.width.saturating_sub((agent + user) as u16);
        if column < start {
            return Some(Effect::None);
        }
        self.catalog_column = usize::from(column >= start + agent as u16);
        Some(self.toggle_skill_visibility(
            entry,
            if self.catalog_column == 0 {
                "agent_visible"
            } else {
                "user_visible"
            },
        ))
    }

    pub(super) fn select_tool_profile(&mut self, choice: &Value) -> Effect {
        let profile = match choice.as_str() {
            Some("Default") => ToolProfile::Default,
            Some("Minimal") => ToolProfile::Minimal,
            Some("Custom") => {
                self.message = "Custom profile: toggle individual tool checkboxes below.".into();
                return Effect::None;
            }
            _ => return Effect::None,
        };
        let entry = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.entries.iter().find(|entry| entry.key == "tools"))
            .cloned();
        let Some(entry) = entry else {
            return Effect::None;
        };
        if let Some(reason) = entry.restriction {
            self.message = reason;
            return Effect::None;
        }
        self.drafts.insert(
            "tools".into(),
            Value::Array(
                profile
                    .tools()
                    .iter()
                    .map(|name| Value::String((*name).into()))
                    .collect(),
            ),
        );
        self.apply()
    }

    pub(super) fn selected_setting(&self) -> Option<&Setting> {
        if self.catalog_visible() {
            self.catalog_rows().get(self.selected).map(|row| row.entry)
        } else {
            self.entries().get(self.selected).copied()
        }
    }

    pub(super) fn catalog_key(&mut self, key: KeyEvent) -> Option<Effect> {
        if !self.catalog_visible() || self.focus != Focus::Fields || !key.modifiers.is_empty() {
            return None;
        }
        let rows = self.catalog_rows();
        let row = rows.get(self.selected)?;
        let entry = row.entry.clone();
        let tool = row.tool.clone();
        let id = tool.clone().unwrap_or_else(|| entry.key.clone());
        match key.code {
            KeyCode::Char(' ') => {
                if !self.catalog_expanded.remove(&id) {
                    self.catalog_expanded.insert(id);
                }
                Some(Effect::None)
            }
            KeyCode::Char('v')
                if entry.key.starts_with("skills.") && entry.key.ends_with(".enabled") =>
            {
                Some(self.toggle_skill_visibility(entry, "agent_visible"))
            }
            KeyCode::Left | KeyCode::Right if skill_name(&entry.key).is_some() => {
                self.catalog_column = usize::from(key.code == KeyCode::Right);
                Some(Effect::None)
            }
            KeyCode::Char('u') if skill_name(&entry.key).is_some() => {
                Some(self.toggle_skill_visibility(entry, "user_visible"))
            }
            KeyCode::Char('p') if entry.key == "tools" => {
                if let Some(reason) = &entry.restriction {
                    self.message = reason.clone();
                    return Some(Effect::None);
                }
                self.open_check_choices(&entry, &self.effective_value(&entry));
                let mut checks = self.checks.take()?;
                checks.cycle_profile();
                self.drafts
                    .insert(entry.key, Value::Array(checks.apply_values()));
                self.message = checks.note;
                Some(self.apply())
            }
            KeyCode::Enter => {
                if skill_name(&entry.key).is_some() {
                    return Some(self.toggle_skill_visibility(
                        entry,
                        if self.catalog_column == 0 {
                            "agent_visible"
                        } else {
                            "user_visible"
                        },
                    ));
                }
                if entry.key == "tools" && tool.is_none() {
                    if let Some(reason) = entry.restriction {
                        self.message = reason;
                        return Some(Effect::None);
                    }
                    let current = ToolProfile::from_tools(
                        self.effective_value(&entry)
                            .as_array()
                            .map(Vec::as_slice)
                            .unwrap_or(&[]),
                    );
                    self.menu = Some(ChoiceMenu {
                        key: "tools.profile".into(),
                        title: "Tool profile".into(),
                        choices: vec![
                            Value::String("Default".into()),
                            Value::String("Minimal".into()),
                            Value::String("Custom".into()),
                        ],
                        selected: match current {
                            ToolProfile::Default => 0,
                            ToolProfile::Minimal => 1,
                            ToolProfile::Custom => 2,
                        },
                        filter: String::new(),
                        current: Some(match current {
                            ToolProfile::Default => 0,
                            ToolProfile::Minimal => 1,
                            ToolProfile::Custom => 2,
                        }),
                    });
                    self.menu.as_mut().unwrap().focus_current();
                    return Some(Effect::None);
                }
                if let Some(tool) = tool {
                    if let Some(reason) = &entry.restriction {
                        self.message = reason.clone();
                        return Some(Effect::None);
                    }
                    self.open_check_choices(&entry, &self.effective_value(&entry));
                    let mut checks = self.checks.take()?;
                    let index = choice_index(&checks.choices, &tool)?;
                    checks.toggle(index);
                    let value = Value::Array(checks.apply_values());
                    self.drafts.insert(entry.key, value);
                    if !checks.note.is_empty() {
                        self.message = checks.note;
                    }
                    Some(self.apply())
                } else {
                    Some(self.activate_entry(entry))
                }
            }
            // A catalog row is not a separate persisted setting. Reset its
            // backing setting, never an index into the flattened row list.
            KeyCode::Char('r') => {
                if entry.restriction.is_none() {
                    self.drafts.insert(entry.key, Value::Null);
                    self.message = "Restore default ready. Press a to save it.".into();
                }
                Some(Effect::None)
            }
            _ => None,
        }
    }
}

fn tool_description(name: &str) -> &'static str {
    match name {
        "read" => "Read files and list directories without changing them.",
        "write" => "Create or replace a file. File permissions and approval policy still apply.",
        "edit" => "Apply exact replacements to previously read file ranges.",
        "bash" => "Run shell commands inside the configured execution boundary.",
        "jobs" => "Start, inspect, await, or cancel managed commands.",
        "discover_tools" => {
            "Discover optional tool schemas. Discovery does not grant execution permission."
        }
        "checks" => "Run configured project checks.",
        "resources" => "Discover and read configured resources and skill content.",
        "search" => "Search workspace content.",
        "ast_search" => "Search source code by syntax structure.",
        "lsp" => "Inspect language-server symbols, diagnostics, and navigation results.",
        "debugger" => "Inspect a program through the configured debugger.",
        "browser" => "Interact with browser pages under the configured access policy.",
        "code_worker" => "Run a bounded coding task with a worker.",
        "delegate" => "Delegate work to a configured agent.",
        "ask_user_question" => "Ask the user a structured question with selectable answers.",
        "todo" => "Track the current task list and progress.",
        "runtime_contract" => "Inspect the active runtime contract and tool constraints.",
        "mcp" => {
            "Use configured Model Context Protocol services. Each call still needs authorization."
        }
        "web_search" => "Search the web under the configured network policy.",
        "url_context" => "Retrieve context from a URL under the configured network policy.",
        _ => "Optional tool. The configured sandbox, grants, and approval policy still apply.",
    }
}

/// Case-insensitive ascending comparison that ignores leading symbols.
fn alphabetical(left: &str, right: &str) -> std::cmp::Ordering {
    let normalize = |text: &str| text.trim().to_lowercase();
    normalize(left).cmp(&normalize(right))
}

fn column_widths(width: usize) -> (usize, usize) {
    if width >= 42 { (16, 12) } else { (5, 5) }
}

fn catalog_pair(left: &str, right: &str, width: usize) -> String {
    let right = truncate(right, width);
    let left = truncate(left, width.saturating_sub(right.width() + 1));
    let gap = width.saturating_sub(left.width() + right.width());
    format!("{left}{}{right}", " ".repeat(gap))
}

fn checkbox(checked: bool) -> &'static str {
    if checked { "[x]" } else { "[ ]" }
}

fn skill_name(key: &str) -> Option<&str> {
    key.strip_prefix("skills.")?.strip_suffix(".enabled")
}

pub(super) fn draw(frame: &mut Frame, window: &Window, theme: Theme, area: Rect) {
    let rows = window.catalog_rows();
    let selected = window.selected.min(rows.len().saturating_sub(1));
    let width = usize::from(area.width);
    let mut lines = Vec::new();
    if window.active_section() == Some("Skills") {
        lines.push(Line::styled(
            "Next-launch visibility · Space: details and current access",
            theme.style(Token::Muted),
        ));
        lines.push(Line::default());
    }
    let mut hits = Vec::new();
    let mut selected_line = 0;
    let mut selected_end = 0;
    let mut heading = String::new();
    for (index, row) in rows.iter().enumerate() {
        let entry = row.entry;
        let name = row.tool.as_deref().or_else(|| skill_name(&entry.key));
        let group = if let Some(tool) = row.tool.as_deref() {
            if MINIMAL_TOOL_CHOICES.contains(&tool) {
                "Core tools"
            } else {
                "Optional tools"
            }
        } else if skill_name(&entry.key).is_some() {
            entry.source.as_str()
        } else {
            "Configuration"
        };
        if group != heading {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::styled(group.to_string(), theme.style(Token::Muted)));
            heading = group.into();
            if skill_name(&entry.key).is_some() {
                let (agent, user) = column_widths(width);
                let labels = if width >= 42 {
                    ("Agent visible", "User visible")
                } else {
                    ("AI", "User")
                };
                lines.push(Line::styled(
                    catalog_pair(
                        "  Name",
                        &format!("{:<agent$}{:<user$}", labels.0, labels.1),
                        width,
                    ),
                    theme.style(Token::Muted),
                ));
            }
        }
        let value = window.effective_value(entry);
        let mut status = if let Some(tool) = row.tool.as_deref() {
            if value
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(tool)))
            {
                "[x]".to_string()
            } else {
                "[ ]".to_string()
            }
        } else if skill_name(&entry.key).is_some() {
            let (agent, user) = column_widths(width);
            format!(
                "{:<agent$}{:<user$}",
                checkbox(window.skill_visibility(entry, "agent_visible")),
                checkbox(window.skill_visibility(entry, "user_visible"))
            )
        } else if entry.key == "tools" {
            format!("{}  [select]", tools_summary(&value))
        } else {
            setting_value_label(&entry.key, &value)
        };
        let next_launch = if skill_name(&entry.key).is_some() {
            format!(
                "Agent visible: {} · User visible: {}",
                checkbox(window.skill_visibility(entry, "agent_visible")),
                checkbox(window.skill_visibility(entry, "user_visible"))
            )
        } else {
            status.clone()
        };
        if entry.restriction.is_some() {
            status.push_str(" · Unavailable");
        }
        let visibility_changed = skill_name(&entry.key).is_some_and(|name| {
            window.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.entries.iter().any(|item| {
                    (item.key == format!("skills.{name}.agent_visible")
                        || item.key == format!("skills.{name}.user_visible"))
                        && window.changed(item)
                })
            })
        });
        let changed = window.changed(entry) || visibility_changed;
        if index == selected {
            selected_line = lines.len();
        }
        hits.push((index, lines.len()));
        let mut title = name.map(str::to_owned).unwrap_or_else(|| {
            if entry.key == "tools" {
                "Profile".into()
            } else {
                label(&entry.key)
            }
        });
        if changed {
            title.push_str(" *");
        }
        if index == selected && skill_name(&entry.key).is_some() {
            // Keep the focused checkbox visible for keyboard users.
            let (agent, user) = column_widths(width);
            let checked = checkbox(window.skill_visibility(
                entry,
                if window.catalog_column == 0 {
                    "agent_visible"
                } else {
                    "user_visible"
                },
            ));
            let other = checkbox(window.skill_visibility(
                entry,
                if window.catalog_column == 0 {
                    "user_visible"
                } else {
                    "agent_visible"
                },
            ));
            status = if window.catalog_column == 0 {
                format!("{:<agent$}{:<user$}", format!(">{checked}"), other)
            } else {
                format!("{:<agent$}{:<user$}", other, format!(">{checked}"))
            };
        }
        lines.push(Line::styled(
            catalog_pair(
                &format!(
                    "{} {title}",
                    if index == selected {
                        theme.marker()
                    } else {
                        " "
                    }
                ),
                &status,
                width,
            ),
            if index == selected {
                theme.selected()
            } else {
                theme.style(Token::Text)
            },
        ));
        let id = row.tool.as_deref().unwrap_or(&entry.key);
        if window.catalog_expanded.contains(id) {
            let description = row
                .tool
                .as_deref()
                .map(tool_description)
                .unwrap_or(&entry.description);
            let preferences = if skill_name(&entry.key).is_some() {
                format!(
                    "\nNext launch: {next_launch}. Frontmatter can restrict agent invocation.\nCurrent invocation: {}.\nInvocation controls do not block file reads; sandbox and approval rules govern those.",
                    window
                        .skill_invocation(entry)
                        .and_then(|access| access.value.as_str())
                        .unwrap_or("unknown")
                )
            } else {
                String::new()
            };
            let text = format!(
                "{description}{preferences}\nSource: {} · Applies: {}\n{}",
                entry.source,
                entry.application,
                entry
                    .restriction
                    .as_deref()
                    .unwrap_or("Sandbox and approval policy remain in force.")
            );
            // Wrap before scrolling so selection and pointer targets use the
            // actual visual rows, including expanded descriptions.
            for line in text.lines() {
                let mut text = String::new();
                let mut columns = 0;
                for c in sanitize(line).chars() {
                    let size = c.width().unwrap_or(0);
                    if columns + size > width.saturating_sub(4).max(1) && !text.is_empty() {
                        lines.push(Line::styled(
                            format!("    {text}"),
                            theme.style(Token::Muted),
                        ));
                        text.clear();
                        columns = 0;
                    }
                    text.push(c);
                    columns += size;
                }
                lines.push(Line::styled(
                    format!("    {text}"),
                    theme.style(Token::Muted),
                ));
            }
        }
        if index == selected {
            selected_end = lines.len();
        }
    }
    let start = selected_end
        .saturating_sub(usize::from(area.height))
        .min(selected_line);
    window.list_y.set(area.y);
    window.list_start.set(0);
    *window.field_hits.borrow_mut() = hits
        .into_iter()
        .filter_map(|(index, y)| {
            let y = y.checked_sub(start)?;
            (y < usize::from(area.height) && area.width > 0)
                .then_some((index, Rect::new(area.x, area.y + y as u16, area.width, 1)))
        })
        .collect();
    frame.render_widget(
        Paragraph::new(
            lines
                .into_iter()
                .skip(start)
                .take(usize::from(area.height))
                .collect::<Vec<_>>(),
        ),
        area,
    );
}
