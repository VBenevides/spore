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
                return list_models(&path, &resolver, created);
            }
            let [openai, anthropic] = config.compatibility.serves(family());
            if path == "/v1/messages/count_tokens" && anthropic {
                return count_tokens(&value);
            }
            let protocol = match path.as_str() {
                "/v1/chat/completions" if openai => Protocol::Chat,
                "/v1/responses" if openai => Protocol::Responses,
                "/v1/messages" if anthropic => Protocol::Messages,
                _ => return error(StatusCode::NOT_FOUND, "API endpoint is disabled or unknown"),
            };
            let mut decoded = match decode::decode(protocol, &value) {
                Ok(value) => value,
                Err(message) => return error(StatusCode::BAD_REQUEST, &message),
            };
            let structured = decoded.response_format.take();
            if let Some(format) = &structured {
                decoded.request.system = structured_system(&decoded.request.system, format);
            }
            let provider = match resolver() {
                Ok(provider) => provider,
                Err(message) => return error(StatusCode::SERVICE_UNAVAILABLE, message),
            };
            let call = Call {
                protocol,
                failure: super::telemetry::Failure::default(),
                model: provider.model().id,
                id: format!(
                    "spore_{created}_{}",
                    REQUEST_ID.fetch_add(1, Ordering::Relaxed)
                ),
                created,
            };
            if decoded.stream {
                stream_response(provider, decoded, call)
            } else {
                complete_once(provider, decoded.request, call, structured.is_some()).await
            }
        })
    })
}

/// Identity of one proxied request.
struct Call {
    failure: super::telemetry::Failure,
    protocol: Protocol,
    model: String,
    id: String,
    created: u64,
}

fn list_models(path: &str, resolver: &Resolver, created: u64) -> HttpResponse {
    if path != "/v1/models" {
        return error(StatusCode::NOT_FOUND, "API endpoint is disabled or unknown");
    }
    match resolver() {
        Ok(provider) => json_response(StatusCode::OK, model_list(&provider.model().id, created)),
        Err(message) => error(StatusCode::SERVICE_UNAVAILABLE, message),
    }
}

fn count_tokens(value: &Value) -> HttpResponse {
    match decode::count_tokens(value) {
        Ok(estimate) => json_response(
            StatusCode::OK,
            json!({
                "input_tokens": estimate,
                "estimate": true,
                "note": "Estimated from content size. The provider reports exact usage on a real request."
            }),
        ),
        Err(message) => error(StatusCode::BAD_REQUEST, &message),
    }
}

/// Turn a client schema request into one bounded instruction. The route has
/// no schema field, so this asks the model for JSON instead of enforcing it.
fn structured_system(system: &str, format: &Value) -> String {
    format!(
        "{}\n\nReturn one JSON value and no other text. Do not use code fences.\nThe value must match this JSON schema:\n{}",
        system.trim_end(),
        format
    )
}

/// Run one request to the end and return the whole reply.
async fn complete_once(
    provider: Arc<dyn Provider>,
    request: spore_models::Request,
    call: Call,
    structured: bool,
) -> HttpResponse {
    let cancel = CancellationToken::new();
    let _guard = cancel.clone().drop_guard();
    let (events, mut incoming) = mpsc::channel(32);
    let future = provider.stream(request, events, cancel);
    tokio::pin!(future);
    let mut open = true;
    let result = loop {
        tokio::select! {
            value = &mut future => break value,
            event = incoming.recv(), if open => { open = event.is_some(); }
        }
    };
    match result {
        Ok(reply) if structured && serde_json::from_str::<Value>(&reply.text).is_err() => error(
            StatusCode::BAD_GATEWAY,
            "Structured output was requested but the provider did not return JSON",
        ),
        Ok(reply) if bounded(&reply) => json_response(
            StatusCode::OK,
            render::reply(
                call.protocol.wire(),
                &reply,
                &call.model,
                &call.id,
                call.created,
            ),
        ),
        Ok(_) => error(
            StatusCode::BAD_GATEWAY,
            "Provider output exceeds the size limit",
        ),
        Err(cause) => {
            let (status, message) = provider_error(&cause);
            error(status, message)
        }
    }
}

/// Stream the reply as server-sent events. Dropping the body cancels the call.
fn stream_response(
    provider: Arc<dyn Provider>,
    decoded: decode::Decoded,
    call: Call,
) -> HttpResponse {
    let cancel = CancellationToken::new();
    let guard = cancel.clone().drop_guard();
    let (events, incoming) = mpsc::channel(32);
    let (outgoing, receiver) = mpsc::channel::<String>(8);
    let body = stream::unfold((receiver, guard), |(mut receiver, guard)| async move {
        receiver.recv().await.map(|text| {
            (
                Ok::<_, io::Error>(Frame::data(Bytes::from(text))),
                (receiver, guard),
            )
        })
    });
    let failure = call.failure.clone();
    tokio::spawn(pump_stream(
        provider, decoded, call, events, incoming, outgoing, cancel,
    ));
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-store")
        .body(BodyExt::boxed(StreamBody::new(body)))
        .expect("static streaming response");
    response.extensions_mut().insert(failure);
    response
}

async fn pump_stream(
    provider: Arc<dyn Provider>,
    decoded: decode::Decoded,
    call: Call,
    events: mpsc::Sender<ModelEvent>,
    mut incoming: mpsc::Receiver<ModelEvent>,
    outgoing: mpsc::Sender<String>,
    cancel: CancellationToken,
) {
    let mut encoding = render::Stream::new(
        call.protocol.wire(),
        call.id,
        call.model,
        call.created,
        decoded.include_usage,
    );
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
                    Err(message) => {
                         *call.failure.0.lock().expect("proxy failure lock") = Some(message.to_string());
                         let _ = outgoing.send(encoding.error(message)).await; return;
                     }
                },
                Some(_) => {},
                None => open = false,
            },
            result = &mut future => {
                let text = match result {
                    Ok(reply) if bounded(&reply) => match encoding.finish(&reply) {
                        Ok(text) => text,
                        Err(message) => {
                            *call.failure.0.lock().expect("proxy failure lock") = Some(message.to_string());
                            encoding.error(message)
                        }
                    },
                    Ok(_) => {
                        *call.failure.0.lock().expect("proxy failure lock") =
                            Some("Provider output exceeds the size limit".to_string());
                        encoding.error("Provider output exceeds the size limit")
                    },
                    Err(cause) => {
                        let message = provider_error(&cause).1;
                        *call.failure.0.lock().expect("proxy failure lock") = Some(message.to_string());
                        encoding.error(message)
                    },
                };
                let _ = outgoing.send(text).await;
                return;
            }
        }
    }
}

/// Re-exported for tests and alternate local hosts.
pub async fn call(handler: &Handler, path: &str, value: Value) -> HttpResponse {
    handler(hyper::Method::POST, path.into(), value).await
}

/// Send a `GET` request to the handler. Tests use this helper.
pub async fn get(handler: &Handler, path: &str) -> HttpResponse {
    handler(hyper::Method::GET, path.into(), Value::Null).await
}
