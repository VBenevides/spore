//! Metadata-only completion logs, including streamed response lifetimes.
use super::{HttpResponse, runtime::Reports};
use futures_util::stream;
use http_body_util::{BodyExt, StreamBody};
use std::{
    io,
    sync::{Arc, Mutex},
    time::Instant,
};

#[derive(Clone, Default)]
pub(super) struct Failure(pub Arc<Mutex<Option<String>>>);

pub(super) struct Record {
    pub reports: Reports,
    pub id: u64,
    pub started: Instant,
    pub status: u16,
    pub failure: Failure,
    pub complete: bool,
}
impl Drop for Record {
    fn drop(&mut self) {
        let error = self.failure.0.lock().expect("proxy failure lock").clone();
        self.reports.finish(
            self.id,
            self.status,
            self.started,
            error.as_deref().or(if self.complete {
                None
            } else {
                Some("Response interrupted before completion")
            }),
        );
    }
}
pub(super) fn record<B>(
    request: &hyper::Request<B>,
    logging: &Option<(Reports, String)>,
) -> Option<Record> {
    let (reports, model) = logging.as_ref()?;
    let method = match request.method().as_str() {
        "GET" => "GET",
        "POST" => "POST",
        _ => "OTHER",
    };
    Some(Record {
        reports: reports.clone(),
        id: reports.begin(method, path(request.uri().path()), model),
        started: Instant::now(),
        status: 499,
        failure: Failure::default(),
        complete: false,
    })
}
pub(super) fn path(path: &str) -> &'static str {
    match path {
        "/v1/models" => "/v1/models",
        "/v1/chat/completions" => "/v1/chat/completions",
        "/v1/responses" => "/v1/responses",
        "/v1/messages" => "/v1/messages",
        "/v1/messages/count_tokens" => "/v1/messages/count_tokens",
        _ => "<unknown endpoint>",
    }
}
pub(super) fn wrap(response: HttpResponse, mut record: Record) -> HttpResponse {
    record.status = response.status().as_u16();
    if let Some(failure) = response.extensions().get::<Failure>() {
        record.failure = failure.clone();
    } else if !response.status().is_success() {
        *record.failure.0.lock().expect("proxy failure lock") =
            Some("HTTP request rejected".to_string());
    }
    let (parts, body) = response.into_parts();
    let stream = stream::unfold((body, record), |(mut body, mut record)| async move {
        match body.frame().await {
            Some(frame) => Some((frame.map_err(io::Error::other), (body, record))),
            None => {
                record.complete = true;
                drop(record);
                None
            }
        }
    });
    hyper::Response::from_parts(parts, BodyExt::boxed(StreamBody::new(stream)))
}
