use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::{StreamExt, stream};
use homecode_core::ir::{MessageRole, Part, SessionStatus, ToolStateKind};
use homecode_core::paths::AppPaths;
use homecode_gui::{AppMsg, ConversationTab, GuiState, LaunchOptions, Screen};
use iced::widget::text_editor::{
    Action as EditorAction, Edit as EditorEdit, Motion as EditorMotion,
};
use iced_runtime::Action;
use iced_runtime::task::into_stream;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

fn test_paths(root: &Path) -> AppPaths {
    let p = AppPaths {
        data: root.join("data"),
        config: root.join("config"),
        cache: root.join("cache"),
        state: root.join("state"),
        log: root.join("log"),
        repos: root.join("repos"),
    };
    fs::create_dir_all(&p.data).unwrap();
    fs::create_dir_all(&p.config).unwrap();
    fs::create_dir_all(&p.state).unwrap();
    p
}

fn init_temp_git_repo(ws: &Path) {
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(
        ws.join("src/lib.rs"),
        "pub fn greet() -> &'static str {\n    \"Hello HomeCode\"\n}\n",
    )
    .unwrap();
    let _ = Command::new("git").args(["init"]).current_dir(ws).output();
    let _ = Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(ws)
        .output();
    let _ = Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(ws)
        .output();
    let _ = Command::new("git")
        .args(["add", "."])
        .current_dir(ws)
        .output();
    let _ = Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(ws)
        .output();
}

/// Drives real `iced::Task<AppMsg>` handles produced by `GuiState::boot_with_paths` and `GuiState::update`
/// alongside live `BusEvent`s from `SessionEngine::bus`.
struct GuiDriver {
    gui: GuiState,
    task_tx: mpsc::UnboundedSender<AppMsg>,
    task_rx: mpsc::UnboundedReceiver<AppMsg>,
    bus_rx: Option<tokio::sync::broadcast::Receiver<homecode_core::bus::BusEvent>>,
    observed_statuses: Vec<SessionStatus>,
    max_bus_latency_us: u64,
}

impl GuiDriver {
    fn boot(options: LaunchOptions, paths: AppPaths) -> Self {
        let (task_tx, task_rx) = mpsc::unbounded_channel();
        let (gui, init_task) = GuiState::boot_with_paths(options, paths);
        let driver = Self {
            gui,
            task_tx,
            task_rx,
            bus_rx: None,
            observed_statuses: Vec::new(),
            max_bus_latency_us: 0,
        };
        driver.spawn_task(init_task);
        driver
    }

    fn spawn_task(&self, task: iced::Task<AppMsg>) {
        if let Some(mut stream) = into_stream(task) {
            let tx = self.task_tx.clone();
            tokio::spawn(async move {
                while let Some(action) = stream.next().await {
                    if let Action::Output(msg) = action {
                        let _ = tx.send(msg);
                    }
                }
            });
        }
    }

    fn dispatch(&mut self, msg: AppMsg) {
        if let AppMsg::Bus(homecode_core::bus::BusEvent::SessionStatus { ref status, .. }) = msg {
            self.observed_statuses.push(status.clone());
        }
        let task = self.gui.update(msg);
        if let Some(lat) = self.gui.last_bus_latency_us() {
            self.max_bus_latency_us = self.max_bus_latency_us.max(lat);
        }
        if self.bus_rx.is_none()
            && let Some(engine) = self.gui.engine()
        {
            self.bus_rx = Some(engine.bus.subscribe());
        }
        self.spawn_task(task);
    }

