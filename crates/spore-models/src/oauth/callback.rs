//! Single-use, loopback-only OAuth callback. Browser success follows durable storage.
use crate::{ModelError, auth::Secret, http::Kind, oauth::OAuthFlow};
use reqwest::Url;
use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinHandle,
};

pub struct LoopbackCallback {
    receiver: mpsc::Receiver<Callback>,
    task: JoinHandle<()>,
}
pub struct Callback {
    pub input: Result<Secret, ModelError>,
    socket: TcpStream,
}
impl Callback {
    pub async fn reply(mut self, success: bool) {
        let body = if success {
            "Signed in to Spore. You can close this tab."
        } else {
            "Login did not complete. Return to Spore to retry or paste the redirect URL."
        };
        let status = if success { "200 OK" } else { "400 Bad Request" };
        let _ = respond(&mut self.socket, status, body).await;
    }
}
impl OAuthFlow {
    pub fn listen(&self) -> Result<Option<LoopbackCallback>, ModelError> {
        if self.kind != Kind::Codex {
            return Ok(None);
        }
        LoopbackCallback::bind(self, SocketAddr::from((Ipv4Addr::LOCALHOST, 1455)))
            .map(Some)
            .map_err(ModelError::Io)
    }
}
impl LoopbackCallback {
    fn bind(flow: &OAuthFlow, address: SocketAddr) -> io::Result<Self> {
        tokio::runtime::Handle::try_current().map_err(io::Error::other)?;
        let listener = std::net::TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        let listener = TcpListener::from_std(listener)?;
        let port = listener.local_addr()?.port();
        let state = flow.state.clone();
        let (tx, receiver) = mpsc::channel(1);
        let task = tokio::spawn(async move {
            let receive = async {
                // A slow client can occupy only one bounded header read at a time.
                for _ in 0..128 {
                    let Ok((mut socket, peer)) = listener.accept().await else {
                        return;
                    };
                    if !peer.ip().is_loopback() {
                        continue;
                    }
                    let request =
                        tokio::time::timeout(Duration::from_secs(2), read_request(&mut socket))
                            .await;
                    let Ok(Ok(request)) = request else {
                        let _ =
                            respond(&mut socket, "400 Bad Request", "Invalid callback request.")
                                .await;
                        continue;
                    };
                    let Some(input) = validate(&request, state.expose(), port) else {
                        let _ = respond(
                            &mut socket,
                            "400 Bad Request",
                            "Invalid callback. Return to Spore.",
                        )
                        .await;
                        continue;
                    };
                    let _ = tx.send(Callback { input, socket }).await;
                    return;
                }
            };
            let _ = tokio::time::timeout(Duration::from_secs(600), receive).await;
        });
        Ok(Self { receiver, task })
    }
    pub async fn receive(&mut self) -> Option<Callback> {
        self.receiver.recv().await
    }
    pub async fn close(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}
impl Drop for LoopbackCallback {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn read_request(socket: &mut TcpStream) -> io::Result<String> {
    let mut bytes = Vec::new();
    loop {
        let mut chunk = [0; 1024];
        let count = socket.read(&mut chunk).await?;
        if count == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        if bytes.len() + count > 8192 {
            return Err(io::Error::other("callback header too large"));
        }
        bytes.extend_from_slice(&chunk[..count]);
        if bytes.windows(4).any(|part| part == b"\r\n\r\n") {
            return String::from_utf8(bytes).map_err(io::Error::other);
        }
    }
}
/// The request target of a well-formed `GET` request line.
fn request_target(line: &str) -> Option<&str> {
    let mut first = line.split_whitespace();
    if first.next()? != "GET" {
        return None;
    }
    let target = first.next()?;
    if target.len() > 4096
        || !matches!(first.next()?, "HTTP/1.1" | "HTTP/1.0")
        || first.next().is_some()
    {
        return None;
    }
    Some(target)
}

/// The value of the single `Host` header. A repeated or missing header fails.
fn single_host<'a>(lines: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut host = None;
    for line in lines.take_while(|line| !line.is_empty()) {
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("host") && host.replace(value.trim()).is_some() {
            return None;
        }
    }
    host
}

/// Query pairs of the callback URL. A repeated key fails.
fn unique_query(url: &Url) -> Option<std::collections::BTreeMap<String, String>> {
    let mut fields = std::collections::BTreeMap::new();
    for (key, value) in url.query_pairs() {
        if fields
            .insert(key.into_owned(), value.into_owned())
            .is_some()
        {
            return None;
        }
    }
    Some(fields)
}

fn validate(request: &str, state: &str, port: u16) -> Option<Result<Secret, ModelError>> {
    let mut lines = request.split("\r\n");
    let target = request_target(lines.next()?)?;
    let host = single_host(lines)?;
    if ![format!("localhost:{port}"), format!("127.0.0.1:{port}")]
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(host))
    {
        return None;
    }
    // Relative targets only. Never accept a caller-supplied host or alternate path.
    if !target.starts_with("/auth/callback?") {
        return None;
    }
    let url = Url::parse(&format!("http://localhost:{port}{target}")).ok()?;
    if url.path() != "/auth/callback" || url.fragment().is_some() {
        return None;
    }
    let fields = unique_query(&url)?;
    if fields.get("state")?.as_str() != state {
        return None;
    }
    if fields.contains_key("error") {
        return Some(Err(ModelError::Cancelled));
    }
    if fields.get("code")?.is_empty() {
        return None;
    }
    Some(Ok(Secret::new(url)))
}
async fn respond(socket: &mut TcpStream, status: &str, body: &str) -> io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; frame-ancestors 'none'\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        socket.write_all(response.as_bytes()).await?;
        socket.shutdown().await
    })
    .await
    .map_err(|_| io::Error::other("callback response deadline"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request(port: u16, state: &str) -> String {
        format!(
            "GET /auth/callback?code=fixture-code&state={state} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"
        )
    }
    #[test]
    fn callbacks_reject_wrong_state_origin_path_and_duplicate_fields() {
        let valid = request(1455, "expected");
        assert!(validate(&valid, "expected", 1455).unwrap().is_ok());
        for invalid in [
            valid.replace("expected", "wrong"),
            valid.replace("localhost", "evil.example"),
            valid.replace("GET ", "POST "),
            valid.replace("/auth/callback?", "/other?"),
            valid.replace("state=expected", "state=expected&state=expected"),
        ] {
            assert!(validate(&invalid, "expected", 1455).is_none());
        }
        assert!(matches!(
            validate(
                &valid.replace("code=fixture-code", "error=access_denied"),
                "expected",
                1455
            ),
            Some(Err(ModelError::Cancelled))
        ));
    }
    #[tokio::test]
    async fn listener_is_single_use_and_waits_for_durable_confirmation() {
        let flow = OAuthFlow::begin(Kind::Codex).unwrap();
        let address = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap();
        let mut listener = LoopbackCallback::bind(&flow, address).unwrap();
        let mut socket = TcpStream::connect(address).await.unwrap();
        socket
            .write_all(request(address.port(), flow.state.expose()).as_bytes())
            .await
            .unwrap();
        let callback = tokio::time::timeout(Duration::from_secs(2), listener.receive())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            flow.validate_input(callback.input.as_ref().unwrap().expose())
                .unwrap(),
            "fixture-code"
        );
        let mut byte = [0];
        assert!(
            tokio::time::timeout(Duration::from_millis(30), socket.read(&mut byte))
                .await
                .is_err()
        );
        callback.reply(true).await;
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        assert!(response.contains("200 OK"));
        assert!(response.contains("Signed in"));
        assert!(!response.contains("fixture-code"));
        assert!(!response.contains(flow.state.expose()));
    }
    #[tokio::test]
    async fn dropping_listener_releases_port_and_invalid_requests_do_not_consume_login() {
        let flow = OAuthFlow::begin(Kind::Codex).unwrap();
        let address = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap();
        let mut listener = LoopbackCallback::bind(&flow, address).unwrap();
        let mut invalid = TcpStream::connect(address).await.unwrap();
        invalid
            .write_all(request(address.port(), "wrong").as_bytes())
            .await
            .unwrap();
        let mut response = String::new();
        invalid.read_to_string(&mut response).await.unwrap();
        assert!(response.contains("400 Bad Request"));
        let mut valid = TcpStream::connect(address).await.unwrap();
        valid
            .write_all(request(address.port(), flow.state.expose()).as_bytes())
            .await
            .unwrap();
        let callback = listener.receive().await.unwrap();
        callback.reply(false).await;
        drop(listener);
        tokio::task::yield_now().await;
        assert!(std::net::TcpListener::bind(address).is_ok());
    }
}
