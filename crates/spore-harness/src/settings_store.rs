//! Private user defaults, separate from credentials and project files.
use crate::{config::Config, settings};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use spore_protocol::settings::{Snapshot, Update};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Saved {
    pub revision: u64,
    pub values: BTreeMap<String, Value>,
}
#[derive(Clone)]
pub struct Store {
    path: PathBuf,
}

/// Release the lock explicitly before closing its descriptor. A subprocess can
/// briefly inherit the open file description between fork and exec, so closing
/// only the parent's file does not necessarily release the lock.
struct SettingsLock(File);

impl Drop for SettingsLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
/// Apply one general setting change to the serialized configuration fields.
fn apply_change(
    fields: &mut serde_json::Map<String, Value>,
    config: &Config,
    defaults: &Value,
    default_models: &Value,
    key: &str,
    value: &Value,
) -> io::Result<()> {
    if let Some(key) = key.strip_prefix("skills.") {
        let (name, field) = key
            .rsplit_once('.')
            .ok_or_else(|| invalid("invalid skill setting"))?;
        let preference = fields["skills"]
            .as_object_mut()
            .ok_or_else(|| invalid("invalid skill preferences"))?
            .entry(name)
            .or_insert_with(|| {
                serde_json::to_value(
                    crate::resources::Resources::new(config.clone()).skill_preference(name),
                )
                .expect("serializable skill preference")
            });
        preference[field] = value.clone();
    } else if let Some(name) = key.strip_prefix("extensions.") {
        if !spore_protocol::extensions::NAMES.contains(&name) {
            return Err(invalid("unknown extension"));
        }
        fields["extensions"][name] = if value.is_null() {
            defaults["extensions"][name].clone()
        } else {
            value.clone()
        };
    } else if let Some(field) = key.strip_prefix("api_proxy.") {
        fields["api_proxy"][field] = if value.is_null() {
            defaults["api_proxy"][field].clone()
        } else {
            value.clone()
        };
    } else if let Some(field) = key.strip_prefix("git.") {
        if !matches!(field, "name" | "email") {
            return Err(invalid("invalid Git identity setting"));
        }
        let value = value
            .as_str()
            .map(str::trim)
            .map(|text| Value::String(text.into()))
            .unwrap_or_else(|| value.clone());
        let git = fields
            .entry("git")
            .or_insert_with(|| defaults["git"].clone());
        git[field] = value;
    } else if let Some(slot) = key.strip_prefix("default_models.") {
        let routes = fields
            .entry("default_models")
            .or_insert_with(|| default_models.clone());
        if routes.is_null() {
            *routes = default_models.clone();
        }
        routes
            .as_object_mut()
            .ok_or_else(|| invalid("invalid default models"))?
            .insert(slot.into(), value.clone());
    } else if key == "agent_backend" {
        let preset = if value.is_null() {
            Value::String("spore-regular".into())
        } else {
            value.clone()
        };
        fields.insert(key.into(), serde_json::json!({"preset":preset}));
    } else if value.is_null() {
        fields.insert(
            key.to_owned(),
            defaults.get(key).cloned().unwrap_or(Value::Null),
        );
    } else if key == "provider" && value == "openai" {
        fields.insert(key.to_owned(), Value::String("open_ai".into()));
    } else {
        fields.insert(key.to_owned(), value.clone());
    }
    Ok(())
}
/// Validate saved changes against the active launch before scheduling a restart.
pub fn validate_config_update(config: &Config, update: &Update) -> io::Result<()> {
    update.validate().map_err(invalid)?;
    updated_config(config, update).map(|_| ())
}

fn updated_config(config: &Config, update: &Update) -> io::Result<Config> {
    let default_models = serde_json::to_value(config.effective_default_models())
        .map_err(|_| invalid("configuration serialization failed"))?;
    let defaults = serde_json::to_value(Config::default())
        .map_err(|_| invalid("configuration serialization failed"))?;
    let mut values =
        serde_json::to_value(config).map_err(|_| invalid("configuration serialization failed"))?;
    let fields = values
        .as_object_mut()
        .ok_or_else(|| invalid("configuration serialization failed"))?;
    for (key, value) in &update.changes {
        if !key.starts_with("interface.") {
            apply_change(fields, config, &defaults, &default_models, key, value)?;
        }
    }
    let mut config: Config =
        serde_json::from_value(values).map_err(|_| invalid("saved configuration is invalid"))?;
    config.resolve_reasoning();
    config.validate().map_err(|message| invalid(&message))?;
    Ok(config)
}

