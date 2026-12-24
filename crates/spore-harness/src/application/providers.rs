use crate::config::Config;
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use spore_models::{
    ModelError, ModelEvent, ModelInfo, Provider, ReasoningPlan, Reply, Request,
    auth::{Credential, Secret, resolve_key},
    http::{HttpProvider, Kind},
};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Resolve API keys at request time so an unauthenticated client can open /login.
#[derive(Clone)]
pub(super) struct ApiKeyProvider {
    config: Config,
    model: ModelInfo,
    supports_images: bool,
    /// Discovery metadata resolved when this route was selected. Keep it for
    /// the life of the provider so a cache refresh cannot revoke a selected
    /// reasoning level between turns.
    plan: Option<ReasoningPlan>,
    limits: Option<(usize, usize)>,
    /// Compaction summaries set this so a thinking budget cannot consume the
    /// summary output.
    disable_reasoning: bool,
}
struct CachedCapabilities {
    fetched_at: Instant,
    models: HashMap<String, Option<bool>>,
}

// Shared between provider instances so switching models retains discoveries.
// Never persist credential fingerprints or share entries across endpoints.
type CapabilityCache = HashMap<(String, [u8; 32]), CachedCapabilities>;
static CAPABILITIES: OnceLock<Mutex<CapabilityCache>> = OnceLock::new();
fn capability_cache() -> &'static Mutex<CapabilityCache> {
    CAPABILITIES.get_or_init(|| Mutex::new(HashMap::new()))
}
fn capability_identity(endpoint: &str, key: &Secret) -> (String, [u8; 32]) {
    (
        endpoint.to_owned(),
        Sha256::digest(key.expose().as_bytes()).into(),
    )
}

impl ApiKeyProvider {
    pub fn new(config: Config) -> Result<Self, ModelError> {
        let kind = config.provider.unwrap_or(Kind::Codex);
        // Validate the endpoint even when no credential is available yet.
        let mut provider = HttpProvider::new(
            kind,
            config.model_id(),
            Secret::new(String::new()),
            config.endpoint.as_deref(),
            None,
        )?;
        let mut plan = None;
        let mut limits = None;
        if matches!(kind, Kind::OpenCode | Kind::OpenCodeGo) {
            limits = crate::model_discovery::limits(kind, &config.state_dir, config.model_id());
            if let Some((context, output)) = limits {
                provider = provider.with_limits(context, output)?;
            }
            if let Some(discovered) =
                crate::model_discovery::reasoning_plan(&kind, &config.state_dir, config.model_id())
            {
                plan = Some(discovered.clone());
                provider = provider.with_reasoning_plan(Some(discovered));
            }
        }
        if kind == Kind::OpenAiCompatible
            && config.reasoning_effort.is_some()
            && let Some(discovered) = crate::model_discovery::compatible_reasoning_plan(
                &config.state_dir,
                config.endpoint.as_deref(),
                config.model_id(),
            )
        {
            plan = Some(discovered.clone());
            provider = provider.with_reasoning_plan(Some(discovered));
        }
        let provider = provider.with_reasoning(config.reasoning_effort)?;
        let supports_images = provider.supports_images();
        let model = provider.model();
        Ok(Self {
            config,
            model,
            supports_images,
            plan,
            limits,
            disable_reasoning: false,
        })
    }
}
impl ApiKeyProvider {
    /// Try the environment key first. `Ok(None)` means fall through to stored accounts.
    async fn try_environment(
        &self,
        value: String,
        request: &Request,
        events: &mpsc::Sender<ModelEvent>,
        cancel: &CancellationToken,
    ) -> Result<Option<Reply>, ModelError> {
        let key = resolve_key(None, Some(value.as_str()), None)?;
        let result = self
            .attempt(
                key,
                None,
                None,
                request.clone(),
                events.clone(),
                cancel.clone(),
            )
            .await;
        match result {
            Err(error)
                if self.config.default_models.is_some()
                    && error.is_quota()
                    && !cancel.is_cancelled() =>
            {
                Ok(None)
            }
            result => result.map(Some),
        }
    }