    async fn try_pump_until<F>(&mut self, timeout: Duration, mut pred: F) -> bool
    where
        F: FnMut(&GuiDriver) -> bool,
    {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if pred(self) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::select! {
                Some(msg) = self.task_rx.recv() => {
                    self.dispatch(msg);
                }
                ev = async {
                    match &mut self.bus_rx {
                        Some(rx) => rx.recv().await.ok(),
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(ev) = ev {
                        self.dispatch(AppMsg::Bus(ev));
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
        }
    }

    async fn pump_until<F>(&mut self, timeout: Duration, pred: F)
    where
        F: FnMut(&GuiDriver) -> bool,
    {
        if !self.try_pump_until(timeout, pred).await {
            panic!(
                "GuiDriver timed out! screen={:?} active_sid={:?} sending={} perms={} error={:?} msgs={}",
                self.gui.screen(),
                self.gui.active_session_id(),
                self.gui.is_sending(),
                self.gui.pending_permissions().len(),
                self.gui.error_banner(),
                self.gui.messages().len(),
            );
        }
    }
}

#[derive(Clone)]
struct MockServerState {
    turn: Arc<AtomicUsize>,
    retry_attempts: Arc<AtomicUsize>,
}

#[tokio::test]
async fn gui_complete_agentic_journey_and_edge_cases() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("repo");
    init_temp_git_repo(&ws);
    let paths = test_paths(dir.path());

    let state = MockServerState {
        turn: Arc::new(AtomicUsize::new(0)),
        retry_attempts: Arc::new(AtomicUsize::new(0)),
    };

    let app = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "object": "list",
                    "data": [
                        { "id": "local-gui-model", "object": "model" },
                        { "id": "secondary-local", "object": "model" }
                    ]
                }))
            }),
        )
        .route(
            "/v1/responses",
            post(
                |State(st): State<MockServerState>, Json(body): Json<Value>| async move {
                    let serialized = serde_json::to_string(&body).unwrap();
                    let t = st.turn.fetch_add(1, Ordering::SeqCst);

                    // Turn 2 (retry test): first attempt returns HTTP 503 to verify Retry banner + recovery!
                    if serialized.contains("TRIGGER_RETRY")
                        && st.retry_attempts.fetch_add(1, Ordering::SeqCst) == 0
                    {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            "temporary local server overload",
                        )
                            .into_response();
                    }

                    // Turn 4 (permission hang for cancel test)
                    if serialized.contains("TRIGGER_CANCEL_PERM")
                        && !serialized.contains("Final check after cancel")
                    {
                        let s = stream::iter([
                            Ok::<Event, std::convert::Infallible>(Event::default().data(
                                json!({
                                    "type": "response.output_item.added",
                                    "item": {
                                        "type": "function_call",
                                        "call_id": "call_cancel_edit",
                                        "name": "edit"
                                    }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({
                                    "type": "response.output_item.done",
                                    "item": {
                                        "type": "function_call",
                                        "call_id": "call_cancel_edit",
                                        "name": "edit",
                                        "arguments": "{\"filePath\":\"src/lib.rs\",\"oldString\":\"Hello\",\"newString\":\"Cancelled\"}"
                                    }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({
                                    "type": "response.completed",
                                    "response": { "status": "completed", "usage": { "input_tokens": 20, "output_tokens": 5 } }
                                })
                                .to_string(),
                            )),
                        ]);
                        return Sse::new(s).keep_alive(KeepAlive::default()).into_response();
                    }

                    // Turn 3: tool error on missing file. The follow-up request
                    // must be recognized by the tool error's actual text:
                    // `read` on a missing file returns "File not found: ..."
                    // (miss_suggestion), not "Cannot read". Keying on the old
                    // wording made the mock replay the same function_call
                    // forever until the doom-loop gate hung the journey.
                    if serialized.contains("TRIGGER_TOOL_ERROR") && !serialized.contains("File not found") {
                        let s = stream::iter([
                            Ok::<Event, std::convert::Infallible>(Event::default().data(
                                json!({
                                    "type": "response.output_item.added",
                                    "item": {
                                        "type": "function_call",
                                        "call_id": "call_err_read",
                                        "name": "read"
                                    }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({
                                    "type": "response.output_item.done",
                                    "item": {
                                        "type": "function_call",
                                        "call_id": "call_err_read",
                                        "name": "read",
                                        "arguments": "{\"filePath\":\"does_not_exist.rs\"}"
                                    }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({
                                    "type": "response.completed",
                                    "response": { "status": "completed", "usage": { "input_tokens": 20, "output_tokens": 5 } }
                                })
                                .to_string(),
                            )),
                        ]);
                        return Sse::new(s).keep_alive(KeepAlive::default()).into_response();
                    }

                    // Turn 1: inspect (read src/lib.rs) -> edit src/lib.rs (triggers PermissionAsked) -> summary
                    if t == 0 {
                        let s = stream::iter([
                            Ok::<Event, std::convert::Infallible>(Event::default().data(
                                json!({ "type": "response.reasoning_summary.delta", "delta": "Inspecting src/lib.rs first." })
                                    .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({
                                    "type": "response.output_item.added",
                                    "item": {
                                        "type": "function_call",
                                        "call_id": "call_read_1",
                                        "name": "read"
                                    }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({
                                    "type": "response.output_item.done",
                                    "item": {
                                        "type": "function_call",
                                        "call_id": "call_read_1",
                                        "name": "read",
                                        "arguments": "{\"filePath\":\"src/lib.rs\"}"
                                    }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({
                                    "type": "response.completed",
                                    "response": { "status": "completed", "usage": { "input_tokens": 30, "output_tokens": 10 } }
                                })
                                .to_string(),
                            )),
                        ]);
                        return Sse::new(s).keep_alive(KeepAlive::default()).into_response();
                    }

                    if t == 1 {
                        let s = stream::iter([
                            Ok::<Event, std::convert::Infallible>(Event::default().data(
                                json!({
                                    "type": "response.output_item.added",
                                    "item": {
                                        "type": "function_call",
                                        "call_id": "call_edit_1",
                                        "name": "edit"
                                    }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({
                                    "type": "response.output_item.done",
                                    "item": {
                                        "type": "function_call",
                                        "call_id": "call_edit_1",
                                        "name": "edit",
                                        "arguments": "{\"filePath\":\"src/lib.rs\",\"oldString\":\"Hello HomeCode\",\"newString\":\"Hello Rust GUI!\"}"
                                    }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({
                                    "type": "response.completed",
                                    "response": { "status": "completed", "usage": { "input_tokens": 45, "output_tokens": 14 } }
                                })
                                .to_string(),
                            )),
                        ]);
                        return Sse::new(s).keep_alive(KeepAlive::default()).into_response();
                    }

                    let reply_text = if serialized.contains("TRIGGER_RETRY") {
                        "Recovered cleanly after retry."
                    } else if serialized.contains("does_not_exist.rs") {
                        "Observed the tool error for missing file."
                    } else {
                        "Updated `src/lib.rs` to return `Hello Rust GUI!`."
                    };
                    let s = stream::iter([
                        Ok::<Event, std::convert::Infallible>(Event::default().data(
                            json!({ "type": "response.output_text.delta", "delta": reply_text })
                                .to_string(),
                        )),
                        Ok(Event::default().data(
                            json!({
                                "type": "response.completed",
                                "response": { "status": "completed", "usage": { "input_tokens": 25, "output_tokens": 12 } }
                            })
                            .to_string(),
                        )),
                    ]);
                    Sse::new(s).keep_alive(KeepAlive::default()).into_response()
                },
            ),
        )
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    fs::write(
        paths.config.join("homecode.jsonc"),
        serde_json::to_string_pretty(&json!({
            "permission": { "edit": "ask" },
            "agent": { "build": { "codeMode": false } },
            "provider": {
                "openai": {
                    "baseURL": format!("http://{addr}/v1"),
                    "apiKey": "sk-local-test"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // --- 1. Boot GUI, probe local models, select & persist model ---
    let mut driver = GuiDriver::boot(
        LaunchOptions {
            workspace_dir: ws.clone(),
            skip_permissions: false,
            initial_session: None,
            initial_agent: None,
        },
        paths.clone(),
    );

    driver
        .pump_until(Duration::from_secs(5), |d| {
            d.gui.engine().is_some()
                && d.gui
                    .available_models()
                    .iter()
                    .any(|m| m == "openai/local-gui-model")
        })
        .await;

    driver.dispatch(AppMsg::SelectModel("openai/local-gui-model".into()));
    driver.dispatch(AppMsg::ToggleTheme);
    assert_eq!(driver.gui.selected_model(), "openai/local-gui-model");

    // --- 2. Create session & run inspect -> edit (hits PermissionAsked) ---
    driver.dispatch(AppMsg::ComposerChanged(
        "Inspect src/lib.rs and change greeting to Hello Rust GUI!".into(),
    ));
    driver.dispatch(AppMsg::SubmitPrompt);
    assert!(driver.gui.is_sending());

    // Wait for permission prompt inside GUI (before edit hits disk!)
    driver
        .pump_until(Duration::from_secs(5), |d| {
            !d.gui.pending_permissions().is_empty()
        })
        .await;

    let perm = driver.gui.pending_permissions()[0].clone();
    assert_eq!(perm.permission, "edit");
    assert!(
        perm.metadata
            .get("diff")
            .and_then(Value::as_str)
            .is_some_and(|d| d.contains("+    \"Hello Rust GUI!\"")),
        "permission prompt must carry unified diff metadata: {:?}",
        perm.metadata
    );
    // File MUST NOT be modified before user approves permission!
    assert!(
        fs::read_to_string(ws.join("src/lib.rs"))
            .unwrap()
            .contains("Hello HomeCode")
    );

    // Build view during pending permission to verify no UI panic
    let _ = driver.gui.view();

    // Approve Once via GUI
    driver.dispatch(AppMsg::ReplyPermission {
        request_id: perm.id,
        reply: "once",
    });

    driver
        .pump_until(Duration::from_secs(5), |d| !d.gui.is_sending())
        .await;

    // Verify real disk modification, Edits tab diff, and reasoning display
    let lib_after = fs::read_to_string(ws.join("src/lib.rs")).unwrap();
    assert!(lib_after.contains("Hello Rust GUI!"), "got: {lib_after}");

    let changes = driver.gui.file_changes();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].additions, 1);
    assert_eq!(changes[0].deletions, 1);
    assert!(
        changes[0]
            .patch
            .as_deref()
            .is_some_and(|p| p.contains("+    \"Hello Rust GUI!\""))
    );

    driver.dispatch(AppMsg::SwitchConversationTab(ConversationTab::Edits));
    let _ = driver.gui.view();
    driver.dispatch(AppMsg::SwitchScreen(Screen::Dashboard));
    let _ = driver.gui.view();
    driver.dispatch(AppMsg::SwitchScreen(Screen::Library));
    let _ = driver.gui.view();
    driver.dispatch(AppMsg::SwitchScreen(Screen::Settings));
    let _ = driver.gui.view();
    driver.dispatch(AppMsg::SwitchScreen(Screen::Agent));
    driver.dispatch(AppMsg::SwitchConversationTab(ConversationTab::Messages));

    let sid = driver
        .gui
        .active_session_id()
        .expect("active session id")
        .to_string();
    assert!(
        driver
            .gui
            .messages()
            .iter()
            .any(|m| m.parts.iter().any(|p| matches!(p, Part::Reasoning { .. }))),
        "reasoning part should be displayed"
    );

    // --- 3. Close & Restart GUI: verify persisted model + reopen session ---
    drop(driver);
    let mut reopened = GuiDriver::boot(
        LaunchOptions {
            workspace_dir: ws.clone(),
            skip_permissions: false,
            initial_session: None,
            initial_agent: None,
        },
        paths.clone(),
    );
    reopened
        .pump_until(Duration::from_secs(5), |d| d.gui.engine().is_some())
        .await;
    assert_eq!(reopened.gui.selected_model(), "openai/local-gui-model");

    reopened.dispatch(AppMsg::SelectSession(sid.clone()));
    assert_eq!(reopened.gui.screen(), Screen::Agent);
    assert_eq!(reopened.gui.file_changes().len(), 1);
    assert!(
        reopened.gui.file_changes()[0].patch.is_some(),
        "reopened session must restore unified diff from SQLite"
    );

    // --- 4. Retry on 503 network error ---
    reopened.dispatch(AppMsg::ComposerChanged("TRIGGER_RETRY".into()));
    reopened.dispatch(AppMsg::SubmitPrompt);
    reopened
        .pump_until(Duration::from_secs(5), |d| !d.gui.is_sending())
        .await;
    assert!(
        reopened
            .observed_statuses
            .iter()
            .any(|s| matches!(s, SessionStatus::Retry { attempt: 1, .. })),
        "expected Retry status observed in GUI: {:?}",
        reopened.observed_statuses
    );
    assert!(reopened.gui.error_banner().is_none());

    // --- 5. Tool error rendered visibly ---
    reopened.dispatch(AppMsg::ComposerChanged("TRIGGER_TOOL_ERROR".into()));
    reopened.dispatch(AppMsg::SubmitPrompt);
    reopened
        .pump_until(Duration::from_secs(5), |d| !d.gui.is_sending())
        .await;
    assert!(
        reopened.gui.messages().iter().any(|m| {
            m.parts.iter().any(
                |p| matches!(p, Part::Tool { state, .. } if state.status == ToolStateKind::Error),
            )
        }),
        "expected ToolStateKind::Error part in GUI messages"
    );

    // --- 6. Cancel while blocked on permission + resume cleanly after restart ---
    let msg_count_before_cancel = reopened.gui.messages().len();
    reopened.dispatch(AppMsg::ComposerChanged("TRIGGER_CANCEL_PERM".into()));
    reopened.dispatch(AppMsg::SubmitPrompt);
    reopened
        .pump_until(Duration::from_secs(5), |d| {
            !d.gui.pending_permissions().is_empty()
        })
        .await;
    reopened.dispatch(AppMsg::CancelRun);
    assert!(reopened.gui.is_cancelling());
    reopened
        .pump_until(Duration::from_secs(5), |d| !d.gui.is_sending())
        .await;
    assert!(reopened.gui.pending_permissions().is_empty());
    // File was NOT modified by cancelled edit!
    assert!(
        !fs::read_to_string(ws.join("src/lib.rs"))
            .unwrap()
            .contains("Cancelled")
    );
    assert!(reopened.gui.messages().len() > msg_count_before_cancel);

    // Restart once more and resume interrupted session
    drop(reopened);
    let mut resumed = GuiDriver::boot(
        LaunchOptions {
            workspace_dir: ws.clone(),
            skip_permissions: false,
            initial_session: Some(sid.clone()),
            initial_agent: None,
        },
        paths,
    );
    resumed
        .pump_until(Duration::from_secs(5), |d| d.gui.engine().is_some())
        .await;
    resumed.dispatch(AppMsg::ComposerChanged("Final check after cancel".into()));
    resumed.dispatch(AppMsg::SubmitPrompt);
    resumed
        .pump_until(Duration::from_secs(5), |d| !d.gui.is_sending())
        .await;
    assert!(resumed.gui.error_banner().is_none());
    assert!(
        resumed
            .gui
            .messages()
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::Assistant)
            .is_some()
    );
    assert!(resumed.max_bus_latency_us < 100_000);
}

#[tokio::test]
async fn gui_composer_multiline_drafts_stale_runs_and_small_window_regression() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("repo-composer");
    init_temp_git_repo(&ws);
    let paths = test_paths(dir.path());

    let requests_received = Arc::new(AtomicUsize::new(0));
    let req_counter = Arc::clone(&requests_received);

    let app = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "object": "list",
                    "data": [{ "id": "local-test", "object": "model" }]
                }))
            }),
        )
        .route(
            "/v1/responses",
            post(move |Json(body): Json<Value>| {
                let req_cnt = Arc::clone(&req_counter);
                async move {
                    req_cnt.fetch_add(1, Ordering::SeqCst);
                    let serialized = serde_json::to_string(&body).unwrap();

                    if serialized.contains("TRIGGER_SECOND_EDIT_NO_PROMPT")
                        && !serialized.contains("SecondEditDone")
                    {
                        let s = stream::iter([
                            Ok::<Event, std::convert::Infallible>(Event::default().data(
                                json!({
                                    "type": "response.output_item.added",
                                    "item": { "type": "function_call", "call_id": "call_always_2", "name": "edit" }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({
                                    "type": "response.output_item.done",
                                    "item": {
                                        "type": "function_call",
                                        "call_id": "call_always_2",
                                        "name": "edit",
                                        "arguments": "{\"filePath\":\"src/lib.rs\",\"oldString\":\"AlwaysApproved\",\"newString\":\"SecondEditDone\"}"
                                    }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({ "type": "response.completed", "response": { "status": "completed", "usage": { "input_tokens": 10, "output_tokens": 5 } } })
                                    .to_string(),
                            )),
                        ]);
                        return Sse::new(s).keep_alive(KeepAlive::default()).into_response();
                    }

                    if serialized.contains("TRIGGER_PERM_ALWAYS")
                        && !serialized.contains("TRIGGER_SECOND_EDIT_NO_PROMPT")
                        && !serialized.contains("Applied replacement")
                    {
                        let s = stream::iter([
                            Ok::<Event, std::convert::Infallible>(Event::default().data(
                                json!({
                                    "type": "response.output_item.added",
                                    "item": { "type": "function_call", "call_id": "call_always", "name": "edit" }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({
                                    "type": "response.output_item.done",
                                    "item": {
                                        "type": "function_call",
                                        "call_id": "call_always",
                                        "name": "edit",
                                        "arguments": "{\"filePath\":\"src/lib.rs\",\"oldString\":\"Hello HomeCode\",\"newString\":\"AlwaysApproved\"}"
                                    }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({ "type": "response.completed", "response": { "status": "completed", "usage": { "input_tokens": 10, "output_tokens": 5 } } })
                                    .to_string(),
                            )),
                        ]);
                        return Sse::new(s).keep_alive(KeepAlive::default()).into_response();
                    }

                    if serialized.contains("TRIGGER_PERM_REJECT")
                        && !serialized.contains("TRIGGER_PERM_ALWAYS")
                        && !serialized.contains("TRIGGER_SECOND_EDIT_NO_PROMPT")
                        && !serialized.contains("rejected permission")
                    {
                        let s = stream::iter([
                            Ok::<Event, std::convert::Infallible>(Event::default().data(
                                json!({
                                    "type": "response.output_item.added",
                                    "item": { "type": "function_call", "call_id": "call_rej", "name": "edit" }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({
                                    "type": "response.output_item.done",
                                    "item": {
                                        "type": "function_call",
                                        "call_id": "call_rej",
                                        "name": "edit",
                                        "arguments": "{\"filePath\":\"src/lib.rs\",\"oldString\":\"Hello HomeCode\",\"newString\":\"RejectedValue\"}"
                                    }
                                })
                                .to_string(),
                            )),
                            Ok(Event::default().data(
                                json!({ "type": "response.completed", "response": { "status": "completed", "usage": { "input_tokens": 10, "output_tokens": 5 } } })
                                    .to_string(),
                            )),
                        ]);
                        return Sse::new(s).keep_alive(KeepAlive::default()).into_response();
                    }

                    if serialized.contains("TRIGGER_SLOW_STREAM")
                        && !serialized.contains("TRIGGER_PERM_REJECT")
                        && !serialized.contains("TRIGGER_PERM_ALWAYS")
                        && !serialized.contains("TRIGGER_SECOND_EDIT_NO_PROMPT")
                    {
                        let s = stream::unfold(0usize, |step| async move {
                            match step {
                                0 => Some((
                                    Ok::<Event, std::convert::Infallible>(
                                        Event::default().data(
                                            json!({ "type": "response.output_text.delta", "delta": "Partial stream chunk " })
                                                .to_string(),
                                        ),
                                    ),
                                    1,
                                )),
                                1 => {
                                    tokio::time::sleep(Duration::from_secs(2)).await;
                                    Some((
                                        Ok(Event::default().data(
                                            json!({
                                                "type": "response.completed",
                                                "response": { "status": "completed", "usage": { "input_tokens": 10, "output_tokens": 4 } }
                                            })
                                            .to_string(),
                                        )),
                                        2,
                                    ))
                                }
                                _ => None,
                            }
                        });
                        return Sse::new(s).keep_alive(KeepAlive::default()).into_response();
                    }

                    let s = stream::iter([
                        Ok::<Event, std::convert::Infallible>(Event::default().data(
                            json!({ "type": "response.output_text.delta", "delta": "Multiline ack OK" })
                                .to_string(),
                        )),
                        Ok(Event::default().data(
                            json!({ "type": "response.completed", "response": { "status": "completed", "usage": { "input_tokens": 12, "output_tokens": 6 } } })
                                .to_string(),
                        )),
                    ]);
                    Sse::new(s).keep_alive(KeepAlive::default()).into_response()
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    fs::write(
        paths.config.join("homecode.jsonc"),
        serde_json::to_string_pretty(&json!({
            "permission": { "edit": "ask" },
            "agent": { "build": { "codeMode": false } },
            "provider": {
                "openai": {
                    "baseURL": format!("http://{addr}/v1"),
                    "apiKey": "sk-test"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut driver = GuiDriver::boot(
        LaunchOptions {
            workspace_dir: ws.clone(),
            skip_permissions: false,
            initial_session: None,
            initial_agent: None,
        },
        paths.clone(),
    );
    // Before EngineReady: send button is disabled
    assert!(!driver.gui.can_submit_prompt());

    driver
        .pump_until(Duration::from_secs(5), |d| {
            d.gui.engine().is_some()
                && d.gui
                    .available_models()
                    .iter()
                    .any(|m| m == "openai/local-test")
        })
        .await;

    // Empty and whitespace-only composer disables submission
    assert!(!driver.gui.can_submit_prompt());
    driver.dispatch(AppMsg::ComposerChanged("   \n  \n  ".into()));
    assert!(!driver.gui.can_submit_prompt());
    driver.dispatch(AppMsg::SubmitPrompt);
    assert_eq!(requests_received.load(Ordering::SeqCst), 0);

    // Real multiline editing: insert, Enter, paste multiline, cursor move, select, backspace
    driver.dispatch(AppMsg::ComposerChanged(String::new()));
    driver.dispatch(AppMsg::ComposerAction(EditorAction::Edit(
        EditorEdit::Insert('A'),
    )));
    driver.dispatch(AppMsg::ComposerAction(EditorAction::Edit(
        EditorEdit::Insert('B'),
    )));
    driver.dispatch(AppMsg::ComposerAction(EditorAction::Edit(
        EditorEdit::Enter,
    )));
    driver.dispatch(AppMsg::ComposerAction(EditorAction::Edit(
        EditorEdit::Paste(Arc::new("Line 2\nLine 3".to_string())),
    )));
    driver.dispatch(AppMsg::ComposerAction(EditorAction::Move(EditorMotion::Up)));
    driver.dispatch(AppMsg::ComposerAction(EditorAction::Move(
        EditorMotion::End,
    )));
    driver.dispatch(AppMsg::ComposerAction(EditorAction::Select(
        EditorMotion::Left,
    )));
    driver.dispatch(AppMsg::ComposerAction(EditorAction::Edit(
        EditorEdit::Backspace,
    )));
    assert_eq!(driver.gui.composer_line_count(), 3);
    assert_eq!(driver.gui.composer_text(), "AB\nLine \nLine 3");
    assert!(driver.gui.can_submit_prompt());

    // Preserve draft across all non-submitting UI navigation & toggles!
    driver.dispatch(AppMsg::SelectModel("openai/local-test".into()));
    driver.dispatch(AppMsg::SelectAgent("build".into()));
    driver.dispatch(AppMsg::SwitchScreen(Screen::Dashboard));
    driver.dispatch(AppMsg::SwitchScreen(Screen::Library));
    driver.dispatch(AppMsg::SwitchScreen(Screen::Settings));
    driver.dispatch(AppMsg::ToggleLeftPanel);
    driver.dispatch(AppMsg::ToggleRightPanel);
    driver.dispatch(AppMsg::ToggleTheme);
    driver.dispatch(AppMsg::SwitchScreen(Screen::NewSession));
    assert_eq!(driver.gui.composer_text(), "AB\nLine \nLine 3");

    // Verify invalid model ref keeps draft intact on failed SubmitPrompt!
    driver.dispatch(AppMsg::SelectModel("broken-model-no-slash".into()));
    driver.dispatch(AppMsg::SubmitPrompt);
    assert!(!driver.gui.is_sending());
    assert!(driver.gui.error_banner().is_some());
    assert_eq!(driver.gui.composer_text(), "AB\nLine \nLine 3");
    driver.dispatch(AppMsg::DismissError);
    driver.dispatch(AppMsg::SelectModel("openai/local-test".into()));

    // Long multiline text paste + responsiveness measurement
    let long_draft: String = (1..=60)
        .map(|i| format!("Line {i:02}: verify internal scroll & responsiveness"))
        .collect::<Vec<_>>()
        .join("\n");
    driver.dispatch(AppMsg::ComposerChanged(String::new()));
    let t_paste = Instant::now();
    driver.dispatch(AppMsg::ComposerAction(EditorAction::Edit(
        EditorEdit::Paste(Arc::new(long_draft.clone())),
    )));
    for _ in 0..20 {
        driver.dispatch(AppMsg::ComposerAction(EditorAction::Edit(
            EditorEdit::Insert('!'),
        )));
    }
    let edit_20_ms = t_paste.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(driver.gui.composer_line_count(), 60);
    assert!(edit_20_ms < 100.0, "composer edit took {edit_20_ms:.2}ms");

    // Submit multiline prompt: draft remains until engine confirms MessageUpdated(User),
    // and double-submit while sending is blocked!
    driver.dispatch(AppMsg::SubmitPrompt);
    assert!(driver.gui.is_sending());
    assert!(!driver.gui.can_submit_prompt());
    driver.dispatch(AppMsg::SubmitPrompt); // double submit ignored!

    driver
        .pump_until(Duration::from_secs(5), |d| !d.gui.is_sending())
        .await;
    assert_eq!(requests_received.load(Ordering::SeqCst), 1);
    assert!(!driver.gui.has_pending_submit());
    assert!(driver.gui.composer_text().is_empty());
    let first_user_text = match &driver.gui.messages()[0].parts[0] {
        Part::Text { text, .. } => text.clone(),
        other => panic!("expected text, got {other:?}"),
    };
    assert!(first_user_text.contains('\n') && first_user_text.contains("Line 60:"));

    // Test slow stream + stale PromptDone + Stop without hanging!
    let sid = driver.gui.active_session_id().unwrap().to_string();
    driver.dispatch(AppMsg::ComposerChanged("TRIGGER_SLOW_STREAM".into()));
    driver.dispatch(AppMsg::SubmitPrompt);
    driver
        .pump_until(Duration::from_secs(5), |d| {
            d.gui.messages().iter().any(|m| {
                m.parts
                    .iter()
                    .any(|p| matches!(p, Part::Text { text, .. } if text.contains("Partial stream chunk")))
            })
        })
        .await;

    // Dispatch stale PromptDone from an earlier run_id -> MUST be ignored!
    driver.dispatch(AppMsg::PromptDone {
        session_id: sid.clone(),
        run_id: 999_999,
        result: Box::new(Err("stale run error".into())),
    });
    assert!(driver.gui.is_sending());
    assert!(driver.gui.error_banner().is_none());

    // Now click Stop during streaming!
    driver.dispatch(AppMsg::CancelRun);
    assert!(driver.gui.is_cancelling());
    driver
        .pump_until(Duration::from_secs(5), |d| !d.gui.is_sending())
        .await;

    // Permission Reject (Deny) preserves file on disk
    driver.dispatch(AppMsg::ComposerChanged("TRIGGER_PERM_REJECT".into()));
    driver.dispatch(AppMsg::SubmitPrompt);
    driver
        .pump_until(Duration::from_secs(5), |d| {
            !d.gui.pending_permissions().is_empty()
        })
        .await;
    let pid_rej = driver.gui.pending_permissions()[0].id.clone();
    driver.dispatch(AppMsg::ReplyPermission {
        request_id: pid_rej,
        reply: "reject",
    });
    driver
        .pump_until(Duration::from_secs(5), |d| !d.gui.is_sending())
        .await;
    assert!(
        !fs::read_to_string(ws.join("src/lib.rs"))
            .unwrap()
            .contains("RejectedValue")
    );

    // Permission Always -> persists rule so 2nd edit does NOT prompt!
    driver.dispatch(AppMsg::ComposerChanged("TRIGGER_PERM_ALWAYS".into()));
    driver.dispatch(AppMsg::SubmitPrompt);
    driver
        .pump_until(Duration::from_secs(5), |d| {
            !d.gui.pending_permissions().is_empty()
        })
        .await;
    let pid_always = driver.gui.pending_permissions()[0].id.clone();
    driver.dispatch(AppMsg::ReplyPermission {
        request_id: pid_always,
        reply: "always",
    });
    driver
        .pump_until(Duration::from_secs(5), |d| !d.gui.is_sending())
        .await;
    assert!(
        fs::read_to_string(ws.join("src/lib.rs"))
            .unwrap()
            .contains("AlwaysApproved")
    );

    driver.dispatch(AppMsg::ComposerChanged(
        "TRIGGER_SECOND_EDIT_NO_PROMPT".into(),
    ));
    driver.dispatch(AppMsg::SubmitPrompt);
    driver
        .pump_until(Duration::from_secs(5), |d| !d.gui.is_sending())
        .await;
    assert!(driver.gui.pending_permissions().is_empty());
    assert!(
        fs::read_to_string(ws.join("src/lib.rs"))
            .unwrap()
            .contains("SecondEditDone")
    );

    // Render compact layouts (sidebars closed/open, Edits tab) without panic
    driver.dispatch(AppMsg::SwitchConversationTab(ConversationTab::Edits));
    let _ = driver.gui.view();
    driver.dispatch(AppMsg::ToggleLeftPanel);
    let _ = driver.gui.view();
    driver.dispatch(AppMsg::ToggleRightPanel);
    let _ = driver.gui.view();

    println!("COMPOSER_MULTILINE_BENCH: paste_plus_20_inserts_ms={edit_20_ms:.3}");
}

fn read_proc_status_kb(key: &str) -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            return rest
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse::<u64>()
                .ok();
        }
    }
    None
}

/// Real end-to-end GUI driver test against live local Ollama (`lfm2.5-thinking:latest`)
/// using a temporary git repository and temporary SQLite database.
#[tokio::test]
#[ignore = "Requires live local Ollama server at 127.0.0.1:11434 with lfm2.5-thinking:latest"]
async fn gui_live_ollama_e2e_journey() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ollama-repo");
    init_temp_git_repo(&ws);
    fs::write(ws.join("note.txt"), "status: pending\n").unwrap();
    let paths = test_paths(dir.path());

    fs::write(
        paths.config.join("homecode.jsonc"),
        serde_json::to_string_pretty(&json!({
            "permission": { "edit": "ask" },
            "agent": { "build": { "codeMode": false } },
            "provider": {
                "ollama": {
                    "baseURL": "http://127.0.0.1:11434/v1"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let t_boot = Instant::now();
    let mut driver = GuiDriver::boot(
        LaunchOptions {
            workspace_dir: ws.clone(),
            skip_permissions: false,
            initial_session: None,
            initial_agent: None,
        },
        paths.clone(),
    );
    driver
        .pump_until(Duration::from_secs(5), |d| {
            d.gui.engine().is_some()
                && d.gui
                    .available_models()
                    .iter()
                    .any(|m| m.starts_with("ollama/") && m.contains("lfm2.5"))
        })
        .await;
    let boot_ms = t_boot.elapsed().as_secs_f64() * 1000.0;
    let model = driver
        .gui
        .available_models()
        .iter()
        .find(|m| m.starts_with("ollama/") && m.contains("lfm2.5"))
        .cloned()
        .unwrap();
    driver.dispatch(AppMsg::SelectModel(model.clone()));

    // Turn 1: Inspect note.txt using read tool
    driver.dispatch(AppMsg::ComposerChanged(
        "Use the `read` tool on filePath `note.txt` and tell me its exact content.".into(),
    ));
    driver.dispatch(AppMsg::SubmitPrompt);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    let mut permissions_approved = 0usize;
    loop {
        if !driver.gui.is_sending() {
            break;
        }
        if let Some(perm) = driver.gui.pending_permissions().first().cloned() {
            permissions_approved += 1;
            driver.dispatch(AppMsg::ReplyPermission {
                request_id: perm.id,
                reply: "once",
            });
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("Ollama GUI turn 1 timed out");
        }
        let _ = driver
            .try_pump_until(Duration::from_millis(200), |d| {
                !d.gui.is_sending() || !d.gui.pending_permissions().is_empty()
            })
            .await;
    }

    // Turn 2: Modify note.txt (triggers PermissionAsked on `edit` -> Allow Once)
    driver.dispatch(AppMsg::ComposerChanged(
        "Now call the `write` tool with filePath=\"note.txt\" and content=\"status: verified\\n\"."
            .into(),
    ));
    driver.dispatch(AppMsg::SubmitPrompt);
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(90);
    loop {
        if !driver.gui.is_sending() {
            break;
        }
        if let Some(perm) = driver.gui.pending_permissions().first().cloned() {
            permissions_approved += 1;
            driver.dispatch(AppMsg::ReplyPermission {
                request_id: perm.id,
                reply: "once",
            });
        }
        if tokio::time::Instant::now() >= deadline2 {
            panic!(
                "Ollama GUI turn 2 timed out; error={:?}, msgs={}",
                driver.gui.error_banner(),
                driver.gui.messages().len()
            );
        }
        let _ = driver
            .try_pump_until(Duration::from_millis(200), |d| {
                !d.gui.is_sending() || !d.gui.pending_permissions().is_empty()
            })
            .await;
    }

    for (i, m) in driver.gui.messages().iter().enumerate() {
        println!(
            "  ollama_msg[{i}] role={:?} parts={:?}",
            m.role,
            m.parts
                .iter()
                .map(|p| match p {
                    Part::Reasoning { text, .. } => format!("Reasoning({}c)", text.len()),
                    Part::Text { text, .. } => format!("Text({:?})", text),
                    Part::Tool { tool, state, .. } =>
                        format!("Tool({tool}:{:?}:{:?})", state.status, state.error),
                    Part::Patch { files, .. } => format!("Patch({files:?})"),
                    other => format!("{other:?}"),
                })
                .collect::<Vec<_>>()
        );
    }

    let note_content = fs::read_to_string(ws.join("note.txt")).unwrap();
    let sid = driver
        .gui
        .active_session_id()
        .expect("active session")
        .to_string();
    let msg_count = driver.gui.messages().len();
    let changes = driver.gui.file_changes();
    let max_bus_us = driver.max_bus_latency_us;
    let rss_kb = read_proc_status_kb("VmRSS:");

    // Close & reopen session cleanly
    drop(driver);
    let mut reopened = GuiDriver::boot(
        LaunchOptions {
            workspace_dir: ws.clone(),
            skip_permissions: false,
            initial_session: Some(sid.clone()),
            initial_agent: None,
        },
        paths,
    );
    reopened
        .pump_until(Duration::from_secs(5), |d| d.gui.engine().is_some())
        .await;
    assert_eq!(reopened.gui.selected_model(), model);
    assert_eq!(reopened.gui.messages().len(), msg_count);

    println!(
        "OLLAMA_GUI_E2E: model={model} boot_ms={boot_ms:.2} permissions_approved={permissions_approved} msgs={msg_count} changes={} max_bus_latency_us={max_bus_us} rss_kb={rss_kb:?} note={note_content:?}",
        changes.len()
    );
    assert!(
        reopened.gui.error_banner().is_none(),
        "unexpected error: {:?}",
        reopened.gui.error_banner()
    );
    assert!(note_content.contains("verified"), "got: {note_content:?}");
}

#[tokio::test]
async fn gui_questions_title_context_metrics_and_reject() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("repo-questions");
    init_temp_git_repo(&ws);
    let paths = test_paths(dir.path());

    let app = Router::new().route(
        "/v1/responses",
        post(|Json(body): Json<Value>| async move {
            let serialized = serde_json::to_string(&body).unwrap();

            if serialized.contains("ASK_REJECT") && !serialized.contains("dismissed") {
                let question_args = json!({
                    "questions": [{
                        "question": "Should I continue?",
                        "header": "Continue",
                        "options": [
                            {"label": "Yes", "description": "Continue the task"},
                            {"label": "No", "description": "Stop here"}
                        ]
                    }]
                });
                let s = stream::iter([
                    Ok::<Event, std::convert::Infallible>(Event::default().data(
                        json!({
                            "type": "response.output_item.done",
                            "item": {
                                "type": "function_call",
                                "call_id": "call_reject",
                                "name": "question",
                                "arguments": question_args.to_string()
                            }
                        })
                        .to_string(),
                    )),
                    Ok(Event::default().data(
                        json!({ "type": "response.completed", "response": { "status": "completed", "usage": { "input_tokens": 20, "output_tokens": 7 } } })
                            .to_string(),
                    )),
                ]);
                return Sse::new(s).keep_alive(KeepAlive::default()).into_response();
            }

            if serialized.contains("Audit repository layout")
                && !serialized.contains("User has answered")
                && !serialized.contains("ASI_QUESTION_DONE")
            {
                let question_args = json!({
                    "questions": [
                        {
                            "question": "Which checks should run?",
                            "header": "Checks",
                            "context": "Pick every check that should run.",
                            "multiple": true,
                            "options": [
                                {"label": "Alpha", "description": "First check", "recommended": true},
                                {"label": "Beta", "description": "Second check"}
                            ]
                        },
                        {
                            "question": "Proceed with edits?",
                            "header": "Confirm",
                            "options": [
                                {"label": "Approve", "description": "Apply changes"},
                                {"label": "Revise", "description": "Keep planning"}
                            ]
                        }
                    ]
                });
                let s = stream::iter([
                    Ok::<Event, std::convert::Infallible>(Event::default().data(
                        json!({
                            "type": "response.output_item.done",
                            "item": {
                                "type": "function_call",
                                "call_id": "call_question",
                                "name": "question",
                                "arguments": question_args.to_string()
                            }
                        })
                        .to_string(),
                    )),
                    Ok(Event::default().data(
                        json!({ "type": "response.completed", "response": { "status": "completed", "usage": { "input_tokens": 50, "output_tokens": 10 } } })
                            .to_string(),
                    )),
                ]);
                return Sse::new(s).keep_alive(KeepAlive::default()).into_response();
            }

            let reply = if serialized.contains("ASK_REJECT") {
                "Stopped after question dismissal."
            } else {
                "All set."
            };
            let s = stream::iter([
                Ok::<Event, std::convert::Infallible>(
                    Event::default()
                        .data(json!({ "type": "response.output_text.delta", "delta": reply }).to_string()),
                ),
                Ok(Event::default().data(
                    json!({ "type": "response.completed", "response": { "status": "completed", "usage": { "input_tokens": 1234, "output_tokens": 56 } } })
                        .to_string(),
                )),
            ]);
            Sse::new(s).keep_alive(KeepAlive::default()).into_response()
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    fs::write(
        paths.config.join("homecode.jsonc"),
        serde_json::to_string_pretty(&json!({
            "permission": { "edit": "allow" },
            "agent": { "build": { "codeMode": false } },
            "provider": {
                "openai": {
                    "baseURL": format!("http://{addr}/v1"),
                    "apiKey": "sk-test",
                    "context_window": 64000
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut driver = GuiDriver::boot(
        LaunchOptions {
            workspace_dir: ws.clone(),
            skip_permissions: false,
            initial_session: None,
            initial_agent: None,
        },
        paths,
    );
    driver
        .pump_until(Duration::from_secs(5), |d| d.gui.engine().is_some())
        .await;
    driver.dispatch(AppMsg::SelectModel("openai/test-model".into()));

    driver.dispatch(AppMsg::ComposerChanged(
        "Audit repository layout before changing files".into(),
    ));
    driver.dispatch(AppMsg::SubmitPrompt);
    driver
        .pump_until(Duration::from_secs(5), |d| {
            !d.gui.pending_questions().is_empty()
        })
        .await;
    assert_eq!(
        driver.gui.active_title(),
        "Audit repository layout before changing files"
    );
    assert!(
        driver
            .gui
            .sessions()
            .iter()
            .any(|s| s.title == "Audit repository layout before changing files")
    );
    assert!(
        driver.gui.messages().iter().any(|m| {
            m.parts
                .iter()
                .any(|p| matches!(p, Part::Tool { tool, .. } if tool == "question"))
        }),
        "question tool call should be visible in messages"
    );
    let _ = driver.gui.view();

    let request_id = driver.gui.pending_questions()[0].id.clone();
    let parsed = driver.gui.pending_questions()[0].parsed();
    assert_eq!(parsed.len(), 2);
    assert!(parsed[0].multiple);
    assert!(parsed[0].options[0].recommended);

    driver.dispatch(AppMsg::QuestionSelectOption {
        request_id: request_id.clone(),
        question_index: 0,
        label: "Alpha".into(),
    });
    driver.dispatch(AppMsg::QuestionCustomToggled {
        request_id: request_id.clone(),
        question_index: 0,
    });
    driver.dispatch(AppMsg::QuestionCustomChanged {
        request_id: request_id.clone(),
        question_index: 0,
        value: "Gamma".into(),
    });
    driver.dispatch(AppMsg::QuestionTabChanged {
        request_id: request_id.clone(),
        tab: 1,
    });
    driver.dispatch(AppMsg::QuestionSelectOption {
        request_id: request_id.clone(),
        question_index: 1,
        label: "Approve".into(),
    });
    let _ = driver.gui.view();
    driver.dispatch(AppMsg::QuestionSubmit {
        request_id: request_id.clone(),
    });
    driver
        .pump_until(Duration::from_secs(5), |d| !d.gui.is_sending())
        .await;
    assert!(driver.gui.pending_questions().is_empty());

    let answered_tool = driver
        .gui
        .messages()
        .iter()
        .flat_map(|m| m.parts.iter())
        .find_map(|p| match p {
            Part::Tool { tool, state, .. } if tool == "question" => Some(state),
            _ => None,
        })
        .expect("question tool part");
    assert_eq!(answered_tool.status, ToolStateKind::Completed);
    let output = answered_tool.output.clone().unwrap_or_default();
    assert!(
        output.contains("Alpha") && output.contains("Gamma"),
        "got: {output}"
    );
    assert!(output.contains("Approve"), "got: {output}");
    assert!(driver.gui.messages().iter().any(|m| {
        m.role == MessageRole::Assistant
            && m.parts
                .iter()
                .any(|p| matches!(p, Part::Text { text, .. } if text.contains("All set.")))
    }));

    let usage = driver.gui.context_usage();
    assert_eq!(usage.tokens, 1290);
    assert_eq!(usage.limit, 64000);
    assert!(
        (usage.percent - 2.015625).abs() < 0.01,
        "percent={}",
        usage.percent
    );
    assert!(!driver.gui.elapsed_label().is_empty());

    driver.dispatch(AppMsg::ComposerChanged("ASK_REJECT".into()));
    driver.dispatch(AppMsg::SubmitPrompt);
    driver
        .pump_until(Duration::from_secs(5), |d| {
            !d.gui.pending_questions().is_empty()
        })
        .await;
    let reject_id = driver.gui.pending_questions()[0].id.clone();
    driver.dispatch(AppMsg::QuestionReject {
        request_id: reject_id,
    });
    driver
        .pump_until(Duration::from_secs(5), |d| !d.gui.is_sending())
        .await;
    assert!(driver.gui.pending_questions().is_empty());
    assert!(driver.gui.messages().iter().any(|m| {
        m.parts.iter().any(|p| {
            matches!(p, Part::Tool { tool, state, .. } if tool == "question"
                && state.status == ToolStateKind::Error
                && state.error.as_deref().is_some_and(|e| e.contains("dismissed")))
        })
    }));
}
