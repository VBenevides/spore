use crate::config::Config;
use async_trait::async_trait;
use spore_models::{
    ModelError, ModelEvent, ModelInfo, Provider, ReasoningPlan, Reply, Request,
    auth::{Credential, Secret, resolve_key},
    http::{HttpProvider, Kind},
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
        let environment = std::env::var(variable).ok();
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
        Err(ModelError::Quota)
    }
}
impl ApiKeyProvider {
    async fn attempt(
        &self,
        key: Secret,
        account_id: Option<String>,
        org_id: Option<String>,
        request: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let kind = self.config.provider.unwrap_or(Kind::Codex);
        let mut provider = HttpProvider::new(
            kind,
            self.config.model_id(),
            key,
            self.config.endpoint.as_deref(),
            account_id,
        )?
        .with_org_id(org_id)
        .with_reasoning_replay(self.config.reasoning_trace);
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
            messages: vec![Message::user("hello")],
            tools: vec![],
            max_output_tokens: 10,
        }
    }

    #[tokio::test]
    async fn go_oauth_is_sent_as_a_bearer_token() {
        let _environment = Environment::clear();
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
            ..Default::default()
        };
        let provider = ApiKeyProvider::new(config).unwrap();
        let headers = exchange(&provider, server).await;
        assert!(headers.contains("authorization: bearer oauth-access"));
        assert!(headers.contains("x-org-id: fixture-org"));
        assert!(!headers.contains("oauth-refresh"));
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
