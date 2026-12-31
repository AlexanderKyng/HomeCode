use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::dto::*;
use crate::hub::{ApiError, MobileHub};
use crate::terminal::OutputChunk;

pub fn router(hub: Arc<MobileHub>) -> Router {
    Router::new()
        .route("/api/v1/health", get(health))
        .route("/api/v1/connect/routes", get(connect_routes))
        .route("/api/v1/pairing/exchange", post(pairing_exchange))
        .route("/api/v1/devices", get(list_devices))
        .route("/api/v1/devices/current", delete(revoke_current_device))
        .route("/api/v1/projects", get(list_projects))
        .route("/api/v1/sessions", get(list_sessions).post(create_session))
        .route(
            "/api/v1/sessions/{session_id}",
            patch(update_session).delete(delete_session),
        )
        .route(
            "/api/v1/sessions/{session_id}/snapshot",
            get(session_snapshot),
        )
        .route(
            "/api/v1/sessions/{session_id}/messages",
            get(list_messages).post(send_message),
        )
        .route(
            "/api/v1/sessions/{session_id}/control",
            post(control_session),
        )
        .route(
            "/api/v1/sessions/{session_id}/interactions/{interaction_id}/respond",
            post(respond_interaction),
        )
        .route(
            "/api/v1/sessions/{session_id}/subagents",
            get(list_subagents),
        )
        .route("/api/v1/sessions/{session_id}/diffs", get(list_diffs))
        .route(
            "/api/v1/sessions/{session_id}/terminals",
            get(list_terminals).post(create_terminal),
        )
        .route(
            "/api/v1/sessions/{session_id}/terminals/{terminal_id}/terminate",
            post(terminate_terminal),
        )
        .route(
            "/api/v1/sessions/{session_id}/terminals/{terminal_id}/ws",
            get(terminal_ws),
        )
        .route("/api/v1/events", get(events_sse))
        .with_state(hub)
}

fn json_response(status: StatusCode, value: Value) -> Response {
    let mut resp = (status, Json(value)).into_response();
    resp.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    resp
}

fn error_response(err: ApiError, headers: &HeaderMap) -> Response {
    let mut envelope = err.envelope;
    if let Some(req_id) = headers.get("x-request-id").and_then(|v| v.to_str().ok()) {
        envelope.error.request_id = Some(req_id.to_string());
    }
    let resp = json_response(
        StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        serde_json::to_value(envelope)
            .unwrap_or_else(|_| json!({"error":{"code":"INTERNAL_ERROR"}})),
    );
    if let Ok(v) = HeaderValue::from_str(&err.status.to_string()) {
        let _ = v;
    }
    resp
}

fn require_protocol(headers: &HeaderMap) -> Result<(), ApiError> {
    let protocol = headers
        .get("x-homecode-protocol")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if protocol.is_empty() || !protocol.starts_with("1.") {
        return Err(ApiError::new(
            "UPGRADE_REQUIRED",
            "Unsupported or missing X-HomeCode-Protocol header",
        ));
    }
    Ok(())
}

fn auth(hub: &MobileHub, headers: &HeaderMap) -> Result<crate::hub::AuthContext, ApiError> {
    hub.authenticate(headers)
}

async fn health(State(hub): State<Arc<MobileHub>>, headers: HeaderMap) -> Response {
    if let Err(e) = require_protocol(&headers) {
        return error_response(e, &headers);
    }
    let settings = hub.settings();
    let dto = HealthCheckResponseDto {
        status: "ok".to_string(),
        protocol_version: PROTOCOL_VERSION.to_string(),
        server_id: Some(hub.identity.server_id.clone()),
        server_name: Some(settings.server_name.clone()),
        relay_node_id: settings.relay.as_ref().map(|r| r.node_id.clone()),
        e2e_supported: settings.relay.is_some(),
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(dto).unwrap_or_else(|_| json!({})),
    )
}

async fn connect_routes(State(hub): State<Arc<MobileHub>>, headers: HeaderMap) -> Response {
    if let Err(e) = require_protocol(&headers) {
        return error_response(e, &headers);
    }
    let settings = hub.settings();
    let dto = AdvertisedRoutesDto {
        lan_url: settings.lan_url.clone(),
        direct_remote_url: None,
        relay_url: settings.relay.as_ref().map(|r| r.public_url.clone()),
        relay_node_id: settings.relay.as_ref().map(|r| r.node_id.clone()),
        cert_pin_sha256: Some(hub.identity.cert_pin_sha256.clone()),
        host_public_key_spki_base64: Some(hub.identity.public_key_spki_base64.clone()),
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(dto).unwrap_or_else(|_| json!({})),
    )
}