impl Store {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    fn parent(&self) -> io::Result<&Path> {
        self.path
            .parent()
            .ok_or_else(|| invalid("settings need a parent directory"))
    }
    fn config_path(&self) -> io::Result<PathBuf> {
        Ok(crate::state::config_path(self.parent()?))
    }
    fn persisted_config(&self) -> io::Result<Option<Config>> {
        let path = self.config_path()?;
        match fs::symlink_metadata(&path) {
            Ok(_) => Config::load(&path)
                .map(Some)
                .map_err(|_| invalid("saved configuration is invalid")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
    fn lock(&self) -> io::Result<SettingsLock> {
        let parent = self.parent()?;
        if !parent.exists() {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true).truncate(false);
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        let lock = options.open(self.path.with_extension("lock"))?;
        lock.try_lock()
            .map_err(|_| invalid("settings are busy; try again"))?;
        Ok(SettingsLock(lock))
    }
    fn read(&self) -> io::Result<Saved> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Saved::default()),
            Err(e) => return Err(e),
        };
        if !file.metadata()?.is_file()
            || file.metadata()?.permissions().mode() & 0o077 != 0
            || file.metadata()?.len() > 16384
        {
            return Err(invalid("settings must be a private bounded regular file"));
        }
        let mut bytes = Vec::new();
        file.take(16385).read_to_end(&mut bytes)?;
        if bytes.len() > 16384 {
            return Err(invalid("settings file exceeds size limit"));
        }
        let mut saved: Saved = serde_json::from_slice(&bytes)
            .map_err(|_| invalid("invalid settings file; contents were not logged"))?;
        // Keep old settings.json files with the pre-rename key readable.
        if let Some(value) = saved.values.remove("max_agents") {
            saved.values.entry("max_subagents".into()).or_insert(value);
        }
        if !saved.values.is_empty() {
            Update {
                revision: saved.revision,
                changes: saved.values.clone(),
            }
            .validate()
            .map_err(invalid)?;
        }
        Ok(saved)
    }
    pub fn load(&self) -> io::Result<Saved> {
        let _lock = self.lock()?;
        self.read()
    }
    /// Write the general (non-interface) changes of an update to config.yml.
    fn save_general(&self, update: &Update, persisted: Option<&Config>) -> io::Result<()> {
        let config = match persisted {
            Some(config) => config.clone(),
            None => {
                let mut config = Config::default();
                let state_dir = self.parent()?.to_path_buf();
                if config.state_dir != state_dir {
                    config.state_dir = state_dir;
                }
                config
            }
        };
        updated_config(&config, update)?.save_yaml(&self.config_path()?)
    }
    /// Save an endpoint only through the explicit compatible-provider login flow.
    pub(crate) fn configure_compatible(&self, endpoint: &str, model: &str) -> io::Result<()> {
        spore_models::http::HttpProvider::new(
            spore_models::http::Kind::OpenAiCompatible,
            model,
            spore_models::auth::Secret::new(String::new()),
            Some(endpoint),
            None,
        )
        .map_err(|error| invalid(&error.to_string()))?;
        let changes = BTreeMap::from([
            ("provider".into(), Value::String("openai-compatible".into())),
            ("model".into(), Value::String(model.into())),
        ]);
        let _lock = self.lock()?;
        let mut saved = self.read()?;
        Update {
            revision: saved.revision,
            changes: changes.clone(),
        }
        .validate()
        .map_err(invalid)?;
        let mut changes = changes;
        changes.insert("endpoint".into(), Value::String(endpoint.into()));
        let persisted = self.persisted_config()?;
        self.save_general(
            &Update {
                revision: saved.revision,
                changes,
            },
            persisted.as_ref(),
        )?;
        saved.values.retain(|key, _| key.starts_with("interface."));
        saved.revision = saved
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("settings revision exhausted"))?;
        let mut temporary = tempfile::NamedTempFile::new_in(self.parent()?)?;
        temporary.write_all(
            &serde_json::to_vec(&saved).map_err(|_| invalid("settings serialization failed"))?,
        )?;
        temporary.as_file().sync_all()?;
        temporary.persist(&self.path).map_err(|error| error.error)?;
        File::open(self.parent()?)?.sync_all()
    }
    pub fn apply(&self, update: &Update) -> io::Result<Saved> {
        let _lock = self.lock()?;
        let mut saved = self.read()?;
        settings::authorize(update, saved.revision, true).map_err(invalid)?;
        let persisted = self.persisted_config()?;
        if update
            .changes
            .keys()
            .any(|key| !key.starts_with("interface."))
        {
            self.save_general(update, persisted.as_ref())?;
        }
        let mut values = saved.values.clone();
        for (key, value) in &update.changes {
            if !key.starts_with("interface.") {
                continue;
            }
            if value.is_null() {
                values.remove(key);
            } else {
                values.insert(key.clone(), value.clone());
            }
        }
        // Once config.yml is authoritative, settings.json keeps only interface
        // values. A legacy file without config.yml keeps general values until
        // prepare_state seeds them into YAML.
        if persisted.is_some()
            || update
                .changes
                .keys()
                .any(|key| !key.starts_with("interface."))
        {
            values.retain(|key, _| key.starts_with("interface."));
        }
        saved.revision = saved
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("settings revision exhausted"))?;
        saved.values = values;
        let mut temporary = tempfile::NamedTempFile::new_in(self.parent()?)?;
        temporary.write_all(
            &serde_json::to_vec(&saved).map_err(|_| invalid("settings serialization failed"))?,
        )?;
        temporary.as_file().sync_all()?;
        temporary.persist(&self.path).map_err(|e| e.error)?;
        File::open(self.parent()?)?.sync_all()?;
        Ok(saved)
    }
    pub fn snapshot(&self, config: &Config) -> io::Result<Snapshot> {
        let saved = self.load()?;
        let persisted = self.persisted_config()?;
        let general = persisted.as_ref().map(saved_general_values);
        let mut snapshot = settings::inventory(config);
        snapshot.revision = saved.revision;
        for entry in &mut snapshot.entries {
            if entry.key.starts_with("interface.") {
                entry.saved = saved.values.get(&entry.key).cloned();
                if let Some(value) = &entry.saved {
                    entry.value = value.clone();
                    entry.source = "saved user default".into();
                }
            } else if let Some(general) = &general {
                entry.saved = general.get(&entry.key).cloned();
                if matches!(entry.key.as_str(), "git.name" | "git.email") && entry.saved.is_none() {
                    // Removing an override means Inherit, even while the old
                    // process is still using Empty/Custom before its restart.
                    entry.value = Value::Null;
                }
            } else {
                // Legacy settings.json is still the only saved source before the
                // state config is seeded.
                entry.saved = saved.values.get(&entry.key).cloned();
            }
        }
        let credentials = crate::state::credential_store(&config.state_dir);
        for (route, id, environment) in [
            ("codex", "codex", None),
            ("claude", "claude", None),
            ("openai", "openai-api", Some("OPENAI_API_KEY")),
            (
                "openai-compatible",
                "openai-compatible",
                Some("OPENAI_COMPATIBLE_API_KEY"),
            ),
            ("anthropic", "anthropic-api", Some("ANTHROPIC_API_KEY")),
            ("opencode", "opencode", Some("OPENCODE_API_KEY")),
            ("opencode-go", "opencode-go", Some("OPENCODE_GO_API_KEY")),
            ("commandcode", "commandcode", Some("COMMAND_CODE_API_KEY")),
            (
                "commandcode-sub",
                "commandcode-sub",
                Some("COMMAND_CODE_SUB_API_KEY"),
            ),
        ] {
            let stored = credentials.accounts(id).map_err(io::Error::other)?.len();
            let from_env = environment
                .and_then(|key| std::env::var(key).ok())
                .is_some_and(|v| !v.trim().is_empty());
            let count = stored + usize::from(from_env);
            snapshot.entries.push(spore_protocol::settings::Setting {
                key: format!("auth.{route}"),
                group: spore_protocol::settings::GROUP_AUTH.into(),
                value: Value::String(
                    if route == "openai-compatible"
                        && config.provider == Some(spore_models::http::Kind::OpenAiCompatible)
                        && config.endpoint.is_some()
                    {
                        format!(
                            "endpoint configured; {count} account{} configured",
                            if count == 1 { "" } else { "s" }
                        )
                    } else {
                        format!(
                            "{count} account{} configured",
                            if count == 1 { "" } else { "s" }
                        )
                    },
                ),
                saved: None,
                source: "credential service".into(),
                scope: "user credential".into(),
                application: "Login action".into(),
                restriction: Some("Use Login; credentials are not settings values".into()),
                choices: vec![],
                confirmation: None,
                kind: "status".into(),
                description: "Credential presence only. Secrets never enter settings.".into(),
                default: Value::Null,
                max_length: 0,
                order: 900,
            });
        }
        let template_count = crate::goals::GoalTemplates::new(config.state_dir.clone())
            .list()
            .map(|goals| goals.len())
            .unwrap_or(0);
        snapshot.entries.push(spore_protocol::settings::Setting {
            key: "goals.manage".into(),
            group: spore_protocol::settings::GROUP_AI.into(),
            value: Value::String(format!("{template_count} templates")),
            saved: None,
            source: "default".into(),
            scope: "user default".into(),
            application: "Goals menu".into(),
            restriction: None,
            choices: vec![],
            confirmation: None,
            kind: "action".into(),
            description: "Select, save, edit, or delete goal templates.".into(),
            default: Value::Null,
            max_length: 0,
            order: 950,
        });
        Ok(snapshot)
    }
}

