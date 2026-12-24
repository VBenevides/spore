use crate::application::quota_model;
use async_trait::async_trait;
use spore_models::{ModelError, ModelEvent, ModelInfo, Provider, Reply, Request, http::Kind};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Try ordered routes only after typed quota exhaustion. Each route rotates
/// its own accounts before this wrapper sees the error.
pub(super) struct QuotaFallbackProvider {
    routes: Vec<Arc<dyn Provider>>,
    provider_ids: Vec<Kind>,
    /// Configured slot of each route, so a switch can be reported by name.
    roles: Vec<&'static str>,
    /// Thinking level each route runs with.
    thinkings: Vec<Option<spore_models::ReasoningEffort>>,
    active_route: Arc<AtomicUsize>,
}

impl QuotaFallbackProvider {
    #[cfg(test)]
    fn new(primary: Arc<dyn Provider>, secondary: Arc<dyn Provider>) -> (Self, Arc<AtomicUsize>) {
        Self::chain(vec![primary, secondary])
    }

    pub(super) fn chain(routes: Vec<Arc<dyn Provider>>) -> (Self, Arc<AtomicUsize>) {
        assert!(!routes.is_empty());
        let active_route = Arc::new(AtomicUsize::new(0));
        (
            Self {
                routes,
                provider_ids: vec![],
                roles: vec![],
                thinkings: vec![],
                active_route: active_route.clone(),
            },
            active_route,
        )
    }

    pub(super) fn with_provider_ids(mut self, providers: Vec<Kind>) -> Self {
        assert_eq!(providers.len(), self.routes.len());
        self.provider_ids = providers;
        self
    }

    pub(super) fn with_roles(mut self, roles: Vec<&'static str>) -> Self {
        assert_eq!(roles.len(), self.routes.len());
        self.roles = roles;
        self
    }

    pub(super) fn with_thinking(
        mut self,
        thinkings: Vec<Option<spore_models::ReasoningEffort>>,
    ) -> Self {
        assert_eq!(thinkings.len(), self.routes.len());
        self.thinkings = thinkings;
        self
    }
}

fn fits_route(route: &dyn Provider, request: &Request) -> bool {
    let model = route.model();
    let needed = request
        .estimated_tokens()
        .saturating_add(request.max_output_tokens);
    model.context_tokens == 0 || needed <= model.context_tokens
}

#[async_trait]
impl Provider for QuotaFallbackProvider {
    fn model(&self) -> ModelInfo {
        let index = self.active_route.load(Ordering::SeqCst);
        self.routes
            .get(index)
            .map_or_else(|| self.routes[0].model(), |route| route.model())
    }

    fn supports_images(&self) -> bool {
        let index = self.active_route.load(Ordering::SeqCst);
        self.routes
            .get(index)
            .is_some_and(|route| route.supports_images())
    }

    fn without_reasoning(&self) -> Option<Arc<dyn Provider>> {
        Some(Arc::new(Self {
            routes: self
                .routes
                .iter()
                .map(|route| route.without_reasoning().unwrap_or_else(|| route.clone()))
                .collect(),
            provider_ids: self.provider_ids.clone(),
            roles: self.roles.clone(),
            thinkings: self.thinkings.clone(),
            active_route: self.active_route.clone(),
        }))
    }