async fn pairing_exchange(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Json(req): Json<PairingExchangeRequest>,
) -> Response {
    if let Err(e) = require_protocol(&headers) {
        return error_response(e, &headers);
    }
    let ip = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .unwrap_or("unknown")
        .to_string();
    match hub.exchange_pairing(req, &ip) {
        Ok(resp) => json_response(
            StatusCode::OK,
            serde_json::to_value(resp).unwrap_or_else(|_| json!({})),
        ),
        Err(e) => error_response(e, &headers),
    }
}

async fn list_devices(State(hub): State<Arc<MobileHub>>, headers: HeaderMap) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:read") {
        return error_response(e, &headers);
    }
    match hub.list_devices() {
        Ok(list) => json_response(
            StatusCode::OK,
            serde_json::to_value(list).unwrap_or_else(|_| json!([])),
        ),
        Err(e) => error_response(e, &headers),
    }
}

async fn revoke_current_device(State(hub): State<Arc<MobileHub>>, headers: HeaderMap) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    match hub.revoke_device(&ctx.device_id) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => error_response(e, &headers),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageQuery {
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    include_archived: Option<bool>,
}

fn page_params(q: &PageQuery) -> Result<(usize, usize), ApiError> {
    let offset = q
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<usize>()
                .map_err(|_| ApiError::bad_request("Invalid pagination cursor"))
        })
        .transpose()?
        .unwrap_or(0);
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    Ok((offset, limit))
}

async fn list_projects(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:read") {
        return error_response(e, &headers);
    }
    let (offset, limit) = match page_params(&q) {
        Ok(v) => v,
        Err(e) => return error_response(e, &headers),
    };
    match hub.list_projects() {
        Ok(all) => {
            let total = all.len();
            let items: Vec<ProjectDto> = all.into_iter().skip(offset).take(limit).collect();
            let has_more = offset + items.len() < total;
            let page = PageDto {
                items,
                next_cursor: has_more.then(|| (offset + limit).to_string()),
                has_more,
            };
            json_response(
                StatusCode::OK,
                serde_json::to_value(page).unwrap_or_else(|_| json!({})),
            )
        }
        Err(e) => error_response(e, &headers),
    }
}

async fn list_sessions(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:read") {
        return error_response(e, &headers);
    }
    let (offset, limit) = match page_params(&q) {
        Ok(v) => v,
        Err(e) => return error_response(e, &headers),
    };
    let include_archived = q.include_archived.unwrap_or(false);
    match hub.list_sessions(q.project_id.as_deref(), include_archived) {
        Ok(all) => {
            let total = all.len();
            let items: Vec<SessionDto> = all.into_iter().skip(offset).take(limit).collect();
            let has_more = offset + items.len() < total;
            let page = PageDto {
                items,
                next_cursor: has_more.then(|| (offset + limit).to_string()),
                has_more,
            };
            json_response(
                StatusCode::OK,
                serde_json::to_value(page).unwrap_or_else(|_| json!({})),
            )
        }
        Err(e) => error_response(e, &headers),
    }
}

fn idempotency_key(headers: &HeaderMap, required: bool) -> Result<Option<String>, ApiError> {
    let key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if required && key.is_none() {
        return Err(ApiError::new(
            "INVALID_REQUEST",
            "Missing Idempotency-Key header on mutating command",
        ));
    }
    if let Some(k) = &key
        && (k.len() > 128 || k.chars().any(|c| c.is_control()))
    {
        return Err(ApiError::new("INVALID_REQUEST", "Invalid Idempotency-Key"));
    }
    Ok(key)
}