fn saved_general_values(config: &Config) -> BTreeMap<String, Value> {
    let raw = serde_json::to_value(config).unwrap_or(Value::Null);
    let mut values = BTreeMap::new();
    for key in spore_protocol::settings::CONFIG_KEYS {
        let value = match key {
            "agent_backend" => {
                serde_json::to_value(config.agent_backend.preset).expect("serializable backend")
            }
            "provider" => config
                .selected_provider()
                .map(|provider| Value::String(crate::roles::provider_name(provider).into()))
                .unwrap_or(Value::Null),
            "fallback" => config
                .fallback
                .as_ref()
                .map(|route| Value::String(route.label()))
                .unwrap_or(Value::Null),
            _ => raw.get(key).cloned().unwrap_or(Value::Null),
        };
        if !value.is_null() {
            values.insert(key.into(), value);
        }
    }
    for key in spore_protocol::api_proxy::KEYS {
        let field = key.strip_prefix("api_proxy.").expect("proxy key");
        values.insert(key.into(), raw["api_proxy"][field].clone());
    }
    for name in spore_protocol::extensions::NAMES {
        values.insert(
            format!("extensions.{name}"),
            raw["extensions"][name].clone(),
        );
    }
    for (field, value) in [("name", &config.git.name), ("email", &config.git.email)] {
        if let Some(value) = value {
            values.insert(format!("git.{field}"), Value::String(value.clone()));
        }
    }
    for (name, preference) in &config.skills {
        values.insert(
            format!("skills.{name}.enabled"),
            Value::Bool(preference.enabled),
        );
        values.insert(
            format!("skills.{name}.agent_visible"),
            Value::Bool(preference.agent_visible),
        );
        values.insert(
            format!("skills.{name}.user_visible"),
            Value::Bool(preference.user_visible),
        );
    }
    if let Some(defaults) = &config.default_models {
        let raw = serde_json::to_value(defaults).unwrap_or(Value::Null);
        for key in spore_protocol::settings::DEFAULT_MODEL_KEYS {
            let slot = key.strip_prefix("default_models.").expect("slot key");
            values.insert(key.into(), raw[slot].clone());
        }
    }
    values
}

