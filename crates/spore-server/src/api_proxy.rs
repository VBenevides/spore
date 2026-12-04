//! A bounded local HTTP listener. It has no agent or tool-execution interface.
pub mod adapters;
pub mod control;
mod decode;
mod runtime;
mod telemetry;
#[cfg(test)]
mod tests;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited, combinators::BoxBody};
use hyper::{Method, Request, Response, StatusCode, body::Incoming, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use rand::RngCore;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::TcpListener,
    task::{JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;

pub type Body = BoxBody<Bytes, io::Error>;
pub type HttpResponse = Response<Body>;
pub type Handler = Arc<
    dyn Fn(Method, String, Value) -> Pin<Box<dyn Future<Output = HttpResponse> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone, Copy)]
pub struct Limits {
    pub body_bytes: usize,
    pub connections: usize,
    pub request_timeout: Duration,
    pub header_timeout: Duration,
}
impl Limits {
    /// Take the body limit from the saved proxy configuration.
    pub fn from_config(config: &spore_protocol::api_proxy::Config) -> Self {
        Self {
            body_bytes: usize::try_from(config.max_body_bytes).unwrap_or(usize::MAX),
            ..Self::default()
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            body_bytes: 1024 * 1024,
            connections: 16,
            request_timeout: Duration::from_secs(120),
            header_timeout: Duration::from_secs(10),
        }
    }
}

// Deliberately not Debug or Serialize. This key is separate from provider credentials.
pub struct Key(String);
impl Key {
    pub fn path(state: &Path) -> PathBuf {
        spore_harness::state::auth_dir(state).join("api-proxy.key")
    }
    pub fn load_or_create(state: &Path) -> io::Result<Self> {
        use std::io::{Read, Write};
        let directory = spore_harness::state::auth_dir(state);
        spore_harness::state::ensure_private_dir(&directory)?;
        let path = Self::path(state);
        let mut create = std::fs::OpenOptions::new();
        create.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            create.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        match create.open(&path) {
            Ok(mut file) => {
                let mut random = [0u8; 32];
                rand::rngs::OsRng.fill_bytes(&mut random);
                let key: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
                file.write_all(key.as_bytes())?;
                file.sync_all()?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let mut open = std::fs::OpenOptions::new();
        open.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = open.open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::other("proxy key must be a regular private file"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(io::Error::other("proxy key must be owner-only"));
            }
        }
        let mut key = String::new();
        file.take(65).read_to_string(&mut key)?;
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::other("invalid proxy key file"));
        }
        Ok(Self(key))
    }
    fn matches(&self, candidate: &str) -> bool {
        if candidate.len() != self.0.len() {
            return false;
        }
        candidate
            .bytes()
            .zip(self.0.bytes())
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
    }
}

/// Read exactly one value of a header, and refuse repeated headers.
fn single_header<'a>(headers: &'a hyper::HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    value.to_str().ok()
}

/// Accept a bearer token or an Anthropic `x-api-key` value.
///
/// A request that sends both headers must send the same value.
fn credential(headers: &hyper::HeaderMap) -> Option<&str> {
    let bearer = match headers.get_all("authorization").iter().count() {
        0 => None,
        1 => single_header(headers, "authorization")?.strip_prefix("Bearer "),
        _ => return None,
    };
    let api_key = match headers.get_all("x-api-key").iter().count() {
        0 => None,
        1 => Some(single_header(headers, "x-api-key")?),
        _ => return None,
    };
    match (bearer, api_key) {
        (Some(bearer), Some(key)) if bearer != key => None,
        (Some(bearer), _) => Some(bearer),
        (None, Some(key)) => Some(key),
        (None, None) => None,
    }
}

pub fn json_response(status: StatusCode, value: Value) -> HttpResponse {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .header("cache-control", "no-store")
        .body(
            Full::new(Bytes::from(value.to_string()))
                .map_err(|never: Infallible| match never {})
                .boxed(),
        )
        .expect("static response")
}
pub fn error(status: StatusCode, message: &str) -> HttpResponse {
    let mut response = json_response(
        status,
        json!({"type":"error", "error":{"type":"api_error", "message":message}}),
    );
    response
        .extensions_mut()
        .insert(telemetry::Failure(Arc::new(std::sync::Mutex::new(Some(
            message.to_string(),
        )))));
    response
}

