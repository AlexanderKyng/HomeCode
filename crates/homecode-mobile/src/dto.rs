use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROTOCOL_VERSION: &str = "1.0";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiErrorEnvelope {
    pub error: ApiErrorBody,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiErrorBody {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub details: Value,
}

impl ApiErrorEnvelope {
    pub fn new(code: &str, message: impl Into<String>, request_id: Option<String>) -> Self {
        Self {
            error: ApiErrorBody {
                code: code.to_string(),
                message: message.into(),
                request_id,
                retryable: false,
                details: Value::Null,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDto {
    pub id: String,
    pub name: String,
    pub working_directory: String,
    #[serde(default)]
    pub git_branch: Option<String>,
    #[serde(default)]
    pub git_dirty: bool,
    #[serde(default)]
    pub git_ahead: i32,
    #[serde(default)]
    pub git_behind: i32,
    #[serde(default)]
    pub conversation_count: i32,
    #[serde(default)]
    pub last_activity_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsageDto {
    #[serde(default)]
    pub context_tokens: u64,
    #[serde(default = "default_context_window")]
    pub context_window_max: u64,
    #[serde(default)]
    pub input_tokens_cumulative: u64,
    #[serde(default)]
    pub output_tokens_cumulative: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

fn default_context_window() -> u64 {
    200_000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerUsageDto {
    pub server_name: String,
    #[serde(default = "default_true")]
    pub connected: bool,
    #[serde(default)]
    pub tool_counts: std::collections::BTreeMap<String, u32>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanStepDto {
    pub id: String,
    pub title: String,
    #[serde(default = "default_plan_pending")]
    pub status: String,
    #[serde(default)]
    pub detail: Option<String>,
}

fn default_plan_pending() -> String {
    "PENDING".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDto {
    pub id: String,
    pub project_id: String,
    pub project_name: String,
    pub title: String,
    #[serde(default)]
    pub parent_session_id: Option<String>,
    pub working_directory: String,
    #[serde(default)]
    pub git_branch: Option<String>,
    #[serde(default)]
    pub git_status_summary: Option<String>,
    #[serde(default = "default_session_status")]
    pub status: String,
    pub origin_device_id: String,
    pub origin_label: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub archived: bool,
    pub model: String,
    pub provider: String,
    pub created_at_ms: i64,
    pub last_activity_ms: i64,
    #[serde(default)]
    pub ended_at_ms: Option<i64>,
    #[serde(default)]
    pub usage: TokenUsageDto,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerUsageDto>,
    #[serde(default)]
    pub plan: Vec<PlanStepDto>,
    #[serde(default)]
    pub pending_interaction_count: u32,
    #[serde(default)]
    pub active_sub_agent_count: u32,
    #[serde(default)]
    pub active_terminal_count: u32,
    #[serde(default)]
    pub modified_file_count: u32,
    #[serde(default)]
    pub last_event_id: Option<String>,
    #[serde(default)]
    pub last_seq: i64,
    // Execution identity is kept separate from conversation identity so a
    // smartphone can anchor its chronometer to a specific execution.
    #[serde(default)]
    pub execution_id: Option<String>,
    #[serde(default)]
    pub execution_origin_device_id: Option<String>,
    #[serde(default)]
    pub execution_origin_client_type: Option<String>,
    #[serde(default)]
    pub execution_started_at_ms: Option<i64>,
    #[serde(default)]
    pub execution_completed_at_ms: Option<i64>,
}

fn default_session_status() -> String {
    "IDLE".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentDto {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub local_uri: Option<String>,
    /// Optional inline payload supplied by the client (base64, bounded by Core).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallDto {
    pub id: String,
    pub session_id: String,
    pub message_id: String,
    pub name: String,
    #[serde(default)]
    pub mcp_server: Option<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default = "empty_object")]
    pub arguments_json: String,
    #[serde(default)]
    pub result_text: Option<String>,
    #[serde(default)]
    pub error_text: Option<String>,
    #[serde(default = "default_running")]
    pub status: String,
    #[serde(default)]
    pub duration_ms: Option<i64>,
    #[serde(default)]
    pub started_at_ms: i64,
    #[serde(default)]
    pub metadata: std::collections::BTreeMap<String, String>,
}

fn empty_object() -> String {
    "{}".to_string()
}

fn default_running() -> String {
    "RUNNING".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageDto {
    pub id: String,
    pub session_id: String,
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub streaming: bool,
    pub created_at_ms: i64,
    #[serde(default)]
    pub attachments: Vec<AttachmentDto>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallDto>,
    #[serde(default)]
    pub error_text: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InteractionOptionDto {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormFieldDto {
    pub id: String,
    pub label: String,
    #[serde(default = "default_text_field")]
    pub field_type: String,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub options: Vec<InteractionOptionDto>,
}

fn default_text_field() -> String {
    "text".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InteractionRequestDto {
    pub id: String,
    pub session_id: String,
    pub agent_id: String,
    pub agent_name: String,
    #[serde(default)]
    pub execution_context: Option<String>,
    pub interaction_type: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub options: Vec<InteractionOptionDto>,
    #[serde(default)]
    pub fields: Vec<FormFieldDto>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_arguments_json: Option<String>,
    #[serde(default)]
    pub permission_scope: Option<String>,
    #[serde(default)]
    pub raw_payload_json: Option<String>,
    #[serde(default)]
    pub resolved: bool,
    #[serde(default)]
    pub resolved_by: Option<String>,
    #[serde(default)]
    pub submitted_summary: Option<String>,
    #[serde(default)]
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubAgentDto {
    pub id: String,
    pub parent_session_id: String,
    #[serde(default)]
    pub parent_sub_agent_id: Option<String>,
    pub name: String,
    pub role: String,
    pub status: String,
    pub started_at_ms: i64,
    #[serde(default)]
    pub ended_at_ms: Option<i64>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub messages: Vec<MessageDto>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallDto>,
    #[serde(default)]
    pub terminal_output: Option<String>,
    #[serde(default)]
    pub result_text: Option<String>,
    #[serde(default)]
    pub children: Vec<SubAgentDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalDto {
    pub id: String,
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub shell: String,
    pub cols: u16,
    pub rows: u16,
    #[serde(default)]
    pub pid: Option<u32>,
    pub status: String,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub last_offset: u64,
    #[serde(default)]
    pub buffered_output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiffDto {
    pub path: String,
    #[serde(default = "default_modified")]
    pub change_type: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub unified_diff: String,
}

fn default_modified() -> String {
    "modified".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshotDto {
    pub session: SessionDto,
    pub messages: Vec<MessageDto>,
    pub interactions: Vec<InteractionRequestDto>,
    pub sub_agents: Vec<SubAgentDto>,
    pub terminals: Vec<TerminalDto>,
    pub diffs: Vec<FileDiffDto>,
    pub last_event_id: String,
    pub last_seq: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageDto<T> {
    pub items: Vec<T>,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreEventEnvelope {
    pub event_id: String,
    pub seq: i64,
    pub protocol_version: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub origin_device_id: Option<String>,
    pub timestamp_ms: i64,
    #[serde(rename = "type")]
    pub event_type: String,
    pub payload_json: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionRequest {
    pub project_id: String,
    #[serde(default)]
    pub title: Option<String>,
    pub origin_device_id: String,
    #[serde(default = "default_origin_label")]
    pub origin_label: String,
    #[serde(default)]
    pub model: Option<String>,
}

fn default_origin_label() -> String {
    "Android".to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSessionRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub archived: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendMessageRequest {
    pub content: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentDto>,
    pub origin_device_id: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionControlRequest {
    pub action: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RespondInteractionRequest {
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default)]
    pub selected_option_ids: Vec<String>,
    #[serde(default)]
    pub free_text: Option<String>,
    #[serde(default)]
    pub form_values: std::collections::BTreeMap<String, String>,
    pub origin_device_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingExchangeRequest {
    pub challenge: String,
    pub device_id: String,
    pub device_label: String,
    pub public_key_spki_base64: String,
    #[serde(default)]
    pub requested_scopes: Vec<String>,
    pub timestamp_ms: i64,
    pub nonce: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingExchangeResponse {
    pub device_id: String,
    pub device_token: String,
    pub server_id: String,
    pub server_name: String,
    pub granted_scopes: Vec<String>,
    pub protocol_version: String,
    pub cert_pin_sha256: Option<String>,
    pub expires_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedDeviceDto {
    pub device_id: String,
    pub label: String,
    pub scopes: Vec<String>,
    pub last_seen_ms: i64,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default)]
    pub connection_status: String,
    #[serde(default)]
    pub connection_type: Option<String>,
    #[serde(default)]
    pub last_connection_ms: Option<i64>,
    #[serde(default)]
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheckResponseDto {
    pub status: String,
    pub protocol_version: String,
    #[serde(default)]
    pub server_id: Option<String>,
    #[serde(default)]
    pub server_name: Option<String>,
    #[serde(default)]
    pub relay_node_id: Option<String>,
    #[serde(default)]
    pub e2e_supported: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdvertisedRoutesDto {
    #[serde(default)]
    pub lan_url: Option<String>,
    #[serde(default)]
    pub direct_remote_url: Option<String>,
    #[serde(default)]
    pub relay_url: Option<String>,
    #[serde(default)]
    pub relay_node_id: Option<String>,
    #[serde(default)]
    pub cert_pin_sha256: Option<String>,
    #[serde(default)]
    pub host_public_key_spki_base64: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateTerminalRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub shell: Option<String>,
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectStatusDto {
    pub enabled: bool,
    pub listening: bool,
    pub lan_url: Option<String>,
    pub relay_url: Option<String>,
    pub relay_connected: bool,
    pub cert_pin_sha256: Option<String>,
    pub active_connections: u32,
}
