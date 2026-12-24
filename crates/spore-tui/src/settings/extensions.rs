//! The extension catalog exposes installation separately from saved enablement.
use super::*;
use ratatui::widgets::{Cell, Row, Table};

pub(super) const KEYS: [&str; 2] = ["extensions.typst", "extensions.ouro"];
const NAMES: [&str; 2] = ["Typst", "Ouro"];

impl Window {
    pub(super) fn extensions_visible(&self) -> bool {
        self.group == TAB_EXTENSIONS && self.search.is_none()
    }

    fn extension_installed(&self, key: &str) -> bool {
        self.snapshot
            .as_ref()
            .and_then(|snapshot| {
                snapshot
                    .entries
                    .iter()
                    .find(|entry| entry.key == format!("{key}.installed"))
            })
            .and_then(|entry| entry.value.as_bool())
            .unwrap_or(false)
    }

    pub(super) fn extensions_key(&mut self, key: KeyEvent) -> Option<Effect> {
        if !self.extensions_visible() || !key.modifiers.is_empty() {
            return None;
        }
        match key.code {
            KeyCode::Char('j') => self.move_selection(1),
            KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Char('i' | 't') if self.focus == Focus::Fields => {
                let Some(entry) = self.selected_setting().cloned() else {
                    self.message = "Loading extension settings...".into();
                    return Some(Effect::None);
                };
                if key.code == KeyCode::Char('t') {
                    return Some(self.activate_entry(entry));
                }
                if self.extension_installed(&entry.key) {
                    self.message = format!(
                        "{} is already installed.",
                        NAMES[KEYS.iter().position(|key| *key == entry.key)?]
                    );
                } else if let Some(reason) = entry.restriction {
                    self.message = reason;
                } else {
                    self.saving = true;
                    self.message = "Installing extension...".into();
                    return Some(Effect::InstallExtension(
                        entry.key.trim_start_matches("extensions.").to_owned(),
                    ));
                }
            }
            // Default and Installed are display-only. Only t edits Enabled.
            KeyCode::Enter if self.focus == Focus::Sections => return None,
            KeyCode::Enter | KeyCode::Char(' ' | 'r') => {}
            _ => return None,
        }
        Some(Effect::None)
    }
}

fn indicator(value: bool, ascii: bool) -> &'static str {
    match (value, ascii) {
        (true, true) => "[x]",
        (false, true) => "[ ]",
        (true, false) => "✓",
        (false, false) => "X",
    }
}

pub(super) fn draw(frame: &mut Frame, window: &Window, theme: Theme, area: Rect) {
    let entries = window.entries();
    let rows = entries.iter().enumerate().map(|(index, entry)| {
        let name = NAMES[KEYS.iter().position(|key| *key == entry.key).unwrap()];
        let description: String = sanitize(&entry.description).chars().take(80).collect();
        Row::new(vec![
            Cell::from(name),
            Cell::from(description),
            Cell::from(indicator(
                entry.default.as_bool() == Some(true),
                theme.ascii,
            )),
            Cell::from(indicator(
                window.extension_installed(&entry.key),
                theme.ascii,
            )),
            Cell::from(indicator(
                window.effective_value(entry).as_bool() == Some(true),
                theme.ascii,
            )),
        ])
        .style(
            if index == window.selected && window.focus == Focus::Fields {
                theme.selected()
            } else {
                theme.style(Token::Text)
            },
        )
    });
    let table = Table::new(
        rows,
        [
            Constraint::Length(6),
            Constraint::Min(0),
            Constraint::Length(7),
            Constraint::Length(9),
            Constraint::Length(7),
        ],
    )
    .column_spacing(1)
    .header(
        Row::new(["Name", "Description", "Default", "Installed", "Enabled"])
            .style(theme.style(Token::Muted)),
    );
    frame.render_widget(table, area);
    window.list_y.set(area.y.saturating_add(1));
    window.list_start.set(0);
    for index in 0..entries
        .len()
        .min(usize::from(area.height.saturating_sub(1)))
    {
        window.field_hits.borrow_mut().push((
            index,
            Rect::new(
                area.x,
                area.y.saturating_add(1 + index as u16),
                area.width,
                1,
            ),
        ));
    }
    if entries.is_empty() && area.height > 1 {
        frame.render_widget(
            Paragraph::new(if window.snapshot.is_none() {
                "Loading extension settings..."
            } else {
                "No extension settings available."
            })
            .style(theme.style(Token::Muted)),
            Rect::new(
                area.x,
                area.y.saturating_add(1),
                area.width,
                area.height.saturating_sub(1),
            ),
        );
    }
}
