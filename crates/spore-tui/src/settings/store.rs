//! Saved-settings bridge: drafts, effective values, and the save request.
//!
//! A draft holds only changed keys. Saving sends one `Update` with the current
//! revision, so a stale panel cannot overwrite newer settings.

use crate::settings::{Effect, Window, kind_of, tab_of};
use serde_json::Value;
use spore_protocol::settings::{Setting, Snapshot, Update};

impl Window {
    pub fn load(&mut self, snapshot: Snapshot) {
        self.snapshot = Some(snapshot);
        self.drafts.clear();
        self.saving = false;
        if self.message.is_empty() {
            self.message =
                "Loaded. Startup defaults do not change the current model or active sandbox."
                    .into();
        }
    }
    pub(super) fn value_of<'a>(&'a self, entry: &'a Setting) -> &'a Value {
        self.drafts
            .get(&entry.key)
            .or(entry.saved.as_ref())
            .unwrap_or(&entry.value)
    }
    /// Replace an obviously mismatched Interface default (for example a
    /// boolean where an enum is expected) without overriding a saved value or
    /// an in-progress draft.
    pub(super) fn effective_value(&self, entry: &Setting) -> Value {
        if self.drafts.contains_key(&entry.key) || entry.saved.is_some() {
            return self.value_of(entry).clone();
        }
        let value = self.value_of(entry).clone();
        if !entry.key.starts_with("interface.") {
            return value;
        }
        let compatible = match kind_of(entry) {
            "boolean" => value.is_boolean(),
            "enum" | "text" => value.is_string(),
            "list" => value.is_array(),
            "number" => value.is_number(),
            _ => true,
        };
        if compatible {
            value
        } else {
            spore_protocol::settings::default_value(&entry.key)
        }
    }
    pub(super) fn kind_of_key(&self, key: &str) -> &str {
        if key.starts_with("interface.") {
            return spore_protocol::settings::kind(key);
        }
        self.snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.entries.iter().find(|entry| entry.key == key))
            .map(|entry| entry.kind.as_str())
            .unwrap_or("text")
    }
    pub(super) fn changed(&self, entry: &Setting) -> bool {
        self.drafts
            .get(&entry.key)
            .is_some_and(|value| value != entry.saved.as_ref().unwrap_or(&entry.value))
    }
    /// Number of unsaved changes in one protocol group.
    pub fn changed_count(&self, group: usize) -> usize {
        self.snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .entries
                    .iter()
                    .filter(|entry| tab_of(entry) == group && self.changed(entry))
                    .count()
            })
            .unwrap_or(0)
    }
    pub(super) fn apply(&mut self) -> Effect {
        if self.drafts.is_empty() {
            return Effect::None;
        }
        // Risk text stays visible in the description/message instead of
        // interrupting the save with a separate review modal.
        let risks = self.confirmation_messages();
        if !risks.is_empty() {
            self.message = format!("Risk: {}", risks.join(" "));
        }
        let mut changes = self.drafts.clone();
        if changes
            .keys()
            .any(|key| spore_protocol::settings::DEFAULT_MODEL_KEYS.contains(&key.as_str()))
            && let Some(snapshot) = &self.snapshot
            && snapshot
                .entries
                .iter()
                .any(|entry| entry.key == "default_models" && entry.value.is_null())
        {
            // Materialize all four displayed defaults when migrating legacy or
            // command-line routes, rather than losing untouched slots.
            for entry in &snapshot.entries {
                if spore_protocol::settings::DEFAULT_MODEL_KEYS.contains(&entry.key.as_str()) {
                    changes
                        .entry(entry.key.clone())
                        .or_insert_with(|| self.effective_value(entry));
                }
            }
        }
        self.saving = true;
        self.confirm_discard = false;
        Effect::Apply(Update {
            revision: self.snapshot.as_ref().map(|s| s.revision).unwrap_or(0),
            changes,
        })
    }
    /// Send the drafts again after the snapshot was reloaded.
    pub fn resave(&mut self) -> Option<Update> {
        match self.apply() {
            Effect::Apply(update) => Some(update),
            _ => None,
        }
    }
}
