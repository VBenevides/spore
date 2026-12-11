use crate::*;
use serde::de::DeserializeOwned;
use std::time::{Duration, Instant};

/// Construct only through validation. This is not authorization.
pub struct ValidatedCall {
    request: Request,
    deadline: Instant,
}

impl std::fmt::Debug for ValidatedCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ValidatedCall")
            .field("tool", &self.request.tool())
            .finish_non_exhaustive()
    }
}

impl ValidatedCall {
    pub fn request(&self) -> &Request {
        &self.request
    }
    pub fn deadline(&self) -> Instant {
        self.deadline
    }
}

fn bad() -> EngineError {
    EngineError::rejected(ErrorCode::InvalidRequest)
}
fn require(condition: bool) -> Result<(), EngineError> {
    if condition { Ok(()) } else { Err(bad()) }
}
pub(crate) fn id(value: &str) -> Result<(), EngineError> {
    require(
        !value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')),
    )
}
fn text(value: &str) -> Result<(), EngineError> {
    require(value.len() <= MAX_TEXT_BYTES)
}
fn target(value: &WindowTarget) -> Result<(), EngineError> {
    id(&value.window_id)
}
fn element(value: &Element) -> Result<(), EngineError> {
    id(&value.snapshot_id)?;
    id(&value.reference)
}
fn point(value: &Point) -> Result<(), EngineError> {
    id(&value.frame_id)?;
    require(
        value.x_px.is_finite() && value.y_px.is_finite() && value.x_px >= 0.0 && value.y_px >= 0.0,
    )
}
fn include(value: &Include) -> Result<(), EngineError> {
    if value.ocr {
        Err(EngineError::rejected(ErrorCode::Unsupported))
    } else {
        Ok(())
    }
}
fn key(value: &str) -> bool {
    const NAMES: &[&str] = &[
        "Control",
        "Alt",
        "Shift",
        "Super",
        "Enter",
        "Escape",
        "Tab",
        "Space",
        "Backspace",
        "Delete",
        "Left",
        "Right",
        "Up",
        "Down",
        "Home",
        "End",
        "PageUp",
        "PageDown",
        "F1",
        "F2",
        "F3",
        "F4",
        "F5",
        "F6",
        "F7",
        "F8",
        "F9",
        "F10",
        "F11",
        "F12",
    ];
    NAMES.contains(&value)
        || (value.chars().count() == 1 && value.chars().all(|character| !character.is_control()))
}
fn action(value: &Action, deadline_ms: u64) -> Result<(), EngineError> {
    match value {
        Action::Click {
            element: semantic,
            point: coordinate,
            count,
            ..
        } => {
            require(semantic.is_some() != coordinate.is_some())?;
            require((1..=3).contains(&count.unwrap_or(1)))?;
            if let Some(value) = semantic {
                element(value)?;
            }
            if let Some(value) = coordinate {
                point(value)?;
            }
        }
        Action::Move { point: value } => point(value)?,
        Action::Scroll {
            delta_x,
            delta_y,
            target,
        } => {
            require(delta_x.is_finite() && delta_y.is_finite())?;
            if let Some(value) = target {
                element(value)?;
            }
        }
        Action::TypeText {
            text: value,
            require_focus,
        } => {
            text(value)?;
            require(*require_focus)?;
        }
        Action::Keypress { keys } => {
            require(!keys.is_empty() && keys.len() <= 8)?;
            for (index, value) in keys.iter().enumerate() {
                require(key(value) && !keys[..index].contains(value))?;
            }
        }
        Action::Activate { element: value } => element(value)?,
        Action::SetValue {
            element: reference,
            value,
        } => {
            element(reference)?;
            text(value)?;
        }
        Action::FocusWindow { window_id } => id(window_id)?,
        Action::WaitFor {
            condition,
            timeout_ms,
        } => {
            require(*timeout_ms > 0 && *timeout_ms <= deadline_ms)?;
            match condition {
                Condition::Focused { window_id } => id(window_id)?,
                Condition::Exists { element: value } => element(value)?,
                Condition::ValueEquals {
                    element: reference,
                    value,
                } => {
                    element(reference)?;
                    text(value)?;
                }
            }
        }
    }
    Ok(())
}

pub fn validate_version(version: &str) -> Result<(), EngineError> {
    let incompatible = || EngineError::rejected(ErrorCode::IncompatibleVersion);
    let (major, minor) = version.split_once('.').ok_or_else(incompatible)?;
    for component in [major, minor] {
        if component.is_empty()
            || component.len() > 9
            || !component.bytes().all(|byte| byte.is_ascii_digit())
            || (component.len() > 1 && component.starts_with('0'))
        {
            return Err(incompatible());
        }
    }
    if major != "1" {
        return Err(incompatible());
    }
    Ok(())
}