    async fn stream(
        &self,
        request: Request,
        events: mpsc::Sender<ModelEvent>,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        let mut index = self.active_route.load(Ordering::SeqCst);
        let mut exhausted = self
            .provider_ids
            .iter()
            .take(index)
            .copied()
            .collect::<Vec<_>>();
        while let Some(route) = self.routes.get(index) {
            let mut routed = request.clone();
            let model = route.model();
            if model.output_tokens > 0 {
                routed.max_output_tokens = routed.max_output_tokens.min(model.output_tokens);
            }
            if !route.supports_images() {
                routed.strip_images();
            }
            let result = route.stream(routed, events.clone(), cancel.clone()).await;
            match result {
                Err(error) if quota_model(&error) && !cancel.is_cancelled() => {
                    if let Some(provider) = self.provider_ids.get(index) {
                        exhausted.push(*provider);
                    }
                    let Some(next) = (index + 1..self.routes.len()).find(|next| {
                        self.provider_ids
                            .get(*next)
                            .is_none_or(|provider| !exhausted.contains(provider))
                            && fits_route(self.routes[*next].as_ref(), &request)
                    }) else {
                        return Err(error);
                    };
                    // Quota rejection precedes model output; replay is safe.
                    let _ = events
                        .send(ModelEvent::Activity(
                            spore_models::RequestActivity::SwitchingModel,
                        ))
                        .await;
                    index = next;
                    self.active_route.store(index, Ordering::SeqCst);
                    // Announce the move before the new route answers, so the
                    // footer and the notice name the model that is serving.
                    let _ = events
                        .send(ModelEvent::Route {
                            provider: self
                                .provider_ids
                                .get(index)
                                .map(|provider| provider.name().to_string()),
                            model: self.routes[index].model().id,
                            role: self.roles.get(index).map(|role| (*role).to_string()),
                            thinking: self.thinkings.get(index).copied().flatten(),
                            context_tokens: self.routes[index].model().context_tokens,
                        })
                        .await;
                }
                result => return result,
            }
        }
        Err(ModelError::Quota)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spore_models::Message;

    #[derive(Clone)]
    enum Outcome {
        Reply(&'static str),
        Error,
        Quota,
        WrappedQuota,
    }

    struct MockProvider {
        info: ModelInfo,
        outcome: Outcome,
        calls: Arc<AtomicUsize>,
    }

    impl MockProvider {
        fn provider(
            id: &str,
            context_tokens: usize,
            output_tokens: usize,
            tools: bool,
            outcome: Outcome,
        ) -> (Arc<dyn Provider>, Arc<AtomicUsize>) {
            let calls = Arc::new(AtomicUsize::new(0));
            (
                Arc::new(Self {
                    info: ModelInfo {
                        id: id.into(),
                        context_tokens,
                        output_tokens,
                        tools,
                    },
                    outcome,
                    calls: calls.clone(),
                }),
                calls,
            )
        }
    }

    #[async_trait]
    impl Provider for MockProvider {
        fn model(&self) -> ModelInfo {
            self.info.clone()
        }

        async fn stream(
            &self,
            _request: Request,
            _events: mpsc::Sender<ModelEvent>,
            _cancel: CancellationToken,
        ) -> Result<Reply, ModelError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match self.outcome {
                Outcome::Reply(text) => Ok(Reply {
                    text: text.into(),
                    ..Default::default()
                }),
                Outcome::Error => Err(ModelError::Provider("provider failed".into())),
                Outcome::Quota => Err(ModelError::Quota),
                Outcome::WrappedQuota => Err(ModelError::RetryExhausted {
                    attempts: 2,
                    source: Box::new(ModelError::Quota),
                }),
            }
        }
    }

    struct CapturingProvider {
        info: ModelInfo,
        outcome: Outcome,
        images: bool,
        requests: Arc<std::sync::Mutex<Vec<Request>>>,
    }

    impl CapturingProvider {
        fn provider(
            id: &str,
            outcome: Outcome,
            images: bool,
        ) -> (Arc<dyn Provider>, Arc<std::sync::Mutex<Vec<Request>>>) {
            let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
            (
                Arc::new(Self {
                    info: ModelInfo {
                        id: id.into(),
                        context_tokens: 1_000,
                        output_tokens: 20,
                        tools: true,
                    },
                    outcome,
                    images,
                    requests: requests.clone(),
                }),
                requests,
            )
        }
    }

    #[async_trait]
    impl Provider for CapturingProvider {
        fn model(&self) -> ModelInfo {
            self.info.clone()
        }

        fn supports_images(&self) -> bool {
            self.images
        }

        async fn stream(
            &self,
            request: Request,
            _events: mpsc::Sender<ModelEvent>,
            _cancel: CancellationToken,
        ) -> Result<Reply, ModelError> {
            self.requests.lock().unwrap().push(request);
            match self.outcome {
                Outcome::Reply(text) => Ok(Reply {
                    text: text.into(),
                    ..Default::default()
                }),
                Outcome::Error => Err(ModelError::Provider("provider failed".into())),
                Outcome::Quota => Err(ModelError::Quota),
                Outcome::WrappedQuota => Err(ModelError::RetryExhausted {
                    attempts: 2,
                    source: Box::new(ModelError::Quota),
                }),
            }
        }
    }

    fn request() -> Request {
        Request {
            system: "test".into(),
            messages: vec![].into(),
            tools: vec![],
            max_output_tokens: 16,
        }
    }

    fn request_with_image() -> Request {
        let image = spore_models::ImagePart::new(
            "image/png",
            &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00],
            Some("shot.png"),
        )
        .unwrap();
        Request {
            system: "test".into(),
            messages: vec![
                Message::user("look").with_image(image),
                Message::user("plain"),
            ]
            .into(),
            tools: vec![],
            max_output_tokens: 16,
        }
    }

