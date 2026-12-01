//! Saved-settings bridge: drafts, effective values, and the save request.
//!
//! A draft holds only changed keys. Saving sends one `Update` with the current
//! revision, so a stale panel cannot overwrite newer settings.

use crate::settings::{Effect, Window, kind_of, tab_of};
use serde_json::Value;
use spore_protocol::settings::{QUOTA_FIELDS, Setting, Snapshot, Update};
use std::collections::BTreeMap;

impl Window {
    pub fn load(&mut self, mut snapshot: Snapshot) {
        if let Some(quota) = snapshot
            .entries
            .iter()
            .find(|entry| entry.key == "quota")
            .cloned()
        {
            let backend = snapshot
                .entries
                .iter()
                .find(|entry| entry.key == "backend")
                .and_then(|entry| entry.value.as_str())
                .unwrap_or("configured");
            let fields = QUOTA_FIELDS
                .iter()
                .enumerate()
                .map(|(index, field)| {
                    let mut entry = quota.clone();
                    entry.key = format!("quota.{field}");
                    entry.kind = "quota-number".into();
                    entry.value = quota.value[*field].clone();
                    entry.saved = quota.saved.as_ref().map(|value| value[*field].clone());
                    entry.default = quota.default[*field].clone();
                    entry.order = quota.order.saturating_add(index as u32);
                    entry.max_length = 20;
                    entry.choices.clear();
                    entry.description = format!(
                        "Tool-execution resource limit for the {backend} backend, not a model or provider quota. Clear the value to remove this limit."
                    );
                    entry
                })
                .collect::<Vec<_>>();
            snapshot.entries.extend(fields);
        }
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
    /// Keep UI-only quota rows out of the protocol and preserve untouched limits.
    pub(super) fn merge_quota_changes(&self, changes: &mut BTreeMap<String, Value>) {
        if !changes.keys().any(|key| key.starts_with("quota.")) {
            return;
        }
        let mut quota = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.entries.iter().find(|entry| entry.key == "quota"))
            .and_then(|entry| entry.saved.as_ref().unwrap_or(&entry.value).as_object())
            .cloned()
            .unwrap_or_default();
        for field in QUOTA_FIELDS {
            let key = format!("quota.{field}");
            if let Some(value) = changes
                .remove(&key)
                .or_else(|| self.drafts.get(&key).cloned())
            {
                if value.is_null() {
                    quota.remove(field);
                } else {
                    quota.insert(field.into(), value);
                }
            }
        }
        changes.insert("quota".into(), Value::Object(quota));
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
        self.merge_quota_changes(&mut changes);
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
