use super::{Key, Limits, Listener, adapters, runtime};
use serde_json::{Value, json};
use spore_harness::{config::Config, settings_store::Store};
use spore_protocol::{api_proxy::Action, settings::Update};
use std::{path::PathBuf, sync::Arc};

pub struct Control {
    owner: Option<runtime::Owner>,
    reports: Option<runtime::Reports>,
    state_dir: PathBuf,
}
impl Control {
    pub fn new(config: &Config) -> Self {
        Self {
            owner: None,
            reports: None,
            state_dir: config.state_dir.clone(),
        }
    }
    /// Show the running listener values and lock edits while it runs.
    pub fn annotate(&self, snapshot: &mut spore_protocol::settings::Snapshot) {
        if let Some(reports) = &self.reports {
            reports.flush();
        }
        let report = runtime::report(&self.state_dir).ok().flatten();
        let active = report
            .as_ref()
            .and_then(|value| value.get("active_configuration"))
            .filter(|value| value.is_object());
        for entry in &mut snapshot.entries {
            let Some(field) = entry.key.strip_prefix("api_proxy.") else {
                continue;
            };
            entry.application = "next proxy enable".into();
            let Some(active) = active.as_ref() else {
                entry.source = "saved configuration; proxy disabled".into();
                continue;
            };
            let differs = entry
                .saved
                .as_ref()
                .is_some_and(|saved| saved != &active[field]);
            entry.value = active[field].clone();
            entry.source = if differs {
                "active listener; saved value differs"
            } else {
                "active listener"
            }
            .into();
            entry.restriction = Some("Disable the API proxy before edits".into());
        }
    }
    pub fn enabled(&self) -> bool {
        runtime::running(&self.state_dir).unwrap_or(true)
    }
    pub fn status(&self, config: &Config) -> Value {
        if let Some(reports) = &self.reports {
            reports.flush();
        }
        match runtime::report(&self.state_dir) {
            Ok(Some(mut status)) => {
                status["configuration"] = json!(config.api_proxy);
                if status["enabled"] == false {
                    status["port"] = json!(config.api_proxy.port);
                }
                status
            }
            Ok(None) => json!({"enabled":false,"host":"127.0.0.1","port":config.api_proxy.port,
                "configuration":config.api_proxy,"active_configuration":null,"logs":[],"key_file":Key::path(&config.state_dir)}),
            Err(_) => {
                json!({"enabled":self.enabled(),"error":"Shared API proxy status is unavailable"})
            }
        }
    }
    /// Stop the shared listener. The future does not borrow the control, so
    /// the server loop can continue while it waits.
    pub fn stop_request(&self) -> impl Future<Output = Result<(), &'static str>> + Send + use<> {
        let state_dir = self.state_dir.clone();
        async move {
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                runtime::stop_shared(&state_dir),
            )
            .await
            .map_err(|_| "API proxy stop timed out")?
            .map_err(|_| "API proxy could not stop")
        }
    }
    /// Release the local listener after the shared listener stopped.
    pub async fn release(&mut self) {
        self.stop().await;
        self.reports = None;
    }
    pub async fn execute(
        &mut self,
        action: Action,
        config: &mut Config,
        store: &Store,
        revision: u64,
    ) -> Result<Value, String> {
        let logs = matches!(action, Action::Log);
        match action {
            Action::Status | Action::Log => {}
            Action::Disable => {
                self.stop_request().await?;
                self.release().await;
            }
            Action::Enable if self.enabled() => {}
            Action::Enable => {
                config.api_proxy.validate().map_err(str::to_string)?;
                let lease = runtime::Lease::acquire(&self.state_dir).map_err(|e| e.to_string())?;
                let provider = spore_harness::application::api_proxy_provider(
                    config,
                    &config.api_proxy.provider_model,
                )
                .map_err(|_| "Proxy provider route is unavailable")?;
                let model = provider.model().id;
                let kind = config
                    .pinned_model
                    .as_ref()
                    .map(|route| route.provider)
                    .or_else(|| {
                        spore_harness::roles::RoleRoute::parse(&config.api_proxy.provider_model)
                            .ok()
                            .map(|route| route.provider)
                    })
                    .or(config.provider)
                    .ok_or("Proxy provider route is unavailable")?;
                let route = format!("{}/{}", spore_harness::roles::provider_name(kind), model);
                let mut active = config.api_proxy.clone();
                active.provider_model = route.clone();
                let resolver: adapters::Resolver = Arc::new(move || Ok(provider.clone()));
                let key = Key::load_or_create(&config.state_dir).map_err(
                    |_| "Proxy key file is unavailable; check its owner-only permissions",
                )?;
                let handler = adapters::handler(active.clone(), resolver);
                let reports = runtime::Reports::new(&self.state_dir, json!({
                    "enabled":true,"host":"127.0.0.1","port":active.port,
                    "active_configuration":active,"key_file":Key::path(&config.state_dir),"logs":[]
                })).map_err(|_| "Proxy report could not be created")?;
                let listener = Listener::start_logged(
                    config.api_proxy.port,
                    key,
                    handler,
                    Limits::from_config(&config.api_proxy),
                    Some((reports.clone(), route)),
                )
                .await
                .map_err(|e| match e.kind() {
                    std::io::ErrorKind::AddrInUse => {
                        format!("API proxy port {} is in use", config.api_proxy.port)
                    }
                    _ => "API proxy listener could not start".into(),
                })?;
                self.reports = Some(reports);
                self.owner = Some(
                    runtime::Owner::start(&self.state_dir, lease, listener)
                        .await
                        .map_err(|_| "Proxy control socket could not start")?,
                );
            }
            Action::Set { changes } => {
                if self.enabled() {
                    return Err("Disable the API proxy before edits".into());
                }
                if changes.is_empty()
                    || changes
                        .keys()
                        .any(|key| !spore_protocol::api_proxy::KEYS.contains(&key.as_str()))
                {
                    return Err("Only API proxy settings can be changed".into());
                }
                let update = Update { revision, changes };
                update.validate().map_err(str::to_string)?;
                store.apply(&update).map_err(|e| e.to_string())?;
                self.reload(config, store)?;
            }
        }
        let mut status = self.status(config);
        if logs {
            status["view"] = json!("logs");
        }
        Ok(status)
    }
    pub fn reload(&self, config: &mut Config, store: &Store) -> Result<(), String> {
        let snapshot = store.snapshot(config).map_err(|e| e.to_string())?;
        let mut proxy = serde_json::to_value(&config.api_proxy).expect("serializable proxy config");
        for entry in snapshot.entries {
            if let Some(field) = entry.key.strip_prefix("api_proxy.")
                && let Some(saved) = entry.saved
            {
                proxy[field] = saved;
            }
        }
        config.api_proxy =
            serde_json::from_value(proxy).map_err(|_| "Invalid saved proxy configuration")?;
        Ok(())
    }
    pub async fn stop(&mut self) {
        if let Some(owner) = self.owner.take() {
            owner.stop().await;
        }
    }
}
