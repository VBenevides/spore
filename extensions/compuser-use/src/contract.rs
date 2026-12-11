//! Version 1 domain requests. Parsing never grants desktop permissions.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum Tool {
    #[serde(rename = "computer_session")]
    Session,
    #[serde(rename = "computer_observe")]
    Observe,
    #[serde(rename = "computer_execute")]
    Execute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum Mode {
    Desktop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum Access {
    ReadOnly,
    ReadWrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum Delivery {
    Foreground,
    Background,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum SessionRequest {
    Open {
        mode: Mode,
        requested_access: Access,
    },
    Status {
        session_id: String,
    },
    Capabilities {
        session_id: String,
    },
    Cancel {
        session_id: String,
    },
    Close {
        session_id: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct WindowTarget {
    pub window_id: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct Include {
    #[serde(default)]
    pub accessibility: bool,
    #[serde(default)]
    pub screenshot: bool,
    #[serde(default)]
    pub ocr: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum TreeDetail {
    Compact,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct TreeOptions {
    pub detail: TreeDetail,
    pub interactive_only: bool,
    pub max_nodes: usize,
    pub max_bytes: usize,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum ImageFormat {
    Png,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct ImageOptions {
    pub max_width: u32,
    pub format: ImageFormat,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum ObserveRequest {
    ListWindows {
        session_id: String,
    },
    State {
        session_id: String,
        target: WindowTarget,
        include: Include,
        #[serde(default)]
        tree: Option<TreeOptions>,
        #[serde(default)]
        image: Option<ImageOptions>,
    },
    SearchTree {
        session_id: String,
        snapshot_id: String,
        query: String,
    },
    TreePage {
        session_id: String,
        snapshot_id: String,
        offset: usize,
        limit: usize,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct Element {
    pub snapshot_id: String,
    #[serde(rename = "ref")]
    pub reference: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct Point {
    pub frame_id: String,
    pub x_px: f64,
    pub y_px: f64,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum Button {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum Condition {
    Focused { window_id: String },
    Exists { element: Element },
    ValueEquals { element: Element, value: String },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum Action {
    Click {
        #[serde(default)]
        element: Option<Element>,
        #[serde(default)]
        point: Option<Point>,
        #[serde(default)]
        button: Option<Button>,
        #[serde(default)]
        count: Option<u8>,
    },
    Move {
        point: Point,
    },
    Scroll {
        delta_x: f64,
        delta_y: f64,
        #[serde(default)]
        target: Option<Element>,
    },
    TypeText {
        text: String,
        require_focus: bool,
    },
    Keypress {
        keys: Vec<String>,
    },
    Activate {
        element: Element,
    },
    SetValue {
        element: Element,
        value: String,
    },
    FocusWindow {
        window_id: String,
    },
    WaitFor {
        condition: Condition,
        timeout_ms: u64,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct ExecuteRequest {
    pub request_id: String,
    pub session_id: String,
    pub observation_id: String,
    pub target: WindowTarget,
    pub delivery: Delivery,
    pub actions: Vec<Action>,
    #[serde(default)]
    pub observe_after: Include,
    pub deadline_ms: u64,
}

#[derive(Clone)]
pub enum Request {
    Session(SessionRequest),
    Observe(ObserveRequest),
    Execute(ExecuteRequest),
}

impl Request {
    pub fn tool(&self) -> Tool {
        match self {
            Self::Session(_) => Tool::Session,
            Self::Observe(_) => Tool::Observe,
            Self::Execute(_) => Tool::Execute,
        }
    }

    pub fn request_id(&self) -> Option<&str> {
        match self {
            Self::Execute(request) => Some(&request.request_id),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    PermissionDenied,
    ApprovalRequired,
    Unsupported,
    BackgroundUnavailable,
    TargetNotFound,
    StaleSnapshot,
    StaleFrame,
    TargetChanged,
    InputBusy,
    UserIntervened,
    Timeout,
    OutcomeUnknown,
    Cancelled,
    Internal,
    InvalidRequest,
    IncompatibleVersion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Unknown {
    #[serde(rename = "unknown")]
    Outcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Dispatched {
    Known(bool),
    Unknown(Unknown),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineError {
    pub code: ErrorCode,
    pub retryable: bool,
    pub dispatched: Dispatched,
    pub request_id: Option<String>,
    pub action_index: Option<usize>,
    pub message: String,
    pub recovery: String,
}

impl EngineError {
    pub fn rejected(code: ErrorCode) -> Self {
        Self {
            code,
            retryable: false,
            dispatched: Dispatched::Known(false),
            request_id: None,
            action_index: None,
            message: "The request cannot proceed.".into(),
            recovery: "Check the contract and capabilities before another request.".into(),
        }
    }

    pub fn outcome_unknown(request_id: String, action_index: usize) -> Self {
        Self {
            code: ErrorCode::OutcomeUnknown,
            retryable: false,
            dispatched: Dispatched::Unknown(Unknown::Outcome),
            request_id: Some(request_id),
            action_index: Some(action_index),
            message: "The action outcome is unknown.".into(),
            recovery:
                "Observe the target before another attempt. Do not replay input automatically."
                    .into(),
        }
    }
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}
impl std::error::Error for EngineError {}
