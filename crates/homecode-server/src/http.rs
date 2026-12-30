use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use futures::stream::{self, Stream};
use homecode_core::auth::AuthEntry;
use homecode_core::bus::BusEvent;
use homecode_core::ir::ModelRef;
use homecode_core::permission::Reply;
use homecode_session::SessionEngine;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;
use tower_http::cors::CorsLayer;

#[derive(Clone)]
pub struct ServerState {
    pub engine: Arc<SessionEngine>,
}

pub fn build_router(engine: Arc<SessionEngine>) -> Router {
    let state = ServerState { engine };
    Router::new()
        .route("/global/health", get(health))
        .route("/global/event", get(global_events))
        .route("/event", get(instance_events))
        .route("/path", get(get_paths))
        .route("/project/current", get(get_project))
        .route("/config", get(get_config))
        .route("/agent", get(list_agents))
        .route("/command", get(list_commands))
        .route("/skill", get(list_skills))
        .route("/tool/ids", get(list_tool_ids))
        .route("/session", get(list_sessions).post(create_session))
        .route("/session/{id}", get(get_session).delete(delete_session))
        .route(
            "/session/{id}/message",
            get(list_messages).post(post_message_sync),
        )
        .route("/session/{id}/prompt_async", post(post_prompt_async))
        .route("/session/{id}/abort", post(abort_session))
        .route("/session/{id}/todo", get(list_todos))
        .route("/permission/{id}/reply", post(reply_permission))
        .route("/question/{id}/reply", post(reply_question))
        .route("/question/{id}/reject", post(reject_question))
        .route("/auth/{provider}", put(put_auth))
        .route("/auth/{provider}", delete(delete_auth))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

pub async fn serve(engine: Arc<SessionEngine>, host: &str, port: u16) -> Result<(), String> {
    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .map_err(|e| format!("Invalid bind address '{host}:{port}': {e}"))?;
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("Failed to bind {addr}: {e}"))?;
    let local_addr = listener.local_addr().map_err(|e| e.to_string())?;
    println!("homecode server listening on http://{local_addr}");

    let app = build_router(engine);
    axum::serve(listener, app)
        .await
        .map_err(|e| format!("HTTP server error: {e}"))
}

async fn health() -> Json<Value> {
    Json(json!({ "healthy": true, "version": env!("CARGO_PKG_VERSION") }))
}

async fn instance_events(
    State(state): State<ServerState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.engine.bus.subscribe();
    let initial = stream::once(async {
        let data = serde_json::to_string(&BusEvent::ServerConnected {}).unwrap_or_default();
        Ok::<Event, Infallible>(Event::default().event("message").data(data))
    });
    let live = BroadcastStream::new(rx).filter_map(|msg| match msg {
        Ok(ev) => serde_json::to_string(&ev)
            .ok()
            .map(|data| Ok(Event::default().event("message").data(data))),
        Err(_) => None,
    });
    Sse::new(initial.chain(live)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(10))
            .text(serde_json::to_string(&BusEvent::ServerHeartbeat {}).unwrap_or_default()),
    )
}

async fn global_events(
    State(state): State<ServerState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let dir = state.engine.workspace_dir.display().to_string();
    let rx = state.engine.bus.subscribe();
    let dir_init = dir.clone();
    let initial = stream::once(async move {
        let payload = json!({
            "directory": dir_init,
            "payload": BusEvent::ServerConnected {},
        });
        Ok::<Event, Infallible>(Event::default().event("message").data(payload.to_string()))
    });
    let live = BroadcastStream::new(rx).filter_map(move |msg| match msg {
        Ok(ev) => {
            let payload = json!({
                "directory": dir,
                "payload": ev,
            });
            Some(Ok(Event::default()
                .event("message")
                .data(payload.to_string())))
        }
        Err(_) => None,
    });
    Sse::new(initial.chain(live)).keep_alive(KeepAlive::new().interval(Duration::from_secs(10)))
}

async fn get_paths(State(state): State<ServerState>) -> Json<Value> {
    Json(json!({
        "directory": state.engine.workspace_dir,
        "worktree": state.engine.worktree,
        "data": state.engine.paths.data,
        "config": state.engine.paths.config,
        "state": state.engine.paths.state,
    }))
}

async fn get_project(State(state): State<ServerState>) -> Json<Value> {
    Json(json!(state.engine.project))
}

async fn get_config(State(state): State<ServerState>) -> Json<Value> {
    Json(json!(*state.engine.config))
}

async fn list_agents(State(state): State<ServerState>) -> Json<Value> {
    Json(json!(state.engine.agents.list()))
}

async fn list_commands(State(state): State<ServerState>) -> Json<Value> {
    Json(json!(state.engine.commands.list()))
}

async fn list_skills(State(state): State<ServerState>) -> Json<Value> {
    Json(json!(state.engine.skills.list()))
}

async fn list_tool_ids(State(state): State<ServerState>) -> Json<Value> {
    let ids: Vec<&str> = state.engine.tools.all().iter().map(|t| t.id()).collect();
    Json(json!(ids))
}

