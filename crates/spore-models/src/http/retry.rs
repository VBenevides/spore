use crate::ModelError;
use reqwest::{Client, Response, header::HeaderMap};
use std::{error::Error, time::Duration};
use tokio_util::sync::CancellationToken;

fn refused(error: &reqwest::Error) -> bool {
    if !error.is_connect() {
        return false;
    }
    let mut source: &(dyn Error + 'static) = error;
    loop {
        if source
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::ConnectionRefused)
        {
            return true;
        }
        match source.source() {
            Some(next) => source = next,
            None => return false,
        }
    }
}
fn delay(headers: &HeaderMap, attempt: usize) -> Option<Duration> {
    // HTTP-date and excessive guidance are not shortened into an early retry.
    match headers.get("retry-after") {
        Some(value) => value
            .to_str()
            .ok()?
            .parse::<u64>()
            .ok()
            .filter(|seconds| *seconds <= 2)
            .map(Duration::from_secs),
        None => Some(Duration::from_millis(100 << attempt)),
    }
}
async fn backoff(delay: Duration, cancel: &CancellationToken) -> Result<(), ModelError> {
    tokio::select! { _ = cancel.cancelled() => Err(ModelError::Cancelled), _ = tokio::time::sleep(delay) => Ok(()) }
}
fn exhausted(error: ModelError, attempt: usize) -> ModelError {
    if attempt == 0 || matches!(error, ModelError::Cancelled) {
        error
    } else {
        ModelError::RetryExhausted {
            attempts: attempt + 1,
            source: Box::new(error),
        }
    }
}
pub(super) async fn send(
    client: &Client,
    request: reqwest::Request,
    retries: usize,
    cancel: &CancellationToken,
    events: &tokio::sync::mpsc::Sender<crate::ModelEvent>,
) -> Result<(Response, usize), ModelError> {
    for attempt in 0..=retries {
        let outgoing = request
            .try_clone()
            .ok_or_else(|| ModelError::Invalid("request body cannot be safely cloned".into()))?;
        if attempt > 0 {
            let _ = events
                .send(crate::ModelEvent::Activity(
                    crate::RequestActivity::WaitingForModel,
                ))
                .await;
        }
        let result = tokio::select! { _ = cancel.cancelled() => return Err(ModelError::Cancelled), response = client.execute(outgoing) => response };
        match result {
            Ok(response) => {
                if attempt < retries
                    && matches!(response.status().as_u16(), 502..=504)
                    && let Some(wait) = delay(response.headers(), attempt)
                {
                    drop(response);
                    let _ = events
                        .send(crate::ModelEvent::Activity(
                            crate::RequestActivity::Retrying,
                        ))
                        .await;
                    backoff(wait, cancel).await?;
                    continue;
                }
                return Ok((response, attempt));
            }
            Err(error) if attempt < retries && refused(&error) => {
                let _ = events
                    .send(crate::ModelEvent::Activity(
                        crate::RequestActivity::Retrying,
                    ))
                    .await;
                backoff(Duration::from_millis(100 << attempt), cancel).await?;
            }
            Err(source) => {
                let message = if source.is_timeout() {
                    "deadline exceeded"
                } else {
                    "connection failed"
                };
                return Err(exhausted(
                    ModelError::Transport { message, source },
                    attempt,
                ));
            }
        }
    }
    Err(ModelError::Provider(
        "retry budget was exhausted without an outcome".into(),
    ))
}
pub(super) fn rejection(error: ModelError, attempts: usize) -> ModelError {
    exhausted(error, attempts)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_is_not_wrapped_as_exhausted_recovery() {
        assert!(matches!(
            rejection(ModelError::Cancelled, 2),
            ModelError::Cancelled
        ));
    }
    #[test]
    fn retry_guidance_is_never_shortened_or_guessed() {
        let mut headers = HeaderMap::new();
        assert_eq!(delay(&headers, 0), Some(Duration::from_millis(100)));
        headers.insert("retry-after", "2".parse().unwrap());
        assert_eq!(delay(&headers, 0), Some(Duration::from_secs(2)));
        for value in ["120", "Wed, 21 Oct 2030 07:28:00 GMT", "bad"] {
            headers.insert("retry-after", value.parse().unwrap());
            assert!(delay(&headers, 0).is_none());
        }
    }
}