/// Whether a launch flag sets this key, so the saved value must not apply.
fn launch_overrides(key: &str, args: &[String]) -> bool {
    let flag = format!("--{}", key.replace('_', "-"));
    let named = args.iter().any(|arg| {
        arg == &flag
            || (key == "sandbox_ssh_agent" && arg == "--no-sandbox-ssh-agent")
            || (key == "mode" && ["--act", "--ask"].contains(&arg.as_str()))
    });
    // An explicit provider must never inherit another route's saved model.
    named || (key == "model" && args.iter().any(|arg| arg == "--provider"))
}

/// Explicit launch flags and explicit config files override user defaults.
pub fn apply_defaults(config: &mut Config, args: &[String]) -> io::Result<()> {
    let explicit_route = args
        .iter()
        .any(|arg| ["--provider", "--model"].contains(&arg.as_str()));
    if explicit_route {
        config.default_model_override = true;
    } else if args.iter().any(|arg| arg == "--reasoning-effort")
        && let Some(defaults) = config.default_models.as_mut()
        && let Some(route) = [
            &mut defaults.primary,
            &mut defaults.secondary,
            &mut defaults.tertiary,
            &mut defaults.quaternary,
            &mut defaults.quinary,
            &mut defaults.senary,
            &mut defaults.septenary,
        ]
        .into_iter()
        .find_map(Option::as_mut)
    {
        route.thinking = config.reasoning_effort;
    }
    let saved = Store::new(config.state_dir.join("settings.json")).load()?;
    if args.iter().any(|arg| arg == "--config") {
        config.resolve_reasoning();
        return Ok(());
    }
    // The state config is already the launch source. Only interface values stay
    // in settings.json; they are not launch configuration fields.
    if crate::state::config_path(&config.state_dir).is_file() {
        config.resolve_reasoning();
        return Ok(());
    }
    let mut values = serde_json::to_value(&*config)
        .map_err(|_| invalid("configuration serialization failed"))?;
    for (key, value) in saved.values {
        if key.starts_with("interface.") || launch_overrides(&key, args) {
            continue;
        }
        values[&key] = if key == "provider" && value == "openai" {
            Value::String("open_ai".into())
        } else {
            value
        };
    }
    *config =
        serde_json::from_value(values).map_err(|_| invalid("saved configuration is invalid"))?;
    config.default_model_override = explicit_route;
    config.resolve_reasoning();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duplicated_descriptor_does_not_keep_a_completed_settings_operation_locked() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path().join("settings.json"));
        let lock = store.lock().unwrap();
        // A duplicate shares the open file description, as an inherited
        // descriptor does before a forked child completes exec.
        let inherited = lock.0.try_clone().unwrap();
        assert!(
            store.load().is_err(),
            "the active owner still excludes readers"
        );
        drop(lock);
        assert!(
            store.load().is_ok(),
            "a completed operation must release its lock"
        );
        // Keep the duplicate alive through the next operation.
        assert!(inherited.metadata().unwrap().is_file());
    }

    #[test]
    fn a_live_settings_operation_still_excludes_a_separate_store() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        let first = Store::new(path.clone());
        let second = Store::new(path);
        let lock = first.lock().unwrap();
        assert!(second.load().is_err());
        assert!(
            second
                .apply(&Update {
                    revision: 0,
                    changes: BTreeMap::from([("interface.colors".into(), Value::Bool(false))]),
                })
                .is_err()
        );
        drop(lock);
        assert!(
            second
                .apply(&Update {
                    revision: 0,
                    changes: BTreeMap::from([("interface.colors".into(), Value::Bool(false))]),
                })
                .is_ok()
        );
        assert_eq!(second.load().unwrap().revision, 1);
    }

    #[test]
    fn legacy_max_agents_settings_key_migrates_to_max_subagents() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        std::fs::write(&path, br#"{"revision":3,"values":{"max_agents":4}}"#).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let saved = Store::new(path).load().unwrap();
        assert_eq!(saved.revision, 3);
        assert_eq!(saved.values.get("max_subagents"), Some(&Value::from(4)));
        assert!(!saved.values.contains_key("max_agents"));
    }
}
