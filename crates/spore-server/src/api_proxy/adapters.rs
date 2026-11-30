//! Stateless provider calls. No chat history, journal, agent, or tools are executed.
use super::{
    Handler, HttpResponse,
    decode::{self, Protocol},
    error, json_response,
};
use bytes::Bytes;
use futures_util::stream;
use http_body_util::{BodyExt, StreamBody};
use hyper::{Response, StatusCode, body::Frame};
use serde_json::{Value, json};
use spore_models::{ModelError, ModelEvent, Provider, Reply, render};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub type Resolver = Arc<dyn Fn() -> Result<Arc<dyn Provider>, &'static str> + Send + Sync>;
/// Family the configured route speaks, resolved per request so `current`
/// follows the session's provider instead of the value at start time.
pub type FamilyOf = Arc<dyn Fn() -> spore_protocol::api_proxy::Family + Send + Sync>;
fn created_at() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
static REQUEST_ID: AtomicU64 = AtomicU64::new(1);
fn provider_error(error: &ModelError) -> (StatusCode, &'static str) {
    match error {
        ModelError::Quota => (
            StatusCode::TOO_MANY_REQUESTS,
            "Provider quota is unavailable",
        ),
        ModelError::ContextLimit => (StatusCode::BAD_REQUEST, "Provider context limit exceeded"),
        _ => (StatusCode::BAD_GATEWAY, "Provider request failed"),
    }
}
fn bounded(reply: &Reply) -> bool {
    reply.text.len() <= 8 * 1024 * 1024
        && serde_json::to_vec(&reply.tool_calls).is_ok_and(|v| v.len() <= 1024 * 1024)
}

/// One model entry for `GET /v1/models`. The proxy serves one route.
fn model_list(model: &str, created: u64) -> Value {
    json!({
        "object": "list",
        "data": [{"id": model, "object": "model", "created": created, "owned_by": "spore"}]
    })
}

pub fn handler(config: spore_protocol::api_proxy::Config, resolver: Resolver) -> Handler {
    let family = spore_protocol::api_proxy::route_family(&config.provider_model);
    handler_with_family(config, resolver, Arc::new(move || family))
}

pub fn handler_with_family(
    config: spore_protocol::api_proxy::Config,
    resolver: Resolver,
    family: FamilyOf,
) -> Handler {
    Arc::new(move |method: hyper::Method, path: String, value: Value| {
        let config = config.clone();
        let resolver = resolver.clone();
        let family = family.clone();
        Box::pin(async move {
            let created = created_at();
            if method == hyper::Method::GET {
                if path != "/v1/models" {
                    return error(StatusCode::NOT_FOUND, "API endpoint is disabled or unknown");
                }
                return match resolver() {
                    Ok(provider) => {
                        json_response(StatusCode::OK, model_list(&provider.model().id, created))
                    }
                    Err(message) => error(StatusCode::SERVICE_UNAVAILABLE, message),
                };
            }
            let [openai, anthropic] = config.compatibility.serves(family());
            if path == "/v1/messages/count_tokens" && anthropic {
                let decoded = match decode::count_tokens(&value) {
                    Ok(estimate) => estimate,
                    Err(message) => return error(StatusCode::BAD_REQUEST, message),
                };
                return json_response(
                    StatusCode::OK,
                    json!({
                        "input_tokens": decoded,
                        "estimate": true,
                        "note": "Estimated from content size. The provider reports exact usage on a real request."
                    }),
                );
            }
            let protocol = match path.as_str() {
                "/v1/chat/completions" if openai => Protocol::Chat,
                "/v1/responses" if openai => Protocol::Responses,
                "/v1/messages" if anthropic => Protocol::Messages,
                _ => return error(StatusCode::NOT_FOUND, "API endpoint is disabled or unknown"),
            };
            let decoded = match decode::decode(protocol, &value) {
                Ok(value) => value,
                Err(message) => return error(StatusCode::BAD_REQUEST, message),
            };
            let provider = match resolver() {
                Ok(provider) => provider,
                Err(message) => return error(StatusCode::SERVICE_UNAVAILABLE, message),
            };
            let model = provider.model().id;
            let id = format!(
                "spore_{created}_{}",
                REQUEST_ID.fetch_add(1, Ordering::Relaxed)
            );
            let cancel = CancellationToken::new();
            let guard = cancel.clone().drop_guard();
            let (events, mut incoming) = mpsc::channel(32);
            if !decoded.stream {
                let future = provider.stream(decoded.request, events, cancel);
                tokio::pin!(future);
                let mut open = true;
                let result = loop {
                    tokio::select! {
                        value = &mut future => break value,
                        event = incoming.recv(), if open => { open = event.is_some(); }
                    }
                };
                return match result {
                    Ok(reply) if bounded(&reply) => json_response(
                        StatusCode::OK,
                        render::reply(protocol.wire(), &reply, &model, &id, created),
                    ),
                    Ok(_) => error(
                        StatusCode::BAD_GATEWAY,
                        "Provider output exceeds the size limit",
                    ),
                    Err(cause) => {
                        let (status, message) = provider_error(&cause);
                        error(status, message)
                    }
                };
            }
            let (outgoing, receiver) = mpsc::channel::<String>(8);
            let body = stream::unfold((receiver, guard), |(mut receiver, guard)| async move {
                receiver.recv().await.map(|text| {
                    (
                        Ok::<_, io::Error>(Frame::data(Bytes::from(text))),
                        (receiver, guard),
                    )
                })
            });
            tokio::spawn(async move {
                let mut encoding =
                    render::Stream::new(protocol.wire(), id, model, created, decoded.include_usage);
                if outgoing.send(encoding.start()).await.is_err() {
                    return;
                }
                let future = provider.stream(decoded.request, events, cancel.clone());
                tokio::pin!(future);
                let mut open = true;
                loop {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return,
                        event = incoming.recv(), if open => match event {
                            Some(ModelEvent::TextDelta(delta)) => match encoding.text(&delta) {
                                Ok(text) => if outgoing.send(text).await.is_err() { return; },
                                Err(message) => { let _ = outgoing.send(encoding.error(message)).await; return; }
                            },
                            Some(_) => {},
                            None => open = false,
                        },
                        result = &mut future => {
                            let text = match result {
                                Ok(reply) if bounded(&reply) => match encoding.finish(&reply) { Ok(text) => text, Err(message) => encoding.error(message) },
                                Ok(_) => encoding.error("Provider output exceeds the size limit"),
                                Err(cause) => encoding.error(provider_error(&cause).1),
                            };
                            let _ = outgoing.send(text).await;
                            return;
                        }
                    }
                }
            });
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .header("cache-control", "no-store")
                .body(BodyExt::boxed(StreamBody::new(body)))
                .expect("static streaming response")
        })
    })
}

/// Re-exported for tests and alternate local hosts.
pub async fn call(handler: &Handler, path: &str, value: Value) -> HttpResponse {
    handler(hyper::Method::POST, path.into(), value).await
}

/// Send a `GET` request to the handler. Tests use this helper.
pub async fn get(handler: &Handler, path: &str) -> HttpResponse {
    handler(hyper::Method::GET, path.into(), Value::Null).await
}