fn request_hash(raw: &[u8]) -> String {
    let digest = Sha256::digest(raw);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn cached_idempotent(
    hub: &MobileHub,
    ctx: &crate::hub::AuthContext,
    key: &str,
    hash: &str,
) -> Result<Option<Response>, ApiError> {
    let Some(hit) = hub
        .store
        .get_idempotency(&ctx.device_id, key)
        .map_err(ApiError::internal)?
    else {
        return Ok(None);
    };
    if hit.request_hash != hash {
        return Err(ApiError::new(
            "IDEMPOTENCY_CONFLICT",
            "Idempotency-Key was reused with a different request body",
        ));
    }
    let value: Value = serde_json::from_str(&hit.response_json).unwrap_or(Value::Null);
    let status = StatusCode::from_u16(hit.status as u16).unwrap_or(StatusCode::OK);
    Ok(Some(json_response(status, value)))
}

async fn create_session(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:write") {
        return error_response(e, &headers);
    }
    let key = match idempotency_key(&headers, true) {
        Ok(Some(k)) => k,
        Ok(None) => {
            return error_response(ApiError::bad_request("Missing Idempotency-Key"), &headers);
        }
        Err(e) => return error_response(e, &headers),
    };
    let req: CreateSessionRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return error_response(
                ApiError::bad_request(format!("Invalid JSON: {e}")),
                &headers,
            );
        }
    };
    let hash = request_hash(&body);
    let _guard = hub.command_lock.lock().await;
    if let Err(e) = hub.require_scope(&ctx, "sessions:write") {
        return error_response(e, &headers);
    }
    if req.origin_device_id != ctx.device_id {
        return error_response(
            ApiError::new(
                "FORBIDDEN_SCOPE",
                "originDeviceId must match the authenticated device",
            ),
            &headers,
        );
    }
    match cached_idempotent(&hub, &ctx, &key, &hash) {
        Ok(Some(resp)) => return resp,
        Ok(None) => {}
        Err(e) => return error_response(e, &headers),
    }
    match hub.create_session(req) {
        Ok(dto) => {
            let value = serde_json::to_value(&dto).unwrap_or_else(|_| json!({}));
            let body_json = value.to_string();
            let _ = hub
                .store
                .store_idempotency(&ctx.device_id, &key, &hash, 200, &body_json);
            json_response(StatusCode::OK, value)
        }
        Err(e) => error_response(e, &headers),
    }
}

async fn update_session(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    Json(req): Json<UpdateSessionRequest>,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:write") {
        return error_response(e, &headers);
    }
    match hub.update_session(&session_id, req) {
        Ok(dto) => json_response(
            StatusCode::OK,
            serde_json::to_value(dto).unwrap_or_else(|_| json!({})),
        ),
        Err(e) => error_response(e, &headers),
    }
}

async fn delete_session(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:write") {
        return error_response(e, &headers);
    }
    match hub.delete_session(&session_id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => error_response(e, &headers),
    }
}

async fn session_snapshot(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:read") {
        return error_response(e, &headers);
    }
    match hub.snapshot(&session_id) {
        Ok(snap) => json_response(
            StatusCode::OK,
            serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
        ),
        Err(e) => error_response(e, &headers),
    }
}

#[derive(Debug, Deserialize)]
struct MessagesQuery {
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_messages(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    Query(q): Query<MessagesQuery>,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:read") {
        return error_response(e, &headers);
    }
    let messages = match hub.list_messages(&session_id) {
        Ok(m) => m,
        Err(e) => return error_response(e, &headers),
    };
    let mut dtos: Vec<MessageDto> = messages.iter().map(message_to_dto).collect();
    if let Some(before) = q.before.as_deref()
        && let Some(index) = dtos.iter().position(|m| m.id == before)
    {
        dtos.truncate(index);
    }
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let has_more = dtos.len() > limit;
    let start = dtos.len().saturating_sub(limit);
    let items: Vec<MessageDto> = dtos.drain(start..).collect();
    let page = PageDto {
        items,
        next_cursor: None,
        has_more,
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(page).unwrap_or_else(|_| json!({})),
    )
}