/// `received` and `now` must come from a trusted monotonic clock, not JSON.
pub fn validate(
    request: Request,
    version: &str,
    received: Instant,
    now: Instant,
) -> Result<ValidatedCall, EngineError> {
    validate_version(version)?;
    let result = validate_request(&request);
    if let Err(mut error) = result {
        error.request_id = request
            .request_id()
            .filter(|value| id(value).is_ok())
            .map(str::to_owned);
        return Err(error);
    }
    let timeout = match &request {
        Request::Execute(value) => value.deadline_ms,
        _ => 5000,
    };
    let deadline = received
        .checked_add(Duration::from_millis(timeout))
        .ok_or_else(bad)?;
    if now < received || now >= deadline {
        let mut error = EngineError::rejected(ErrorCode::Timeout);
        error.request_id = request.request_id().map(str::to_owned);
        return Err(error);
    }
    Ok(ValidatedCall { request, deadline })
}

fn validate_request(request: &Request) -> Result<(), EngineError> {
    match request {
        Request::Session(value) => match value {
            SessionRequest::Open { .. } => Ok(()),
            SessionRequest::Status { session_id }
            | SessionRequest::Capabilities { session_id }
            | SessionRequest::Cancel { session_id }
            | SessionRequest::Close { session_id } => id(session_id),
        },
        Request::Observe(value) => match value {
            ObserveRequest::ListWindows { session_id } => id(session_id),
            ObserveRequest::State {
                session_id,
                target: window,
                include: options,
                tree,
                image,
            } => {
                id(session_id)?;
                target(window)?;
                include(options)?;
                if let Some(tree) = tree {
                    require(
                        options.accessibility
                            && (1..=500).contains(&tree.max_nodes)
                            && (1..=16384).contains(&tree.max_bytes),
                    )?;
                }
                if let Some(image) = image {
                    require(options.screenshot && (1..=4096).contains(&image.max_width))?;
                }
                Ok(())
            }
            ObserveRequest::SearchTree {
                session_id,
                snapshot_id,
                query,
            } => {
                id(session_id)?;
                id(snapshot_id)?;
                require(query.len() <= 4096)
            }
            ObserveRequest::TreePage {
                session_id,
                snapshot_id,
                limit,
                ..
            } => {
                id(session_id)?;
                id(snapshot_id)?;
                require((1..=500).contains(limit))
            }
        },
        Request::Execute(value) => {
            id(&value.request_id)?;
            id(&value.session_id)?;
            id(&value.observation_id)?;
            target(&value.target)?;
            require(
                (1..=MAX_ACTIONS).contains(&value.actions.len())
                    && (1..=MAX_DEADLINE_MS).contains(&value.deadline_ms),
            )?;
            include(&value.observe_after)?;
            for (index, entry) in value.actions.iter().enumerate() {
                if let Err(mut error) = action(entry, value.deadline_ms) {
                    error.action_index = Some(index);
                    return Err(error);
                }
            }
            Ok(())
        }
    }
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, EngineError> {
    serde_json::from_slice(bytes).map_err(|_| bad())
}

pub fn parse(tool: Tool, bytes: &[u8]) -> Result<Request, EngineError> {
    require(!bytes.is_empty() && bytes.len() <= MAX_FRAME_BYTES)?;
    match tool {
        Tool::Session => decode(bytes).map(Request::Session),
        Tool::Observe => decode(bytes).map(Request::Observe),
        Tool::Execute => decode(bytes).map(Request::Execute),
    }
}

pub fn invoke(
    backend: &mut dyn Backend,
    request: Request,
    version: &str,
    received: Instant,
    now: Instant,
) -> Result<serde_json::Value, EngineError> {
    let validated = validate(request, version, received, now)?;
    backend.call(&validated).map_err(|mut error| {
        if error.request_id.is_none() {
            error.request_id = validated.request.request_id().map(str::to_owned);
        }
        error
    })
}

pub fn invoke_json(
    backend: &mut dyn Backend,
    tool: Tool,
    bytes: &[u8],
    version: &str,
    received: Instant,
    now: Instant,
) -> Result<serde_json::Value, EngineError> {
    validate_version(version)?;
    invoke(backend, parse(tool, bytes)?, version, received, now)
}
