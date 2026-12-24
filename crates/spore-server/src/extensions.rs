//! Connection-local provisioning. Only the executable host enables startup installs.
use spore_harness::config::Config;
use std::collections::HashMap;
use tokio::task::{AbortHandle, Id, JoinSet};

pub(crate) fn allowed(config: &Config) -> Result<(), &'static str> {
    if config.read_only_host() || config.mode != spore_policy::Mode::Act {
        return Err("Extension installation requires a writable ACT session.");
    }
    if !config.web_network {
        return Err("Extension installation is disabled because web network access is off.");
    }
    if config.script.is_some() {
        return Err("Scripted sessions do not install extensions.");
    }
    Ok(())
}

struct Pending {
    name: String,
    request: Option<String>,
    abort: AbortHandle,
}
pub(crate) struct Completion {
    pub name: String,
    pub request: Option<String>,
    pub result: std::io::Result<()>,
}
#[derive(Default)]
pub(crate) struct Control {
    jobs: JoinSet<std::io::Result<()>>,
    pending: HashMap<Id, Pending>,
}
impl Control {
    pub fn start(
        &mut self,
        config: &Config,
        name: &str,
        request: Option<String>,
    ) -> Result<(), String> {
        if !spore_protocol::extensions::NAMES.contains(&name) {
            return Err("Unknown extension.".into());
        }
        allowed(config).map_err(str::to_owned)?;
        if self.pending.values().any(|job| job.name == name) {
            return Err(format!("{name} installation is already in progress."));
        }
        let workspace = config.workspace.clone();
        let executable = name.to_owned();
        let abort = self.jobs.spawn(async move {
            spore_harness::extensions::install(&executable, &workspace).await
        });
        self.pending.insert(
            abort.id(),
            Pending {
                name: name.into(),
                request,
                abort,
            },
        );
        Ok(())
    }
    pub fn startup(&mut self, config: &Config) {
        if allowed(config).is_err() {
            return;
        }
        for name in spore_protocol::extensions::NAMES {
            if config.extensions.enabled(name)
                && !spore_harness::extensions::installed(name, &config.workspace)
            {
                let _ = self.start(config, name, None);
            }
        }
    }
    pub fn cancel_disabled(&self, changes: &std::collections::BTreeMap<String, serde_json::Value>) {
        for job in self.pending.values() {
            if changes.get("mode").and_then(serde_json::Value::as_str) == Some("ask")
                || changes.get("web_network") == Some(&serde_json::Value::Bool(false))
                || (job.request.is_none()
                    && changes.get(&format!("extensions.{}", job.name))
                        == Some(&serde_json::Value::Bool(false)))
            {
                job.abort.abort();
            }
        }
    }
    pub fn pending(&self) -> bool {
        !self.jobs.is_empty()
    }
    pub async fn stop(&mut self) {
        self.jobs.shutdown().await;
        self.pending.clear();
    }
    pub async fn next(&mut self) -> Option<Completion> {
        let joined = self.jobs.join_next_with_id().await?;
        let (id, result) = match joined {
            Ok((id, result)) => (id, result),
            Err(error) => (
                error.id(),
                Err(std::io::Error::other(if error.is_cancelled() {
                    "Installation cancelled.".to_owned()
                } else {
                    "Installation worker failed.".to_owned()
                })),
            ),
        };
        let pending = self.pending.remove(&id)?;
        Some(Completion {
            name: pending.name,
            request: pending.request,
            result,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provisioning_respects_host_mode_and_network_controls() {
        let mut config = Config::default();
        assert!(allowed(&config).is_ok());
        config.web_network = false;
        assert!(allowed(&config).is_err());
        config.web_network = true;
        config.mode = spore_policy::Mode::Ask;
        assert!(allowed(&config).is_err());
        config.mode = spore_policy::Mode::Act;
        config.script = Some("fixture.json".into());
        assert!(allowed(&config).is_err());
    }
    #[tokio::test]
    async fn policy_changes_cancel_pending_work_and_duplicates_do_not_spawn() {
        for (key, value, request) in [
            ("extensions.typst", serde_json::json!(false), None),
            ("mode", serde_json::json!("ask"), Some("manual".to_owned())),
            (
                "web_network",
                serde_json::json!(false),
                Some("manual".to_owned()),
            ),
        ] {
            let mut control = Control::default();
            let abort = control.jobs.spawn(std::future::pending());
            control.pending.insert(
                abort.id(),
                Pending {
                    name: "typst".into(),
                    request: request.clone(),
                    abort,
                },
            );
            assert!(
                control
                    .start(&Config::default(), "typst", None)
                    .unwrap_err()
                    .contains("already in progress")
            );
            control.cancel_disabled(&std::collections::BTreeMap::from([(key.into(), value)]));
            let completion = control.next().await.unwrap();
            assert_eq!(completion.name, "typst");
            assert_eq!(completion.request, request);
            assert!(completion.result.is_err());
            assert!(!control.pending());
        }
        let mut control = Control::default();
        let abort = control.jobs.spawn(std::future::pending());
        control.pending.insert(
            abort.id(),
            Pending {
                name: "ouro".into(),
                request: Some("manual".into()),
                abort,
            },
        );
        control.cancel_disabled(&std::collections::BTreeMap::from([(
            "extensions.ouro".into(),
            serde_json::json!(false),
        )]));
        assert!(!control.pending.values().next().unwrap().abort.is_finished());
        control.stop().await;
        assert!(!control.pending());
        assert!(control.pending.is_empty());
    }

    #[tokio::test]
    async fn disabled_and_blocked_startup_never_starts_work() {
        let mut config = Config::default();
        config.extensions.typst = false;
        config.extensions.ouro = false;
        let mut control = Control::default();
        control.startup(&config);
        assert!(!control.pending());
        config.extensions.typst = true;
        config.web_network = false;
        control.startup(&config);
        assert!(!control.pending());
        assert!(
            control
                .start(&config, "typst", Some("request".into()))
                .is_err()
        );
        assert!(control.start(&config, "other", None).is_err());
        assert!(!control.pending());
    }
}