async fn send_message(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:write") {
        return error_response(e, &headers);
    }
    let key = match idempotency_key(&headers, true) {
        Ok(Some(k)) => k,
        Ok(None) => {
            return error_response(ApiError::bad_request("Missing Idempotency-Key"), &headers);
        }
        Err(e) => return error_response(e, &headers),
    };
    let req: SendMessageRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return error_response(
                ApiError::bad_request(format!("Invalid JSON: {e}")),
                &headers,
            );
        }
    };
    let hash = request_hash(&body);
    let _guard = hub.command_lock.lock().await;
    match cached_idempotent(&hub, &ctx, &key, &hash) {
        Ok(Some(resp)) => return resp,
        Ok(None) => {}
        Err(e) => return error_response(e, &headers),
    }
    match hub.send_message_arc(&ctx, &session_id, req) {
        Ok(dto) => {
            let value = serde_json::to_value(&dto).unwrap_or_else(|_| json!({}));
            let body_json = value.to_string();
            let _ = hub
                .store
                .store_idempotency(&ctx.device_id, &key, &hash, 200, &body_json);
            json_response(StatusCode::OK, value)
        }
        Err(e) => error_response(e, &headers),
    }
}

async fn control_session(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    Json(req): Json<SessionControlRequest>,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:write") {
        return error_response(e, &headers);
    }
    match hub.control_session(&ctx, &session_id, &req.action) {
        Ok(dto) => json_response(
            StatusCode::OK,
            serde_json::to_value(dto).unwrap_or_else(|_| json!({})),
        ),
        Err(e) => error_response(e, &headers),
    }
}

async fn respond_interaction(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Path((session_id, interaction_id)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "approvals:write") {
        return error_response(e, &headers);
    }
    let key = match idempotency_key(&headers, true) {
        Ok(Some(k)) => k,
        Ok(None) => {
            return error_response(ApiError::bad_request("Missing Idempotency-Key"), &headers);
        }
        Err(e) => return error_response(e, &headers),
    };
    let req: RespondInteractionRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return error_response(
                ApiError::bad_request(format!("Invalid JSON: {e}")),
                &headers,
            );
        }
    };
    let hash = request_hash(&body);
    let _guard = hub.command_lock.lock().await;
    match cached_idempotent(&hub, &ctx, &key, &hash) {
        Ok(Some(resp)) => return resp,
        Ok(None) => {}
        Err(e) => return error_response(e, &headers),
    }
    match hub.respond_interaction(&ctx, &session_id, &interaction_id, req) {
        Ok(()) => {
            let _ = hub
                .store
                .store_idempotency(&ctx.device_id, &key, &hash, 204, "null");
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => error_response(e, &headers),
    }
}

async fn list_subagents(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:read") {
        return error_response(e, &headers);
    }
    match hub.sub_agent_tree(&session_id) {
        Ok(tree) => json_response(
            StatusCode::OK,
            serde_json::to_value(tree).unwrap_or_else(|_| json!([])),
        ),
        Err(e) => error_response(e, &headers),
    }
}

async fn list_diffs(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:read") {
        return error_response(e, &headers);
    }
    let session = match hub.engine.store.get_session(&session_id) {
        Ok(Some(s)) => s,
        Ok(None) => return error_response(ApiError::not_found("Session not found"), &headers),
        Err(e) => return error_response(ApiError::internal(e), &headers),
    };
    let diffs: Vec<FileDiffDto> = session
        .summary
        .map(|s| {
            s.diffs
                .into_iter()
                .map(|d| FileDiffDto {
                    path: d.file.unwrap_or_default(),
                    change_type: match d.status {
                        Some(homecode_core::ir::DiffStatus::Added) => "added".to_string(),
                        Some(homecode_core::ir::DiffStatus::Deleted) => "deleted".to_string(),
                        _ => "modified".to_string(),
                    },
                    additions: d.additions,
                    deletions: d.deletions,
                    unified_diff: d.patch.unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();
    json_response(
        StatusCode::OK,
        serde_json::to_value(diffs).unwrap_or_else(|_| json!([])),
    )
}

async fn list_terminals(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:read") {
        return error_response(e, &headers);
    }
    let terminals = hub.list_terminals(&session_id);
    json_response(
        StatusCode::OK,
        serde_json::to_value(terminals).unwrap_or_else(|_| json!([])),
    )
}

async fn create_terminal(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "terminal:attach") {
        return error_response(e, &headers);
    }
    let req: CreateTerminalRequest = if body.is_empty() {
        CreateTerminalRequest {
            title: None,
            cwd: None,
            shell: None,
            cols: None,
            rows: None,
        }
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return error_response(
                    ApiError::bad_request(format!("Invalid JSON: {e}")),
                    &headers,
                );
            }
        }
    };
    match hub.create_terminal(&session_id, req) {
        Ok(dto) => json_response(
            StatusCode::CREATED,
            serde_json::to_value(dto).unwrap_or_else(|_| json!({})),
        ),
        Err(e) => error_response(e, &headers),
    }
}