async fn request(
    request: Request<Incoming>,
    key: Arc<Key>,
    handler: Handler,
    limits: Limits,
) -> HttpResponse {
    let headers = request.headers();
    if headers.contains_key("origin") || headers.contains_key("sec-fetch-site") {
        return error(StatusCode::FORBIDDEN, "Browser requests are not allowed");
    }
    if !credential(headers).is_some_and(|candidate| key.matches(candidate)) {
        return error(StatusCode::UNAUTHORIZED, "A proxy API key is required");
    }
    let method = request.method().clone();
    if method != Method::POST && method != Method::GET {
        return error(StatusCode::METHOD_NOT_ALLOWED, "Use GET or POST");
    }
    if headers.contains_key("content-encoding") {
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content encoding is not supported",
        );
    }
    let path = request.uri().path().to_string();
    if request.uri().query().is_some() {
        return error(
            StatusCode::BAD_REQUEST,
            "Query parameters are not supported",
        );
    }
    if method == Method::GET {
        if headers.contains_key("content-length") || headers.contains_key("transfer-encoding") {
            return error(
                StatusCode::BAD_REQUEST,
                "A GET request must not carry a body",
            );
        }
        return handler(Method::GET, path, Value::Null).await;
    }
    if !headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .is_some_and(|v| v.trim() == "application/json")
        })
    {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Use application/json");
    }
    let bytes = match Limited::new(request.into_body(), limits.body_bytes)
        .collect()
        .await
    {
        Ok(body) => body.to_bytes(),
        Err(_) => {
            return error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Request body exceeds the size limit",
            );
        }
    };
    let value = match serde_json::from_slice::<Value>(&bytes) {
        Ok(value) if value.is_object() => value,
        _ => return error(StatusCode::BAD_REQUEST, "Request must be a JSON object"),
    };
    handler(Method::POST, path, value).await
}

pub struct Listener {
    port: u16,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}
impl Listener {
    pub async fn start(port: u16, key: Key, handler: Handler, limits: Limits) -> io::Result<Self> {
        Self::start_logged(port, key, handler, limits, None).await
    }
    pub(super) async fn start_logged(
        port: u16,
        key: Key,
        handler: Handler,
        limits: Limits,
        logging: Option<(runtime::Reports, String)>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
        let port = listener.local_addr()?.port();
        let key = Arc::new(key);
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => break,
                    _ = connections.join_next(), if !connections.is_empty() => {},
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break; };
                        if connections.len() >= limits.connections {
                            let logging = logging.clone();
                            let service = service_fn(move |req: Request<Incoming>| {
                                let record = telemetry::record(&req, &logging);
                                async move {
                                    let response = error(StatusCode::SERVICE_UNAVAILABLE, "Proxy concurrency limit reached");
                                    Ok::<_, Infallible>(match record { Some(record) => telemetry::wrap(response, record), None => response })
                                }
                            });
                            let mut builder = hyper::server::conn::http1::Builder::new();
                            builder.keep_alive(false).max_buf_size(16 * 1024);
                            let _ = tokio::time::timeout(Duration::from_millis(50), builder.serve_connection(TokioIo::new(stream), service)).await;
                            continue;
                        }
                        let key = key.clone();
                        let handler = handler.clone();
                        let logging = logging.clone();
                        connections.spawn(async move {
                            let service = service_fn(move |req| {
                                let key = key.clone(); let handler = handler.clone();
                                let record = telemetry::record(&req, &logging);
                                async move {
                                    let response = tokio::time::timeout(limits.request_timeout, request(req, key, handler, limits)).await
                                        .unwrap_or_else(|_| error(StatusCode::GATEWAY_TIMEOUT, "Proxy request timed out"));
                                    Ok::<_, Infallible>(match record { Some(record) => telemetry::wrap(response, record), None => response })
                                }
                            });
                            let mut builder = hyper::server::conn::http1::Builder::new();
                            builder.keep_alive(false).max_buf_size(16 * 1024).timer(TokioTimer::new()).header_read_timeout(limits.header_timeout);
                            let _ = tokio::time::timeout(limits.request_timeout + limits.header_timeout, builder.serve_connection(TokioIo::new(stream), service)).await;
                        });
                    }
                }
            }
            connections.abort_all();
            while connections.join_next().await.is_some() {}
        });
        Ok(Self { port, cancel, task })
    }
    pub fn port(&self) -> u16 {
        self.port
    }
    pub fn running(&self) -> bool {
        !self.task.is_finished()
    }
    pub async fn stop(mut self) {
        self.cancel.cancel();
        let _ = (&mut self.task).await;
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