    async fn run(
        provider: &QuotaFallbackProvider,
        cancel: CancellationToken,
    ) -> Result<Reply, ModelError> {
        // The provider announces every route switch through this channel. A
        // bounded, never-drained receiver fills up and blocks sends, so drain
        // it concurrently while the provider streams.
        let (events, mut receiver) = mpsc::channel(8);
        let drain = tokio::spawn(async move { while receiver.recv().await.is_some() {} });
        let result = provider.stream(request(), events, cancel).await;
        // The provider's result is captured first, so aborting the drain can
        // never hide a provider error.
        drain.abort();
        result
    }

    #[tokio::test]
    async fn primary_quota_returns_the_secondary_reply_and_sets_the_flag() {
        let (primary, primary_calls) =
            MockProvider::provider("primary", 100, 10, true, Outcome::Quota);
        let (secondary, secondary_calls) = MockProvider::provider(
            "secondary",
            200,
            20,
            true,
            Outcome::Reply("secondary reply"),
        );
        let (fallback, used) = QuotaFallbackProvider::new(primary, secondary);

        let reply = run(&fallback, CancellationToken::new()).await.unwrap();

        assert_eq!(reply.text, "secondary reply");
        assert_eq!(primary_calls.load(Ordering::SeqCst), 1);
        assert_eq!(secondary_calls.load(Ordering::SeqCst), 1);
        assert_eq!(used.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_quota_fallback_names_the_secondary_route_before_it_replies() {
        let (primary, _) = MockProvider::provider("primary", 100, 10, true, Outcome::Quota);
        let (secondary, _) = MockProvider::provider(
            "deepseek-v4.1-flash",
            200,
            20,
            true,
            Outcome::Reply("secondary reply"),
        );
        let (fallback, used) = QuotaFallbackProvider::new(primary, secondary);
        let fallback = fallback
            .with_roles(vec!["primary", "secondary"])
            .with_thinking(vec![
                Some(spore_models::ReasoningEffort::Medium),
                Some(spore_models::ReasoningEffort::Max),
            ]);
        let (events, mut receiver) = mpsc::channel(8);
        fallback
            .stream(request(), events, CancellationToken::new())
            .await
            .unwrap();

        let mut route = None;
        while let Ok(event) = receiver.try_recv() {
            if let ModelEvent::Route {
                model,
                role,
                thinking,
                ..
            } = event
            {
                route = Some((model, role, thinking));
            }
        }
        assert_eq!(
            route,
            Some((
                "deepseek-v4.1-flash".to_string(),
                Some("secondary".to_string()),
                Some(spore_models::ReasoningEffort::Max)
            )),
            "the move is announced by slot and thinking so the footer follows it"
        );
        assert_eq!(used.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_fallback_route_without_image_support_receives_stripped_images() {
        let (primary, _) = MockProvider::provider("primary", 100, 10, true, Outcome::Quota);
        let (secondary, requests) =
            CapturingProvider::provider("secondary", Outcome::Reply("secondary reply"), false);
        let (fallback, used) = QuotaFallbackProvider::new(primary, secondary);
        assert!(fallback.supports_images());

        let (events, _receiver) = mpsc::channel(4);
        let reply = fallback
            .stream(request_with_image(), events, CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(reply.text, "secondary reply");
        assert_eq!(used.load(Ordering::SeqCst), 1);
        assert!(!fallback.supports_images());
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].messages[0].text, "look");
        assert_eq!(requests[0].messages[1].text, "plain");
        assert!(
            requests[0]
                .messages
                .iter()
                .all(|message| message.images.is_empty())
        );
    }

    #[tokio::test]
    async fn both_attempts_of_a_fallback_receive_the_same_request() {
        let (primary, first) = CapturingProvider::provider("primary", Outcome::Quota, true);
        let (secondary, second) =
            CapturingProvider::provider("secondary", Outcome::Reply("secondary reply"), true);
        let (fallback, _) = QuotaFallbackProvider::new(primary, secondary);
        let (events, _receiver) = mpsc::channel(4);
        fallback
            .stream(request_with_image(), events, CancellationToken::new())
            .await
            .unwrap();

        let (first, second) = (first.lock().unwrap(), second.lock().unwrap());
        assert_eq!(
            serde_json::to_value(&first[0]).unwrap(),
            serde_json::to_value(&second[0]).unwrap()
        );
        assert!(second[0].has_images());
    }

    #[tokio::test]
    async fn wrapped_quota_also_falls_back() {
        let (primary, _) = MockProvider::provider("primary", 100, 10, true, Outcome::WrappedQuota);
        let (secondary, secondary_calls) = MockProvider::provider(
            "secondary",
            100,
            10,
            true,
            Outcome::Reply("secondary reply"),
        );
        let (fallback, used) = QuotaFallbackProvider::new(primary, secondary);

        let reply = run(&fallback, CancellationToken::new()).await.unwrap();

        assert_eq!(reply.text, "secondary reply");
        assert_eq!(secondary_calls.load(Ordering::SeqCst), 1);
        assert_eq!(used.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn later_calls_go_straight_to_the_secondary() {
        let (primary, primary_calls) =
            MockProvider::provider("primary", 100, 10, true, Outcome::Quota);
        let (secondary, secondary_calls) = MockProvider::provider(
            "secondary",
            100,
            10,
            true,
            Outcome::Reply("secondary reply"),
        );
        let (fallback, _) = QuotaFallbackProvider::new(primary, secondary);

        run(&fallback, CancellationToken::new()).await.unwrap();
        run(&fallback, CancellationToken::new()).await.unwrap();

        assert_eq!(primary_calls.load(Ordering::SeqCst), 1);
        assert_eq!(secondary_calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn non_quota_errors_do_not_fall_back() {
        let (primary, _) = MockProvider::provider("primary", 100, 10, true, Outcome::Error);
        let (secondary, secondary_calls) = MockProvider::provider(
            "secondary",
            100,
            10,
            true,
            Outcome::Reply("secondary reply"),
        );
        let (fallback, used) = QuotaFallbackProvider::new(primary, secondary);

        assert!(matches!(
            run(&fallback, CancellationToken::new()).await,
            Err(ModelError::Provider(_))
        ));
        assert_eq!(secondary_calls.load(Ordering::SeqCst), 0);
        assert_eq!(used.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn primary_success_does_not_fall_back() {
        let (primary, _) =
            MockProvider::provider("primary", 100, 10, true, Outcome::Reply("primary reply"));
        let (secondary, secondary_calls) = MockProvider::provider(
            "secondary",
            100,
            10,
            true,
            Outcome::Reply("secondary reply"),
        );
        let (fallback, used) = QuotaFallbackProvider::new(primary, secondary);

        let reply = run(&fallback, CancellationToken::new()).await.unwrap();

        assert_eq!(reply.text, "primary reply");
        assert_eq!(secondary_calls.load(Ordering::SeqCst), 0);
        assert_eq!(used.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn cancellation_keeps_the_quota_error_without_falling_back() {
        let (primary, _) = MockProvider::provider("primary", 100, 10, true, Outcome::Quota);
        let (secondary, secondary_calls) = MockProvider::provider(
            "secondary",
            100,
            10,
            true,
            Outcome::Reply("secondary reply"),
        );
        let (fallback, used) = QuotaFallbackProvider::new(primary, secondary);
        let cancel = CancellationToken::new();
        cancel.cancel();

        assert!(matches!(
            run(&fallback, cancel).await,
            Err(ModelError::Quota)
        ));
        assert_eq!(secondary_calls.load(Ordering::SeqCst), 0);
        assert_eq!(used.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_consumed_side_call_flag_sends_the_next_call_back_to_primary() {
        let (primary, primary_calls) =
            MockProvider::provider("primary", 100, 10, true, Outcome::Quota);
        let (secondary, secondary_calls) = MockProvider::provider(
            "secondary",
            100,
            10,
            true,
            Outcome::Reply("secondary reply"),
        );
        let (fallback, used) = QuotaFallbackProvider::new(primary, secondary);

        // A side call uses the secondary and leaves the flag for the app.
        run(&fallback, CancellationToken::new()).await.unwrap();
        assert_eq!(used.load(Ordering::SeqCst), 1);

        // Promotion resets the flag; the next main call starts on the primary.
        assert_eq!(super::super::take_quota_fallback(&Some(used.clone())), 1);
        run(&fallback, CancellationToken::new()).await.unwrap();
        assert_eq!(primary_calls.load(Ordering::SeqCst), 2);
        assert_eq!(secondary_calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn fallback_skips_a_route_that_cannot_hold_the_request() {
        let (primary, _) = MockProvider::provider("primary", 100, 20, true, Outcome::Quota);
        let (small, small_calls) = MockProvider::provider("small", 5, 20, true, Outcome::Quota);
        let (large, large_calls) =
            MockProvider::provider("large", 100, 20, true, Outcome::Reply("large reply"));
        let (chain, _) = QuotaFallbackProvider::chain(vec![primary, small, large]);

        assert_eq!(
            run(&chain, CancellationToken::new()).await.unwrap().text,
            "large reply"
        );
        assert_eq!(small_calls.load(Ordering::SeqCst), 0);
        assert_eq!(large_calls.load(Ordering::SeqCst), 1);
        assert_eq!(chain.model().context_tokens, 100);
    }

    #[tokio::test]
    async fn all_seven_routes_are_ordered_and_the_successful_route_stays_active() {
        let mut routes = vec![];
        let mut calls = vec![];
        for (index, name) in [
            "primary",
            "secondary",
            "tertiary",
            "quaternary",
            "quinary",
            "senary",
            "septenary",
        ]
        .into_iter()
        .enumerate()
        {
            let outcome = if index == 6 {
                Outcome::Reply("seventh reply")
            } else {
                Outcome::Quota
            };
            let (provider, count) =
                MockProvider::provider(name, 100 - index * 10, 20 - index, true, outcome);
            routes.push(provider);
            calls.push(count);
        }
        let (chain, used) = QuotaFallbackProvider::chain(routes);
        assert_eq!(
            run(&chain, CancellationToken::new()).await.unwrap().text,
            "seventh reply"
        );
        assert_eq!(used.load(Ordering::SeqCst), 6);
        assert!(calls.iter().all(|count| count.load(Ordering::SeqCst) == 1));
        run(&chain, CancellationToken::new()).await.unwrap();
        assert!(
            calls[..6]
                .iter()
                .all(|count| count.load(Ordering::SeqCst) == 1)
        );
        assert_eq!(calls[6].load(Ordering::SeqCst), 2);
        assert_eq!(chain.model().context_tokens, 40);
        assert_eq!(chain.model().output_tokens, 14);
    }

    #[tokio::test]
    async fn later_models_of_an_exhausted_provider_are_skipped() {
        let (primary, _) = MockProvider::provider("primary", 100, 20, true, Outcome::Quota);
        let (secondary, _) = MockProvider::provider("secondary", 100, 20, true, Outcome::Quota);
        let (tertiary, calls) =
            MockProvider::provider("tertiary", 100, 20, true, Outcome::Reply("must not run"));
        let (quaternary, _) =
            MockProvider::provider("quaternary", 100, 20, true, Outcome::Reply("fourth reply"));
        let (chain, used) =
            QuotaFallbackProvider::chain(vec![primary, secondary, tertiary, quaternary]);
        let chain = chain.with_provider_ids(vec![
            Kind::Codex,
            Kind::Claude,
            Kind::Codex,
            Kind::OpenCodeGo,
        ]);
        assert_eq!(
            run(&chain, CancellationToken::new()).await.unwrap().text,
            "fourth reply"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(used.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn all_routes_exhausted_is_bounded_and_preserves_the_quota_error() {
        let mut routes = vec![];
        let mut calls = vec![];
        for name in ["primary", "secondary", "tertiary", "quaternary"] {
            let (provider, count) =
                MockProvider::provider(name, 100, 20, true, Outcome::WrappedQuota);
            routes.push(provider);
            calls.push(count);
        }
        let (chain, used) = QuotaFallbackProvider::chain(routes);
        assert!(matches!(
            run(&chain, CancellationToken::new()).await,
            Err(ModelError::RetryExhausted { .. })
        ));
        assert!(calls.iter().all(|count| count.load(Ordering::SeqCst) == 1));
        assert_eq!(used.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn non_quota_failure_on_a_later_route_does_not_advance_again() {
        let (primary, _) = MockProvider::provider("primary", 100, 20, true, Outcome::Quota);
        let (secondary, _) = MockProvider::provider("secondary", 100, 20, true, Outcome::Error);
        let (tertiary, calls) =
            MockProvider::provider("tertiary", 100, 20, true, Outcome::Reply("unused"));
        let (chain, _) = QuotaFallbackProvider::chain(vec![primary, secondary, tertiary]);
        assert!(matches!(
            run(&chain, CancellationToken::new()).await,
            Err(ModelError::Provider(_))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn model_metadata_names_the_active_route() {
        let (primary, _) = MockProvider::provider("primary", 100, 10, true, Outcome::Quota);
        let (secondary, _) = MockProvider::provider("secondary", 50, 20, false, Outcome::Quota);
        let (fallback, _) = QuotaFallbackProvider::new(primary, secondary);

        let model = fallback.model();
        assert_eq!(model.id, "primary");
        assert_eq!(model.context_tokens, 100);
        assert_eq!(model.output_tokens, 10);
        assert!(model.tools);
    }
}