async fn terminate_terminal(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Path((session_id, terminal_id)): Path<(String, String)>,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "terminal:attach") {
        return error_response(e, &headers);
    }
    match hub.terminate_terminal(&session_id, &terminal_id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => error_response(e, &headers),
    }
}

// ---- SSE event stream --------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventsQuery {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
}

fn event_matches(
    event: &CoreEventEnvelope,
    session_id: Option<&str>,
    project_id: Option<&str>,
) -> bool {
    if let Some(sid) = session_id {
        // Session-filtered streams only receive that session's events; project-level
        // and global broadcasts still flow on unfiltered connections.
        if event.session_id.as_deref() != Some(sid) {
            return false;
        }
    }
    if let Some(pid) = project_id
        && let Some(ev_pid) = event.project_id.as_deref()
        && ev_pid != pid
    {
        return false;
    }
    true
}

async fn events_sse(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Query(q): Query<EventsQuery>,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "sessions:read") {
        return error_response(e, &headers);
    }
    let max_row = match hub.store.max_event_row() {
        Ok(v) => v,
        Err(e) => return error_response(ApiError::internal(e), &headers),
    };
    let last_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut snapshot_required = false;
    let after_row = match last_id {
        None => max_row,
        Some(id) => match hub.store.row_id_for_event(&id) {
            Ok(Some(row)) => row,
            Ok(None) => {
                snapshot_required = true;
                max_row
            }
            Err(e) => return error_response(ApiError::internal(e), &headers),
        },
    };
    let event_rx = hub.subscribe_events();
    let mut rev_rx = hub.subscribe_revocations();
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(512);
    let hub_bg = Arc::clone(&hub);
    let device_id = ctx.device_id.clone();
    let session_filter = q.session_id.clone();
    let project_filter = q.project_id.clone();
    tokio::spawn(async move {
        let connected = CoreEventEnvelope {
            event_id: format!(
                "evt_connected_{max_row}_{}",
                chrono::Utc::now().timestamp_millis()
            ),
            seq: 0,
            protocol_version: PROTOCOL_VERSION.to_string(),
            project_id: project_filter.clone(),
            session_id: session_filter.clone(),
            origin_device_id: None,
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            event_type: "server.connected".to_string(),
            payload_json: "{}".to_string(),
        };
        if tx.send(Ok(sse_event(&connected))).await.is_err() {
            return;
        }
        if snapshot_required {
            let env = CoreEventEnvelope {
                event_id: format!("evt_snap_{max_row}"),
                seq: 0,
                protocol_version: PROTOCOL_VERSION.to_string(),
                project_id: project_filter.clone(),
                session_id: session_filter.clone(),
                origin_device_id: None,
                timestamp_ms: chrono::Utc::now().timestamp_millis(),
                event_type: "snapshot.required".to_string(),
                payload_json: "{\"reason\":\"cursor_evicted\"}".to_string(),
            };
            if tx.send(Ok(sse_event(&env))).await.is_err() {
                return;
            }
        }
        // Replay persisted events between the cursor and the subscribe cutoff.
        let mut last_row = after_row;
        loop {
            match hub_bg.store.events_after(
                last_row,
                session_filter.as_deref(),
                project_filter.as_deref(),
                500,
            ) {
                Ok(rows) if rows.is_empty() => break,
                Ok(rows) => {
                    let mut reached_cutoff = false;
                    for stored in rows {
                        if stored.row_id > max_row {
                            reached_cutoff = true;
                            break;
                        }
                        last_row = stored.row_id;
                        if !event_matches(
                            &stored.envelope,
                            session_filter.as_deref(),
                            project_filter.as_deref(),
                        ) {
                            continue;
                        }
                        if tx.send(Ok(sse_event(&stored.envelope))).await.is_err() {
                            return;
                        }
                    }
                    if reached_cutoff {
                        break;
                    }
                }
                Err(e) => {
                    tracing::error!("SSE replay failed: {e}");
                    break;
                }
            }
        }
        let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        heartbeat.tick().await;
        let mut event_rx = event_rx;
        loop {
            tokio::select! {
                maybe_ev = event_rx.recv() => {
                    match maybe_ev {
                        Ok(stored) => {
                            if stored.row_id > 0 {
                                if stored.row_id <= last_row || stored.row_id <= max_row {
                                    continue;
                                }
                                last_row = stored.row_id;
                            }
                            if !event_matches(&stored.envelope, session_filter.as_deref(), project_filter.as_deref()) {
                                continue;
                            }
                            if tx.send(Ok(sse_event(&stored.envelope))).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            // Catch up from persistent log; never let a slow client
                            // force the Core to retain unbounded in-memory buffers.
                            let mut caught_up = false;
                            for _ in 0..64 {
                                match hub_bg.store.events_after(last_row, session_filter.as_deref(), project_filter.as_deref(), 500) {
                                    Ok(rows) if rows.is_empty() => { caught_up = true; break; }
                                    Ok(rows) => {
                                        for stored in rows {
                                            last_row = stored.row_id;
                                            if !event_matches(&stored.envelope, session_filter.as_deref(), project_filter.as_deref()) {
                                                continue;
                                            }
                                            if tx.send(Ok(sse_event(&stored.envelope))).await.is_err() {
                                                return;
                                            }
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                            if !caught_up {
                                let env = CoreEventEnvelope {
                                    event_id: format!("evt_gap_{last_row}"),
                                    seq: 0,
                                    protocol_version: PROTOCOL_VERSION.to_string(),
                                    project_id: project_filter.clone(),
                                    session_id: session_filter.clone(),
                                    origin_device_id: None,
                                    timestamp_ms: chrono::Utc::now().timestamp_millis(),
                                    event_type: "snapshot.required".to_string(),
                                    payload_json: "{\"reason\":\"slow_consumer\"}".to_string(),
                                };
                                if tx.send(Ok(sse_event(&env))).await.is_err() {
                                    break;
                                }
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                revoked = rev_rx.recv() => {
                    match revoked {
                        Ok(id) if id == device_id => break,
                        Ok(_) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            match hub_bg.store.get_device(&device_id) {
                                Ok(Some(device)) if device.revoked => break,
                                _ => continue,
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = heartbeat.tick() => {
                    if tx.send(Ok(Event::default().comment("ping"))).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    Sse::new(ReceiverStream::new(rx))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
        .into_response()
}

fn sse_event(env: &CoreEventEnvelope) -> Event {
    let data = serde_json::to_string(env).unwrap_or_else(|_| "{}".to_string());
    Event::default()
        .event(env.event_type.clone())
        .id(env.event_id.clone())
        .data(data)
}

// ---- WebSocket PTY -----------------------------------------------------

async fn terminal_ws(
    State(hub): State<Arc<MobileHub>>,
    headers: HeaderMap,
    Path((session_id, terminal_id)): Path<(String, String)>,
    ws: WebSocketUpgrade,
) -> Response {
    let ctx = match auth(&hub, &headers) {
        Ok(c) => c,
        Err(e) => return error_response(e, &headers),
    };
    if let Err(e) = hub.require_scope(&ctx, "terminal:attach") {
        return error_response(e, &headers);
    }
    let Some(terminal) = hub.terminal_manager().get(&terminal_id) else {
        return error_response(ApiError::not_found("Terminal not found"), &headers);
    };
    if terminal.session_id() != session_id {
        return error_response(
            ApiError::not_found("Terminal does not belong to session"),
            &headers,
        );
    }
    let rev_rx = hub.subscribe_revocations();
    ws.on_upgrade(move |socket| handle_pty_socket(socket, hub, terminal, rev_rx, ctx.device_id))
        .into_response()
}

async fn send_ws_text(
    sink: &mut futures::stream::SplitSink<WebSocket, WsMessage>,
    value: &Value,
) -> Result<(), ()> {
    sink.send(WsMessage::Text(value.to_string().into()))
        .await
        .map_err(|_| ())
}

async fn send_ws_bytes(
    sink: &mut futures::stream::SplitSink<WebSocket, WsMessage>,
    bytes: Vec<u8>,
) -> Result<(), ()> {
    if bytes.is_empty() {
        return Ok(());
    }
    sink.send(WsMessage::Binary(bytes.into()))
        .await
        .map_err(|_| ())
}

async fn handle_pty_socket(
    socket: WebSocket,
    hub: Arc<MobileHub>,
    terminal: Arc<crate::terminal::TerminalHandle>,
    mut rev_rx: tokio::sync::broadcast::Receiver<String>,
    device_id: String,
) {
    let (mut sink, mut stream) = socket.split();
    let mut live_rx: Option<tokio::sync::broadcast::Receiver<OutputChunk>> = None;
    let mut sent_offset = 0u64;
    let mut status_rx = terminal.status_receiver();
    let mut attached = false;
    loop {
        tokio::select! {
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(WsMessage::Binary(bytes))) => {
                        let write_failed =
                            attached && terminal.write_input(bytes.as_ref()).await.is_err();
                        if write_failed {
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Text(text))) => {
                        let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
                            continue;
                        };
                        match value.get("type").and_then(Value::as_str) {
                            Some("attach") => {
                                let last_offset = value.get("lastOffset").and_then(Value::as_u64).unwrap_or(0);
                                let (start, bytes, rx) = terminal.attach(last_offset);
                                let (status, exit_code, total) = terminal.status_pair();
                                let dto = terminal.dto();
                                if send_ws_text(&mut sink, &json!({
                                    "type": "attached",
                                    "terminalId": terminal.id(),
                                    "offset": start,
                                    "cols": dto.cols,
                                    "rows": dto.rows,
                                    "pid": dto.pid,
                                })).await.is_err() { return; }
                                sent_offset = start;
                                if !bytes.is_empty() {
                                    sent_offset = start + bytes.len() as u64;
                                    if send_ws_bytes(&mut sink, bytes).await.is_err() { return; }
                                }
                                live_rx = Some(rx);
                                attached = true;
                                if status != "RUNNING" {
                                    let _ = send_ws_text(&mut sink, &json!({
                                        "type": "exit",
                                        "code": exit_code.unwrap_or(-1),
                                        "signal": null,
                                        "offset": total,
                                    })).await;
                                    return;
                                }
                            }
                            Some("resize") => {
                                let cols = value.get("cols").and_then(Value::as_u64).unwrap_or(80) as u16;
                                let rows = value.get("rows").and_then(Value::as_u64).unwrap_or(24) as u16;
                                if let Err(err) = terminal.resize(cols, rows) {
                                    let _ = send_ws_text(&mut sink, &json!({
                                        "type": "error",
                                        "code": "RESIZE_FAILED",
                                        "message": err,
                                    })).await;
                                }
                            }
                            Some("signal") => {
                                let signal = value.get("signal").and_then(Value::as_str).unwrap_or("SIGINT");
                                if let Err(err) = terminal.signal(signal) {
                                    let _ = send_ws_text(&mut sink, &json!({
                                        "type": "error",
                                        "code": "SIGNAL_FAILED",
                                        "message": err,
                                    })).await;
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(WsMessage::Ping(payload))) => {
                        let _ = sink.send(WsMessage::Pong(payload)).await;
                    }
                    Some(Ok(WsMessage::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
            chunk = async {
                match live_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match chunk {
                    Ok(chunk) => {
                        if chunk.offset + chunk.bytes.len() as u64 <= sent_offset {
                            continue;
                        }
                        if chunk.offset > sent_offset {
                            let (start, bytes) = terminal.read_from(sent_offset);
                            if start > sent_offset {
                                sent_offset = start;
                            }
                            let missing = (chunk.offset.saturating_sub(sent_offset)) as usize;
                            let slice: Vec<u8> = bytes.into_iter().skip(missing).collect();
                            if slice.is_empty() {
                                // buffer already trimmed; send what we have from chunk
                            } else {
                                sent_offset += slice.len() as u64;
                                if send_ws_bytes(&mut sink, slice).await.is_err() { break; }
                            }
                        }
                        if chunk.offset + chunk.bytes.len() as u64 > sent_offset {
                            let skip = sent_offset.saturating_sub(chunk.offset) as usize;
                            let bytes = chunk.bytes.iter().skip(skip).copied().collect::<Vec<u8>>();
                            sent_offset += bytes.len() as u64;
                            if send_ws_bytes(&mut sink, bytes).await.is_err() { break; }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let (start, bytes) = terminal.read_from(sent_offset);
                        sent_offset = if start > sent_offset { start } else { sent_offset };
                        if !bytes.is_empty() {
                            sent_offset = start + bytes.len() as u64;
                            if send_ws_bytes(&mut sink, bytes).await.is_err() { break; }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        let _ = send_ws_text(&mut sink, &json!({
                            "type": "exit",
                            "code": 0,
                            "signal": null,
                        })).await;
                        break;
                    }
                }
            }
            changed = status_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let status = status_rx.borrow().clone();
                if status.status != "RUNNING" && attached {
                    let (_, exit_code, offset) = terminal.status_pair();
                    let _ = send_ws_text(&mut sink, &json!({
                        "type": "exit",
                        "code": exit_code.unwrap_or(-1),
                        "signal": null,
                        "offset": offset,
                    })).await;
                    break;
                }
            }
            revoked = rev_rx.recv() => {
                match revoked {
                    Ok(id) if id == device_id => {
                        let _ = sink.send(WsMessage::Close(None)).await;
                        break;
                    }
                    Ok(_) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if hub.store.get_device(&device_id).ok().flatten().map(|d| d.revoked).unwrap_or(true) {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
    let _ = terminal;
}

fn message_to_dto(message: &homecode_core::ir::Message) -> MessageDto {
    // Reuse the same conversion shape as the hub while avoiding a duplicate
    // serialization path in the HTTP layer.
    use homecode_core::ir::{MessageRole, Part, ToolStateKind};
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tool_calls = Vec::new();
    let mut attachments = Vec::new();
    for part in &message.parts {
        match part {
            Part::Text {
                text,
                synthetic,
                ignored,
                ..
            } if !*ignored => {
                if !content.is_empty() && !*synthetic {
                    content.push('\n');
                }
                content.push_str(text);
            }
            Part::Reasoning { text, .. } => reasoning.push_str(text),
            Part::Tool {
                id,
                session_id,
                message_id,
                state,
                tool,
                ..
            } => {
                let mut metadata = std::collections::BTreeMap::new();
                for (k, v) in &state.metadata {
                    let text = v
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string());
                    metadata.insert(k.clone(), text.chars().take(1024).collect());
                }
                tool_calls.push(ToolCallDto {
                    id: id.clone(),
                    session_id: session_id.clone(),
                    message_id: message_id.clone(),
                    name: tool.clone(),
                    mcp_server: None,
                    summary: state.title.clone().unwrap_or_else(|| tool.clone()),
                    arguments_json: state.input.to_string(),
                    result_text: state.output.clone(),
                    error_text: state.error.clone(),
                    status: match state.status {
                        ToolStateKind::Pending => "PENDING",
                        ToolStateKind::Running => "RUNNING",
                        ToolStateKind::Completed => "COMPLETED",
                        ToolStateKind::Error => "FAILED",
                    }
                    .to_string(),
                    duration_ms: match (state.time_start, state.time_end) {
                        (Some(a), Some(b)) => Some((b - a).max(0)),
                        _ => None,
                    },
                    started_at_ms: state.time_start.unwrap_or(0),
                    metadata,
                });
            }
            Part::File {
                id,
                mime,
                url,
                filename,
                ..
            } => attachments.push(AttachmentDto {
                id: id.clone(),
                name: filename.clone().unwrap_or_else(|| "attachment".to_string()),
                mime_type: mime.clone(),
                size_bytes: 0,
                local_uri: Some(url.clone()),
                data_base64: None,
            }),
            _ => {}
        }
    }
    MessageDto {
        id: message.id.clone(),
        session_id: message.session_id.clone(),
        role: match message.role {
            MessageRole::User => "USER".to_string(),
            MessageRole::Assistant => "ASSISTANT".to_string(),
        },
        content,
        streaming: message.role == MessageRole::Assistant && message.time_completed.is_none(),
        created_at_ms: message.time_created,
        attachments,
        tool_calls,
        error_text: message.error.clone(),
        reasoning: if reasoning.is_empty() {
            None
        } else {
            Some(reasoning)
        },
    }
}

// Base64 is imported for future upload endpoints; keep explicit usage here for
// the compile-time dependency check in tests.
#[allow(dead_code)]
fn decode_base64_checked(raw: &str, max_len: usize) -> Result<Vec<u8>, ApiError> {
    let bytes = STANDARD
        .decode(raw)
        .map_err(|_| ApiError::bad_request("Invalid base64 payload"))?;
    if bytes.len() > max_len {
        return Err(ApiError::bad_request("Payload too large"));
    }
    Ok(bytes)
}
