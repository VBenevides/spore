//! Result metadata and runtime records. These records do not confer authority.
use crate::{Access, Mode};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Created,
    Authorizing,
    Ready,
    Observing,
    Executing,
    Cancelling,
    Closed,
    Failed,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub generation: u64,
    pub owner: String,
    pub mode: Mode,
    pub access: Access,
    pub state: SessionState,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Window {
    pub id: String,
    pub app_id: String,
    pub compositor_id: String,
    pub process_id: Option<u32>,
    pub process_start: Option<u64>,
    pub title: String,
    pub bounds: Bounds,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AxNode {
    #[serde(rename = "ref")]
    pub reference: String,
    pub role: String,
    pub name: String,
    pub states: Vec<String>,
    pub actions: Vec<String>,
    pub bounds: Option<Bounds>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    pub session_id: String,
    pub generation: u64,
    pub window_id: String,
    pub timestamp_ms: u64,
    pub nodes: Vec<AxNode>,
    pub truncated: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Frame {
    pub id: String,
    pub session_id: String,
    pub generation: u64,
    pub window_id: String,
    pub width_px: u32,
    pub height_px: u32,
    pub crop: Bounds,
    pub scale_x: f64,
    pub scale_y: f64,
    pub layout_revision: u64,
    pub timestamp_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Observation {
    pub id: String,
    pub session_id: String,
    pub generation: u64,
    pub window_id: String,
    pub timestamp_ms: u64,
    pub snapshot_id: Option<String>,
    pub frame: Option<Frame>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct InputLease {
    pub id: String,
    pub owner: String,
    pub session_id: String,
    pub generation: u64,
    pub seat: String,
    pub expires_at_ms: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Capability {
    pub available: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Capabilities {
    pub compositor: String,
    pub window_capture: Capability,
    pub accessibility: Capability,
    pub foreground_input: Capability,
    pub background_input: Capability,
    pub window_list: Capability,
    pub window_focus: Capability,
}