async fn list_sessions(State(state): State<ServerState>) -> impl IntoResponse {
    match state
        .engine
        .store
        .list_sessions(Some(&state.engine.project.id), 100)
    {
        Ok(list) => (StatusCode::OK, Json(json!(list))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSessionBody {
    title: Option<String>,
    agent: Option<String>,
    model: Option<ModelRef>,
    #[serde(rename = "parentID")]
    parent_id: Option<String>,
}

async fn create_session(
    State(state): State<ServerState>,
    body: Option<Json<CreateSessionBody>>,
) -> impl IntoResponse {
    let b = body.map(|Json(v)| v);
    match state.engine.create_session(
        b.as_ref().and_then(|v| v.title.clone()),
        b.as_ref().and_then(|v| v.agent.clone()),
        b.as_ref().and_then(|v| v.model.clone()),
        b.as_ref().and_then(|v| v.parent_id.clone()),
    ) {
        Ok(s) => (StatusCode::OK, Json(json!(s))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

async fn get_session(
    State(state): State<ServerState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.engine.store.get_session(&id) {
        Ok(Some(s)) => (StatusCode::OK, Json(json!(s))).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn delete_session(
    State(state): State<ServerState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.engine.store.delete_session(&id) {
        Ok(true) => (StatusCode::OK, Json(json!(true))).into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn list_messages(
    State(state): State<ServerState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.engine.get_or_load_messages(&id) {
        Ok(msgs) => (StatusCode::OK, Json(json!(msgs))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

#[derive(Deserialize)]
struct PromptBody {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    parts: Vec<Value>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    model: Option<ModelRef>,
}

impl PromptBody {
    fn extract_text(&self) -> String {
        if let Some(t) = &self.text
            && !t.trim().is_empty()
        {
            return t.clone();
        }
        self.parts
            .iter()
            .filter_map(|p| {
                if p.get("type").and_then(Value::as_str) == Some("text") {
                    p.get("text").and_then(Value::as_str).map(str::to_string)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

async fn post_message_sync(
    State(state): State<ServerState>,
    Path(id): Path<String>,
    Json(body): Json<PromptBody>,
) -> impl IntoResponse {
    let text = body.extract_text();
    match state
        .engine
        .prompt(&id, &text, body.agent.as_deref(), body.model)
        .await
    {
        Ok(msg) => (StatusCode::OK, Json(json!(msg))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

async fn post_prompt_async(
    State(state): State<ServerState>,
    Path(id): Path<String>,
    Json(body): Json<PromptBody>,
) -> impl IntoResponse {
    let text = body.extract_text();
    let engine = Arc::clone(&state.engine);
    tokio::spawn(async move {
        let _ = engine
            .prompt(&id, &text, body.agent.as_deref(), body.model)
            .await;
    });
    StatusCode::NO_CONTENT
}

async fn abort_session(State(state): State<ServerState>, Path(id): Path<String>) -> StatusCode {
    state.engine.cancel(&id);
    StatusCode::NO_CONTENT
}

async fn list_todos(State(state): State<ServerState>, Path(id): Path<String>) -> impl IntoResponse {
    match state.engine.store.list_todos(&id) {
        Ok(todos) => (StatusCode::OK, Json(json!(todos))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
struct PermissionReplyBody {
    reply: Reply,
    message: Option<String>,
}

async fn reply_permission(
    State(state): State<ServerState>,
    Path(id): Path<String>,
    Json(body): Json<PermissionReplyBody>,
) -> impl IntoResponse {
    let ok = state.engine.reply_permission(&id, body.reply, body.message);
    (StatusCode::OK, Json(json!(ok)))
}

#[derive(Deserialize)]
struct QuestionReplyBody {
    answers: Value,
}

async fn reply_question(
    State(state): State<ServerState>,
    Path(id): Path<String>,
    Json(body): Json<QuestionReplyBody>,
) -> impl IntoResponse {
    let ok = state.engine.questions.resolve(&id, body.answers);
    (StatusCode::OK, Json(json!(ok)))
}

async fn reject_question(
    State(state): State<ServerState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let ok = state.engine.questions.reject(&id);
    (StatusCode::OK, Json(json!(ok)))
}

async fn put_auth(
    State(state): State<ServerState>,
    Path(provider): Path<String>,
    Json(entry): Json<AuthEntry>,
) -> impl IntoResponse {
    let mut auth = state.engine.auth.write().await;
    auth.set(provider, entry);
    match auth.save(&state.engine.paths.auth_path()) {
        Ok(()) => (StatusCode::OK, Json(json!(true))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn delete_auth(
    State(state): State<ServerState>,
    Path(provider): Path<String>,
) -> impl IntoResponse {
    let mut auth = state.engine.auth.write().await;
    auth.remove(&provider);
    match auth.save(&state.engine.paths.auth_path()) {
        Ok(()) => (StatusCode::OK, Json(json!(true))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use homecode_core::paths::AppPaths;
    use tempfile::tempdir;

    #[tokio::test]
    async fn router_creates_and_lists_sessions() {
        let dir = tempdir().unwrap();
        let paths = AppPaths {
            data: dir.path().join("data"),
            config: dir.path().join("cfg"),
            cache: dir.path().join("cache"),
            state: dir.path().join("state"),
            log: dir.path().join("log"),
            repos: dir.path().join("repos"),
        };
        let engine = SessionEngine::init_with_paths(paths, dir.path().to_path_buf(), true)
            .await
            .unwrap();
        let session = engine
            .create_session(Some("API test".into()), None, None, None)
            .unwrap();
        let app = build_router(engine);
        let _ = (app, session);
    }
}
