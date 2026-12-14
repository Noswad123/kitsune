use serde::{Deserialize, Serialize};

fn default_binary() -> String {
    "kitsune".into()
}
fn default_read_bytes() -> u32 {
    4 * 1024 * 1024
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentConnectParams {
    pub target: String,
    pub session: String,
    #[serde(default = "default_binary")]
    pub binary: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentInventory {
    pub target: AttachmentTarget,
    pub revision: u64,
    pub runtime: Option<super::RuntimeDescription>,
    pub age_ms: Option<u64>,
    pub stale: bool,
    pub refreshing: bool,
    pub error: Option<super::ErrorBody>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentFocusParams {
    pub target: AttachmentTarget,
    pub expected_incarnation: String,
    pub workspace_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachmentFocusTargetParams {
    pub target: AttachmentTarget,
    pub expected_incarnation: String,
    pub focus: super::RuntimeFocusTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentFocusTargetStatus {
    pub operation: AttachmentOperationRef,
    pub expected_incarnation: String,
    pub focus: super::RuntimeFocusTarget,
    pub state: AttachmentFocusState,
    pub error: Option<super::ErrorBody>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentOperationRef {
    pub target: AttachmentTarget,
    pub operation_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentFocusState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Superseded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentFocusStatus {
    pub operation: AttachmentOperationRef,
    pub workspace_id: String,
    pub expected_incarnation: String,
    pub state: AttachmentFocusState,
    pub error: Option<super::ErrorBody>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentPasteParams {
    pub target: AttachmentTarget,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentOpenParams {
    pub target: String,
    pub session: String,
    #[serde(default = "default_binary")]
    pub binary: String,
    pub expected_incarnation: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentTarget {
    pub attachment_id: String,
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentReadParams {
    pub attachment_id: String,
    pub generation: u64,
    pub after_cursor: Option<u64>,
    /// Budget for serialized complete frames (1024..=4194304 bytes).
    /// Attachment metadata adds at most 16 KiB, excluding the API envelope/request ID.
    #[serde(default = "default_read_bytes")]
    #[schemars(range(min = 1024, max = 4_194_304))]
    pub max_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentWriteParams {
    pub attachment_id: String,
    pub generation: u64,
    pub data_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentResizeParams {
    pub attachment_id: String,
    pub generation: u64,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentPhase {
    Opening,
    AwaitingFrame,
    Ready,
    Resyncing,
    Closing,
    Closed,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentGeometry {
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentModes {
    pub mouse_capture: bool,
    pub kitty_report_all: bool,
    pub prefix_input_source: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentInfo {
    pub attachment_id: String,
    pub generation: u64,
    pub phase: AttachmentPhase,
    pub status_revision: u64,
    pub target: String,
    pub session: String,
    #[serde(default = "default_binary")]
    pub binary: String,
    pub expected_incarnation: String,
    pub discovered_incarnation: Option<String>,
    pub requested_geometry: AttachmentGeometry,
    pub observed_geometry: Option<AttachmentGeometry>,
    pub modes: AttachmentModes,
    pub cache_valid: bool,
    pub first_cursor: Option<u64>,
    pub last_cursor: Option<u64>,
    pub error: Option<super::ErrorBody>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentFrame {
    pub cursor: u64,
    pub seq: u64,
    pub cols: u16,
    pub rows: u16,
    pub full: bool,
    pub data_base64: String,
}
