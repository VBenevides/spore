use super::{Key, Limits, Listener, adapters};
use serde_json::{Value, json};
use spore_harness::{config::Config, settings_store::Store};
use spore_protocol::{api_proxy::Action, settings::Update};
use std::sync::{Arc, RwLock};

pub struct Control {
    listener: Option<Listener>,
    active: Option<spore_protocol::api_proxy::Config>,
    current: Arc<RwLock<Config>>,
}
impl Control {
    pub fn new(config: &Config) -> Self {
        Self {
            listener: None,
            active: None,
            current: Arc::new(RwLock::new(config.clone())),
        }
    }
    pub fn refresh(&self, config: &Config) {
        *self.current.write().expect("proxy configuration lock") = config.clone();
    }
    /// Show the running listener values and lock edits while it runs.
    pub fn annotate(&self, snapshot: &mut spore_protocol::settings::Snapshot) {
        let running = self.enabled().then_some(self.active.as_ref()).flatten();
        let active = running.and_then(|active| serde_json::to_value(active).ok());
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
        self.listener.as_ref().is_some_and(Listener::running)
    }
    pub fn status(&self, config: &Config) -> Value {
        json!({"enabled":self.enabled(),"host":"127.0.0.1","port":self.listener.as_ref().map(Listener::port).unwrap_or(config.api_proxy.port),
            "configuration":config.api_proxy,"active_configuration":self.active,"key_file":Key::path(&config.state_dir)})
    }
    pub async fn execute(
        &mut self,
        action: Action,
        config: &mut Config,
        store: &Store,
        revision: u64,
    ) -> Result<Value, String> {
        match action {
            Action::Status => {}
            Action::Disable => {
                self.stop().await;
            }
            Action::Enable if self.enabled() => {}
            Action::Enable => {
                config.api_proxy.validate().map_err(str::to_string)?;
                let route = config.api_proxy.provider_model.clone();
                // Check route admission before binding, without sending a provider request.
                spore_harness::application::api_proxy_provider(config, &route)
                    .map_err(|_| "Proxy provider route is unavailable")?;
                self.refresh(config);
                let current = self.current.clone();
                let route_for_provider = route.clone();
                let resolver: adapters::Resolver = Arc::new(move || {
                    let config = current
                        .read()
                        .map_err(|_| "Proxy configuration is unavailable")?
                        .clone();
                    spore_harness::application::api_proxy_provider(&config, &route_for_provider)
                        .map_err(|_| "Proxy provider route is unavailable")
                });
                let key = Key::load_or_create(&config.state_dir).map_err(
                    |_| "Proxy key file is unavailable; check its owner-only permissions",
                )?;
                let family: adapters::FamilyOf = {
                    let current = self.current.clone();
                    let route = route.clone();
                    Arc::new(move || {
                        let Ok(current) = current.read() else {
                            return spore_protocol::api_proxy::Family::Openai;
                        };
                        if let Some(pinned) = &current.pinned_model {
                            return spore_protocol::api_proxy::family_of(
                                spore_harness::roles::provider_name(pinned.provider),
                            );
                        }
                        if route != "current" {
                            return spore_protocol::api_proxy::route_family(&route);
                        }
                        current
                            .provider
                            .map(|kind| {
                                spore_protocol::api_proxy::family_of(
                                    spore_harness::roles::provider_name(kind),
                                )
                            })
                            .unwrap_or(spore_protocol::api_proxy::Family::Openai)
                    })
                };
                let handler =
                    adapters::handler_with_family(config.api_proxy.clone(), resolver, family);
                let listener = Listener::start(
                    config.api_proxy.port,
                    key,
                    handler,
                    Limits::from_config(&config.api_proxy),
                )
                .await
                .map_err(|e| match e.kind() {
                    std::io::ErrorKind::AddrInUse => {
                        format!("API proxy port {} is in use", config.api_proxy.port)
                    }
                    _ => "API proxy listener could not start".into(),
                })?;
                self.listener = Some(listener);
                self.active = Some(config.api_proxy.clone());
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
        Ok(self.status(config))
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
        self.refresh(config);
        Ok(())
    }
    pub async fn stop(&mut self) {
        if let Some(listener) = self.listener.take() {
            listener.stop().await;
        }
        self.active = None;
    }
}