    async fn stored_credential(
        &self,
        store: &spore_models::auth::CredentialStore,
        current: &spore_models::auth::Account,
        now: u64,
        cancel: &CancellationToken,
    ) -> Result<(Secret, Option<String>, Option<String>), ModelError> {
        match current.credential.clone() {
            Credential::ApiKey { key } => Ok((key, None, None)),
            Credential::OAuth { expires_at, .. }
                if self.config.provider == Some(Kind::OpenCodeGo) =>
            {
                let credential = if expires_at <= now {
                    crate::model_discovery::refresh_account(
                        store,
                        self.config.provider.unwrap_or(Kind::Codex),
                        &current.id,
                        cancel.clone(),
                    )
                    .await?
                } else {
                    current.credential.clone()
                };
                let Credential::OAuth {
                    access,
                    account_id,
                    org_id,
                    ..
                } = credential
                else {
                    return Err(ModelError::Invalid(
                        "OpenCode Go refresh returned the wrong credential type".into(),
                    ));
                };
                Ok((access, account_id, org_id))
            }
            Credential::OAuth { .. } => {
                Err(ModelError::Invalid(spore_models::SUBSCRIPTION_ROUTE.into()))
            }
        }
    }
}
#[async_trait]
impl Provider for ApiKeyProvider {
    fn without_reasoning(&self) -> Option<std::sync::Arc<dyn Provider>> {
        Some(std::sync::Arc::new(Self {
            disable_reasoning: true,
            ..self.clone()
        }))
    }
    fn model(&self) -> ModelInfo {
        self.model.clone()
    }
    fn supports_images(&self) -> bool {
        self.supports_images
    }
    async fn stream(
        &self,
        request: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let variable = self
            .config
            .provider
            .unwrap_or(Kind::Codex)
            .api_key_variable();
        let selected_compatible_account = self.config.provider == Some(Kind::OpenAiCompatible)
            && crate::state::credential_store(&self.config.state_dir)
                .selected_id(Kind::OpenAiCompatible.credential_id())?
                .is_some();
        let environment = if selected_compatible_account {
            None
        } else {
            std::env::var(variable).ok()
        };
        let had_environment_key = environment.is_some();
        if let Some(value) = environment
            && let Some(reply) = self
                .try_environment(value, &request, &events, &cancel)
                .await?
        {
            return Ok(reply);
        }
        let store = crate::state::credential_store(&self.config.state_dir);
        let provider = self.config.provider.unwrap_or(Kind::Codex).credential_id();
        let now = spore_models::auth::now();
        let pool = store.accounts(provider)?;
        let mut account = store.active(provider, now)?;
        if had_environment_key && account.is_some() {
            let _ = events
                .send(ModelEvent::Activity(
                    spore_models::RequestActivity::SwitchingAccount,
                ))
                .await;
        }
        // Rotation stays inside one provider route and one credential type.
        let attempts = if self.config.provider_rotation {
            pool.len().max(1)
        } else {
            1
        };
        for _ in 0..attempts {
            let Some(current) = account.clone() else {
                break;
            };
            let _ = store.touch(provider, &current.id, spore_models::auth::now());
            let (key, account_id, org_id) = self
                .stored_credential(&store, &current, now, &cancel)
                .await?;
            match self
                .attempt(
                    key,
                    account_id,
                    org_id,
                    request.clone(),
                    events.clone(),
                    cancel.clone(),
                )
                .await
            {
                Err(error) if self.config.provider_rotation && error.is_quota() => {
                    store.mark_quota(provider, &current.id, now)?;
                    account = store.next_usable(provider, Some(&current.id), now)?;
                    if account.is_some() && !cancel.is_cancelled() {
                        let _ = events
                            .send(ModelEvent::Activity(
                                spore_models::RequestActivity::SwitchingAccount,
                            ))
                            .await;
                    }
                }
                other => return other,
            }
        }
        if self.config.provider == Some(Kind::OpenAiCompatible)
            && !had_environment_key
            && pool.is_empty()
        {
            return self
                .attempt(
                    Secret::new(String::new()),
                    None,
                    None,
                    request,
                    events,
                    cancel,
                )
                .await;
        }
        Err(ModelError::Quota)
    }
}
impl ApiKeyProvider {
    async fn image_support(
        &self,
        key: &Secret,
        cancel: &CancellationToken,
    ) -> Result<Option<bool>, ModelError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let identity =
            capability_identity(self.config.endpoint.as_deref().unwrap_or_default(), key);
        let ttl = Duration::from_secs(crate::model_discovery::CACHE_TTL_SECONDS);
        if let Ok(cache) = capability_cache().lock()
            && let Some(entry) = cache.get(&identity)
            && entry.fetched_at.elapsed() < ttl
        {
            return Ok(entry.models.get(self.config.model_id()).copied().flatten());
        }
        let models = spore_models::discovery::fetch(
            Kind::OpenAiCompatible,
            key.clone(),
            self.config.endpoint.as_deref(),
            cancel.clone(),
        )
        .await;
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let Ok(models) = models else { return Ok(None) };
        let models: HashMap<_, _> = models
            .into_iter()
            .map(|model| (model.id, model.supports_images))
            .collect();
        let support = models.get(self.config.model_id()).copied().flatten();
        if let Ok(mut cache) = capability_cache().lock() {
            if cache.len() >= 8 && !cache.contains_key(&identity) {
                cache.clear();
            }
            cache.insert(
                identity,
                CachedCapabilities {
                    fetched_at: Instant::now(),
                    models,
                },
            );
        }
        Ok(support)
    }

    async fn attempt(
        &self,
        key: Secret,
        account_id: Option<String>,
        org_id: Option<String>,
        mut request: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let kind = self.config.provider.unwrap_or(Kind::Codex);
        if kind == Kind::OpenAiCompatible && request.has_images() {
            request.check_images()?;
            if self.image_support(&key, &cancel).await? == Some(false) {
                for message in &mut request.messages {
                    if !message.images.is_empty() && message.text.is_empty() {
                        message.text =
                            "[Image omitted: the selected model does not accept images.]".into();
                    }
                }
                request.strip_images();
            }
        }
        let mut provider = HttpProvider::new(
            kind,
            self.config.model_id(),
            key,
            self.config.endpoint.as_deref(),
            account_id,
        )?
        .with_org_id(org_id)
        .with_reasoning_replay(self.config.reasoning_trace);
        if self.config.agent_backend.source("transport") == spore_agent::native::Source::Pi {
            provider = provider.with_pi_compatibility()?;
        }
        if let Some((context, output)) = self.limits {
            provider = provider.with_limits(context, output)?;
        }
        if let Some(plan) = &self.plan {
            provider = provider.with_reasoning_plan(Some(plan.clone()));
        }
        let provider = if self.disable_reasoning {
            provider.without_reasoning()
        } else {
            provider.with_reasoning(self.config.reasoning_effort)?
        };
        provider.stream(request, events, cancel).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spore_models::{Message, auth::now};
    use std::{
        ffi::OsString,
        sync::{
            Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        task::JoinHandle,
    };

    /// A client that fails before connecting must not leave the mock server
    /// (or the test) waiting forever.
    const SERVER_TIMEOUT: Duration = Duration::from_millis(1_500);
    const CLIENT_TIMEOUT: Duration = Duration::from_secs(2);

    /// Guards only environment reads/writes, never the async test body.
    static ENV: Mutex<Option<Option<OsString>>> = Mutex::new(None);
    static ENV_USERS: AtomicUsize = AtomicUsize::new(0);
    const ENV_NAME: &str = "OPENCODE_GO_API_KEY";

    fn env_lock() -> std::sync::MutexGuard<'static, Option<Option<OsString>>> {
        ENV.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    struct Environment;
    impl Environment {
        fn clear() -> Self {
            let mut previous = env_lock();
            if ENV_USERS.fetch_add(1, Ordering::SeqCst) == 0 {
                *previous = Some(std::env::var_os(ENV_NAME));
            }
            // SAFETY: every reader of this variable in this test binary
            // serializes access through ENV.
            unsafe { std::env::remove_var(ENV_NAME) };
            Self
        }
    }
    impl Drop for Environment {
        fn drop(&mut self) {
            let mut previous = env_lock();
            if ENV_USERS.fetch_sub(1, Ordering::SeqCst) == 1
                && let Some(previous) = previous.take()
            {
                // SAFETY: every reader of this variable in this test binary
                // serializes access through ENV.
                unsafe {
                    match previous {
                        Some(value) => std::env::set_var(ENV_NAME, value),
                        None => std::env::remove_var(ENV_NAME),
                    }
                }
            }
        }
    }

    async fn chat_endpoint() -> (String, JoinHandle<Result<String, String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let task = tokio::spawn(async move {
            let accepted = tokio::time::timeout(SERVER_TIMEOUT, listener.accept())
                .await
                .map_err(|_| "timed out waiting for a client connection".to_string())?;
            let (mut socket, _) = accepted.map_err(|error| format!("accept failed: {error}"))?;
            let mut bytes = Vec::new();
            let mut buffer = [0; 8192];
            while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = tokio::time::timeout(SERVER_TIMEOUT, socket.read(&mut buffer))
                    .await
                    .map_err(|_| "timed out reading request headers".to_string())?
                    .map_err(|error| format!("read failed: {error}"))?;
                if read == 0 {
                    return Err("client disconnected before sending complete headers".into());
                }
                bytes.extend_from_slice(&buffer[..read]);
                if bytes.len() > 64 * 1024 {
                    return Err("request headers exceeded 64 KiB".into());
                }
            }
            // The client may disconnect once it has sent the headers. The
            // captured headers are the assertion target, so a failed response
            // write is tolerated instead of aborting the whole test.
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            Ok(String::from_utf8_lossy(&bytes).to_lowercase())
        });
        (url, task)
    }

    /// Run one request and always reap the server within a fixed bound.
    async fn exchange(
        provider: &ApiKeyProvider,
        server: JoinHandle<Result<String, String>>,
    ) -> String {
        let (events, _receiver) = mpsc::channel(8);
        let mut server = server;
        let client = tokio::time::timeout(
            CLIENT_TIMEOUT,
            provider.stream(request(), events, CancellationToken::new()),
        )
        .await;
        let client = match client {
            Ok(result) => result,
            Err(_) => {
                server.abort();
                panic!("provider request did not finish within {CLIENT_TIMEOUT:?}");
            }
        };
        // The mock answers with an empty body, so a client-side stream error is
        // expected. Only the captured request headers are under test.
        match tokio::time::timeout(CLIENT_TIMEOUT, &mut server).await {
            Ok(Ok(Ok(headers))) => headers,
            Ok(Ok(Err(error))) => panic!("mock server failed: {error}; client: {client:?}"),
            Ok(Err(error)) => panic!("mock server task failed: {error}; client: {client:?}"),
            Err(_) => {
                server.abort();
                panic!("mock server did not finish within {CLIENT_TIMEOUT:?}; client: {client:?}")
            }
        }
    }

    fn request() -> Request {
        Request {
            system: "test".into(),
            messages: vec![Message::user("hello")].into(),
            tools: vec![],
            max_output_tokens: 10,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn compatible_discovered_effort_reaches_chat_request() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 8192];
            let n = socket.read(&mut buffer).await.unwrap();
            assert!(String::from_utf8_lossy(&buffer[..n]).starts_with("GET /v1/models "));
            let body = r#"{"data":[{"id":"local","supported_reasoning_efforts":["low","high"]}]}"#;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            loop {
                let n = socket.read(&mut buffer).await.unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buffer[..n]);
                if let Some(index) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..index]);
                    let length: usize = headers
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().parse().unwrap())
                        })
                        .unwrap();
                    if bytes.len() >= index + 4 + length {
                        let body: serde_json::Value =
                            serde_json::from_slice(&bytes[index + 4..index + 4 + length]).unwrap();
                        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                        return body;
                    }
                }
            }
        });
        let root = tempfile::tempdir().unwrap();
        let store = crate::state::credential_store(root.path());
        let account = store
            .add_account(
                Kind::OpenAiCompatible.credential_id(),
                Credential::api_key("fixture"),
                None,
            )
            .unwrap();
        store
            .select(Kind::OpenAiCompatible.credential_id(), Some(&account.id))
            .unwrap();
        crate::model_discovery::list(
            Kind::OpenAiCompatible,
            root.path(),
            Some(Secret::new("fixture")),
            Some(&endpoint),
            false,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let provider = ApiKeyProvider::new(Config {
            provider: Some(Kind::OpenAiCompatible),
            endpoint: Some(endpoint),
            model: Some("local".into()),
            reasoning_effort: Some(spore_models::ReasoningEffort::High),
            state_dir: root.path().into(),
            ..Default::default()
        })
        .unwrap();
        let (events, _receiver) = mpsc::channel(8);
        let _ = provider
            .attempt(
                Secret::new("fixture"),
                None,
                None,
                request(),
                events,
                CancellationToken::new(),
            )
            .await;
        let body = server.await.unwrap();
        assert_eq!(body["reasoning_effort"], "high");
    }

    #[tokio::test]
    async fn compatible_discovery_failures_are_not_cached() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for status in [500, 200] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = [0; 4096];
                let count = socket.read(&mut bytes).await.unwrap();
                assert!(String::from_utf8_lossy(&bytes[..count]).starts_with("GET /v1/models "));
                let body =
                    r#"{"data":[{"id":"text","architecture":{"input_modalities":["text"]}}]}"#;
                socket.write_all(format!("HTTP/1.1 {status} result\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).as_bytes()).await.unwrap();
            }
        });
        let root = tempfile::tempdir().unwrap();
        let provider = ApiKeyProvider::new(Config {
            provider: Some(Kind::OpenAiCompatible),
            endpoint: Some(endpoint),
            model: Some("text".into()),
            state_dir: root.path().into(),
            ..Default::default()
        })
        .unwrap();
        let key = Secret::new("test");
        let cancel = CancellationToken::new();
        assert_eq!(provider.image_support(&key, &cancel).await.unwrap(), None);
        assert_eq!(
            provider.image_support(&key, &cancel).await.unwrap(),
            Some(false)
        );
        tokio::time::timeout(CLIENT_TIMEOUT, server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn compatible_capabilities_are_cached_by_model_and_credential_until_expiry() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = [0; 4096];
                let count = socket.read(&mut bytes).await.unwrap();
                assert!(String::from_utf8_lossy(&bytes[..count]).starts_with("GET /v1/models "));
                let body = r#"{"data":[{"id":"text","architecture":{"input_modalities":["text"]}},{"id":"vision","architecture":{"input_modalities":["text","image"]}}]}"#;
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
        });
        let root = tempfile::tempdir().unwrap();
        let provider = ApiKeyProvider::new(Config {
            provider: Some(Kind::OpenAiCompatible),
            endpoint: Some(endpoint),
            model: Some("text".into()),
            state_dir: root.path().into(),
            ..Default::default()
        })
        .unwrap();
        let key_a = Secret::new("first");
        let key_b = Secret::new("second");
        let cancel = CancellationToken::new();
        assert_eq!(
            provider.image_support(&key_a, &cancel).await.unwrap(),
            Some(false)
        );
        assert_eq!(
            provider.image_support(&key_a, &cancel).await.unwrap(),
            Some(false)
        );
        let mut vision_config = provider.config.clone();
        vision_config.model = Some("vision".into());
        let vision = ApiKeyProvider::new(vision_config).unwrap();
        assert_eq!(
            vision.image_support(&key_a, &cancel).await.unwrap(),
            Some(true)
        );
        assert_eq!(
            provider.image_support(&key_b, &cancel).await.unwrap(),
            Some(false)
        );
        let identity = capability_identity(provider.config.endpoint.as_deref().unwrap(), &key_a);
        assert_ne!(
            identity,
            capability_identity("http://127.0.0.1:1/v1", &key_a)
        );
        capability_cache()
            .lock()
            .unwrap()
            .get_mut(&identity)
            .unwrap()
            .fetched_at =
            Instant::now() - Duration::from_secs(crate::model_discovery::CACHE_TTL_SECONDS);
        assert_eq!(
            provider.image_support(&key_a, &cancel).await.unwrap(),
            Some(false)
        );
        tokio::time::timeout(CLIENT_TIMEOUT, server)
            .await
            .unwrap()
            .unwrap();
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(matches!(
            provider
                .image_support(&Secret::new("third"), &cancelled)
                .await,
            Err(ModelError::Cancelled)
        ));
    }

    #[tokio::test]
    async fn compatible_model_modalities_control_images_without_changing_history() {
        use serde_json::{Value, json};
        use spore_models::ImagePart;
        for modalities in [
            Some(vec!["text"]),
            Some(vec!["text", "image"]),
            Some(vec![]),
            None,
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
            let expected = modalities.clone();
            let server = tokio::spawn(async move {
                let (mut discovery, _) = listener.accept().await.unwrap();
                let mut buffer = [0; 16384];
                let count = discovery.read(&mut buffer).await.unwrap();
                assert!(String::from_utf8_lossy(&buffer[..count]).starts_with("GET /v1/models "));
                let mut model = json!({"id":"local-model"});
                if let Some(modalities) = expected {
                    model["architecture"] = json!({"input_modalities":modalities});
                }
                let body = json!({"data":[model]}).to_string();
                discovery
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                let (mut chat, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let body_start;
                let length;
                loop {
                    let n = chat.read(&mut buffer).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buffer[..n]);
                    if let Some(pos) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                        body_start = pos + 4;
                        let headers = String::from_utf8_lossy(&bytes[..pos]).to_lowercase();
                        length = headers
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length: "))
                            .unwrap()
                            .parse::<usize>()
                            .unwrap();
                        break;
                    }
                }
                while bytes.len() < body_start + length {
                    let n = chat.read(&mut buffer).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buffer[..n]);
                }
                let payload: Value =
                    serde_json::from_slice(&bytes[body_start..body_start + length]).unwrap();
                let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                chat.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).as_bytes()).await.unwrap();
                payload
            });
            let root = tempfile::tempdir().unwrap();
            let provider = ApiKeyProvider::new(Config {
                provider: Some(Kind::OpenAiCompatible),
                endpoint: Some(endpoint),
                model: Some("local-model".into()),
                state_dir: root.path().into(),
                ..Default::default()
            })
            .unwrap();
            let image = ImagePart::new("image/png", b"\x89PNG\r\n\x1a\n", None).unwrap();
            let mut input = request();
            input
                .messages
                .push(Message::user("attached").with_image(image.clone()));
            input.messages.push(Message::user("").with_image(image));
            let (events, _receiver) = mpsc::channel(8);
            let result = tokio::time::timeout(
                CLIENT_TIMEOUT,
                provider.attempt(
                    Secret::new(String::new()),
                    None,
                    None,
                    input.clone(),
                    events,
                    CancellationToken::new(),
                ),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(result.text, "ok");
            let payload = server.await.unwrap();
            let sent_image = payload.to_string().contains("image_url");
            assert_eq!(sent_image, modalities != Some(vec!["text"]));
            assert!(payload.to_string().contains("attached"));
            assert_eq!(
                payload.to_string().contains("Image omitted"),
                modalities == Some(vec!["text"])
            );
            assert!(input.has_images(), "session history must retain images");
            assert!(input.messages.last().unwrap().text.is_empty());
        }
    }

    #[tokio::test]
    async fn go_oauth_is_sent_as_a_bearer_token() {
        use spore_agent::native::{Composition, Source};
        let _environment = Environment::clear();
        for source in [Source::Spore, Source::Pi] {
            let root = tempfile::tempdir().unwrap();
            let state = root.path().to_path_buf();
            let store = crate::state::credential_store(&state);
            let account = store
                .add_account(
                    Kind::OpenCodeGo.credential_id(),
                    Credential::OAuth {
                        access: Secret::new("oauth-access"),
                        refresh: Secret::new("oauth-refresh"),
                        expires_at: now() + 3_600,
                        account_id: Some("fixture-account".into()),
                        org_id: Some("fixture-org".into()),
                    },
                    None,
                )
                .unwrap();
            store
                .select(Kind::OpenCodeGo.credential_id(), Some(&account.id))
                .unwrap();
            let (endpoint, server) = chat_endpoint().await;
            let config = Config {
                provider: Some(Kind::OpenCodeGo),
                endpoint: Some(endpoint),
                state_dir: state,
                agent_backend: Composition {
                    preset: source,
                    ..Default::default()
                },
                ..Default::default()
            };
            let provider = ApiKeyProvider::new(config).unwrap();
            let headers = exchange(&provider, server).await;
            assert!(headers.contains("authorization: bearer oauth-access"));
            assert!(headers.contains("x-org-id: fixture-org"));
            assert!(!headers.contains("oauth-refresh"));
        }
    }

    #[test]
    fn bundled_hy4_flash_limits_apply_without_discovery_cache() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().to_path_buf();
        let config = Config {
            provider: Some(Kind::OpenCodeGo),
            model: Some("hy4-flash".into()),
            reasoning_effort: Some(spore_models::ReasoningEffort::High),
            state_dir: state.clone(),
            ..Default::default()
        };
        let provider = ApiKeyProvider::new(config).unwrap();
        let model = provider.model();
        assert_eq!(model.id, "hy4-flash");
        assert_eq!(model.context_tokens, 1_048_576);
        assert_eq!(model.output_tokens, 65_536);
        assert!(crate::model_discovery::limits(Kind::OpenCodeGo, &state, "hy4-flash").is_none());
    }

    #[tokio::test]
    async fn cached_reasoning_plan_survives_discovery_invalidation_between_turns() {
        let _environment = Environment::clear();
        let root = tempfile::tempdir().unwrap();
        let state = root.path().to_path_buf();
        let store = crate::state::credential_store(&state);
        let account = store
            .add_account(
                Kind::OpenCodeGo.credential_id(),
                Credential::api_key("fixture-key"),
                None,
            )
            .unwrap();
        store
            .select(Kind::OpenCodeGo.credential_id(), Some(&account.id))
            .unwrap();
        std::fs::write(
            state.join("model-discovery.json"),
            serde_json::json!({
                "version": 2,
                "routes": {
                    "opencode-go": {
                        "fetched_at": now(),
                        "models": [{
                            "id": "hy4-flash",
                            "created": null,
                            "context_tokens": 1_000_000,
                            "output_tokens": 65_536,
                            "reasoning_efforts": ["none", "high"],
                            "reasoning_field": "reasoning_content"
                        }]
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        let (endpoint, server) = chat_endpoint().await;
        let config = Config {
            provider: Some(Kind::OpenCodeGo),
            model: Some("hy4-flash".into()),
            reasoning_effort: Some(spore_models::ReasoningEffort::High),
            endpoint: Some(endpoint),
            state_dir: state.clone(),
            ..Default::default()
        };
        let provider = ApiKeyProvider::new(config.clone()).unwrap();
        // A completed Go turn invalidates the discovery cache. The selected
        // provider must keep its resolved plan instead of rejecting `high`.
        crate::model_discovery::invalidate(&state, Kind::OpenCodeGo).unwrap();
        let cache = crate::model_discovery::load(&state);
        let entry = &cache.routes[Kind::OpenCodeGo.credential_id()];
        assert_eq!(entry.fetched_at, 0);
        assert!(!entry.fresh(now()));
        assert_eq!(
            crate::model_discovery::limits(Kind::OpenCodeGo, &state, "hy4-flash"),
            Some((1_000_000, 65_536))
        );
        assert!(
            crate::model_discovery::reasoning_plan(&Kind::OpenCodeGo, &state, "hy4-flash")
                .is_some()
        );
        // Rebuilding the route after invalidation still reads the last-known
        // limits, so the second turn does not fall back to 128k/4096.
        let rebuilt = ApiKeyProvider::new(config.clone()).unwrap();
        assert_eq!(rebuilt.model().context_tokens, 1_000_000);
        assert_eq!(rebuilt.model().output_tokens, 65_536);
        // Even if the stale cache is gone entirely, the bundled catalog keeps
        // the same route at its real limits.
        std::fs::remove_file(state.join("model-discovery.json")).unwrap();
        let rebuilt_without_cache = ApiKeyProvider::new(config).unwrap();
        assert_eq!(rebuilt_without_cache.model().context_tokens, 1_048_576);
        assert_eq!(rebuilt_without_cache.model().output_tokens, 65_536);
        let headers = exchange(&provider, server).await;
        assert!(headers.contains("authorization: bearer fixture-key"));
    }

    /// Read one request and return the lowercase header block after it ends.
    async fn read_account_request(socket: &mut tokio::net::TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
                let length: usize = headers
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("content-length:")
                            .and_then(|value| value.trim().parse().ok())
                    })
                    .unwrap_or(0);
                if bytes.len() >= end + 4 + length {
                    return headers;
                }
            }
            let count = tokio::time::timeout(SERVER_TIMEOUT, socket.read(&mut buffer))
                .await
                .unwrap()
                .unwrap();
            assert!(count > 0 && bytes.len() < 256 * 1024);
            bytes.extend_from_slice(&buffer[..count]);
        }
    }

    /// Serve one account at a time. The first account and every account of an
    /// exhausted pool answer with a quota error.
    fn serve_accounts(listener: TcpListener, exhausted: bool) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            for (index, key) in ["fixture-first", "fixture-second"].into_iter().enumerate() {
                let (mut socket, _) = tokio::time::timeout(SERVER_TIMEOUT, listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                let headers = read_account_request(&mut socket).await;
                // Check fixture credentials without printing headers or payloads.
                assert!(headers.contains(&format!("authorization: bearer {key}")));
                let (status, content_type, body) = if index == 0 || exhausted {
                    (
                        "429 Too Many Requests",
                        "application/json",
                        "{\"error\":{\"code\":\"insufficient_quota\"}}",
                    )
                } else {
                    (
                        "200 OK",
                        "text/event-stream",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        })
    }

    #[tokio::test]
    async fn explicit_defaults_try_every_account_before_reporting_provider_quota() {
        let _environment = Environment::clear();
        for exhausted in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let store = crate::state::credential_store(root.path());
            for key in ["fixture-first", "fixture-second"] {
                store
                    .add_account("opencode-go", Credential::api_key(key), None)
                    .unwrap();
            }
            let first = store.accounts("opencode-go").unwrap()[0].id.clone();
            store.select("opencode-go", Some(&first)).unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!(
                "http://{}/v1/chat/completions",
                listener.local_addr().unwrap()
            );
            let mut server = serve_accounts(listener, exhausted);
            let config = Config {
                state_dir: root.path().into(),
                provider: Some(Kind::OpenCodeGo),
                model: Some("fixture-model".into()),
                provider_rotation: false,
                default_models: Some(crate::default_models::DefaultModels::default()),
                ..Default::default()
            };
            let provider = super::super::route_provider(
                &config,
                Kind::OpenCodeGo,
                "fixture-model",
                Some(endpoint),
            )
            .unwrap();
            let (events, _receiver) = mpsc::channel(8);
            let result = tokio::time::timeout(
                CLIENT_TIMEOUT,
                provider.stream(request(), events, CancellationToken::new()),
            )
            .await;
            if result.is_err() {
                server.abort();
                panic!("account rotation timed out");
            }
            let completed = tokio::time::timeout(CLIENT_TIMEOUT, &mut server).await;
            if completed.is_err() {
                server.abort();
                panic!("account fixture timed out");
            }
            completed.unwrap().unwrap();
            let result = result.unwrap();
            if exhausted {
                assert!(matches!(result, Err(ModelError::Quota)));
                assert!(store.active("opencode-go", now()).unwrap().is_none());
            } else {
                assert_eq!(result.unwrap().text, "done");
                assert!(store.active("opencode-go", now()).unwrap().is_some());
            }
        }
    }

    #[tokio::test]
    async fn stored_api_key_still_works_without_oauth() {
        let _environment = Environment::clear();
        let root = tempfile::tempdir().unwrap();
        let state = root.path().to_path_buf();
        let store = crate::state::credential_store(&state);
        store
            .add_account(
                Kind::OpenCodeGo.credential_id(),
                Credential::api_key("go-api-key"),
                None,
            )
            .unwrap();
        let (endpoint, server) = chat_endpoint().await;
        let config = Config {
            provider: Some(Kind::OpenCodeGo),
            endpoint: Some(endpoint),
            state_dir: state,
            ..Default::default()
        };
        let provider = ApiKeyProvider::new(config).unwrap();
        let headers = exchange(&provider, server).await;
        assert!(headers.contains("authorization: bearer go-api-key"));
    }
}
