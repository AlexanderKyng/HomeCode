use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, TimeZone};
use futures::stream;
use homecode_core::agent::parse_model_ref;
use homecode_core::bus::BusEvent;
use homecode_core::ir::{
    Message as IrMessage, MessageRole, Part, Session, SessionStatus, TodoItem, TodoStatus,
    ToolStateKind,
};
use homecode_core::paths::AppPaths;
use homecode_core::permission::Reply;
use homecode_session::SessionEngine;
use iced::font::Family;
use iced::keyboard;
use iced::widget::text::Wrapping;
use iced::widget::{
    button, column, container, horizontal_space, image, pick_list, progress_bar, row, scrollable,
    text, text_editor, text_input, vertical_space,
};
use iced::{Alignment, Element, Font, Length, Padding, Size, Subscription, Task, Theme, window};
use serde_json::Value;

use crate::markdown;
use crate::state::{
    FileChangeSummary, PersistedGuiState, collect_file_changes, discover_local_models,
};
use crate::theme::{self, ColorScheme, Palette};

const INTER_TTF: &[u8] = include_bytes!("../../../assets/Inter.ttf");
const LOGO_MARK_PNG: &[u8] = include_bytes!("../../../assets/home-logo-small.png");
const WINDOW_ICON_PNG: &[u8] = include_bytes!("../../../assets/homecode-512.png");

#[derive(Debug, Clone)]
pub struct LaunchOptions {
    pub workspace_dir: PathBuf,
    pub skip_permissions: bool,
    pub initial_session: Option<String>,
    pub initial_agent: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    NewSession,
    Dashboard,
    Agent,
    Library,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationTab {
    Messages,
    Edits,
}

#[derive(Debug, Clone)]
pub struct PendingPermission {
    pub id: String,
    pub session_id: String,
    pub permission: String,
    pub patterns: Vec<String>,
    pub metadata: Value,
    pub always: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PendingQuestion {
    pub id: String,
    pub session_id: String,
    pub questions: Value,
    pub custom_answer: String,
}

#[derive(Clone)]
pub struct EngineHandle(pub Arc<SessionEngine>);

impl std::fmt::Debug for EngineHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EngineHandle(..)")
    }
}

#[derive(Debug, Clone)]
pub enum AppMsg {
    EngineReady(Result<EngineHandle, String>),
    ModelsDiscovered(Vec<String>),
    RefreshModels,
    SwitchScreen(Screen),
    ToggleLeftPanel,
    ToggleRightPanel,
    ToggleTheme,
    ToggleSearch,
    SearchChanged(String),
    ComposerAction(text_editor::Action),
    ComposerChanged(String),
    SubmitPrompt,
    UseStarterPrompt(String),
    CancelRun,
    NewTask,
    SelectSession(String),
    DeleteSession(String),
    SelectAgent(String),
    SelectModel(String),
    SwitchConversationTab(ConversationTab),
    ToggleReasoning(String),
    ToggleTool(String),
    ToggleEditDiff(String),
    FeedScrolled(f32),
    JumpToLatest,
    Bus(BusEvent),
    PromptDone {
        session_id: String,
        run_id: u64,
        result: Box<Result<IrMessage, String>>,
    },
    ReplyPermission {
        request_id: String,
        reply: &'static str,
    },
    AnswerQuestion {
        request_id: String,
        answer: String,
    },
    QuestionInputChanged(String),
    DismissError,
    Noop,
}

pub struct GuiState {
    options: LaunchOptions,
    paths: AppPaths,
    persisted: PersistedGuiState,
    engine: Option<Arc<SessionEngine>>,
    init_error: Option<String>,
    screen: Screen,
    scheme: ColorScheme,
    left_open: bool,
    right_open: bool,
    search_open: bool,
    search_query: String,
    conversation_tab: ConversationTab,

    sessions: Vec<Session>,
    active_session_id: Option<String>,
    messages: Vec<IrMessage>,
    todos: Vec<TodoItem>,
    session_status: SessionStatus,
    branch: Option<String>,

    composer_content: text_editor::Content,
    pending_submit: Option<(String, u64)>,
    next_run_id: u64,
    active_runs: HashMap<String, u64>,
    cancelling_runs: HashSet<String>,
    selected_agent: String,
    available_agents: Vec<String>,
    selected_model: String,
    available_models: Vec<String>,
    discovering_models: bool,

    collapsed_reasoning: HashSet<String>,
    expanded_tools: HashSet<String>,
    collapsed_diffs: HashSet<String>,
    pending_permissions: Vec<PendingPermission>,
    pending_questions: Vec<PendingQuestion>,
    error_banner: Option<String>,

    follow_bottom: bool,
    last_scroll_snap: Option<Instant>,
    last_bus_latency_us: Option<u64>,

    logo_handle: image::Handle,
    feed_scroll_id: scrollable::Id,
}

pub fn run_gui(options: LaunchOptions) -> iced::Result {
    let icon = window::icon::from_file_data(WINDOW_ICON_PNG, None).ok();
    let window_settings = window::Settings {
        size: Size::new(1380.0, 860.0),
        min_size: Some(Size::new(920.0, 600.0)),
        icon,
        ..Default::default()
    };

    iced::application("HomeCode", GuiState::update, GuiState::view)
        .font(INTER_TTF)
        .default_font(Font::with_name("Inter"))
        .theme(GuiState::iced_theme)
        .subscription(GuiState::subscription)
        .window(window_settings)
        .run_with(move || GuiState::boot(options))
}

impl GuiState {
    pub fn boot(options: LaunchOptions) -> (Self, Task<AppMsg>) {
        Self::boot_with_paths(options, AppPaths::resolve())
    }

    pub fn boot_with_paths(options: LaunchOptions, paths: AppPaths) -> (Self, Task<AppMsg>) {
        let dir = options.workspace_dir.clone();
        let skip = options.skip_permissions;
        let persisted = PersistedGuiState::load(&paths);
        let init_agent = options
            .initial_agent
            .clone()
            .or_else(|| persisted.selected_agent.clone())
            .unwrap_or_else(|| "build".to_string());
        let init_model = persisted
            .selected_model
            .clone()
            .unwrap_or_else(|| "default".to_string());
        let mut init_models = vec!["default".to_string()];
        if init_model != "default" && !init_models.contains(&init_model) {
            init_models.push(init_model.clone());
        }

        let state = Self {
            options: options.clone(),
            paths: paths.clone(),
            persisted: persisted.clone(),
            engine: None,
            init_error: None,
            screen: if options.initial_session.is_some() {
                Screen::Agent
            } else {
                Screen::NewSession
            },
            scheme: persisted.scheme,
            left_open: persisted.left_open,
            right_open: persisted.right_open,
            search_open: false,
            search_query: String::new(),
            conversation_tab: ConversationTab::Messages,
            sessions: Vec::new(),
            active_session_id: options.initial_session,
            messages: Vec::new(),
            todos: Vec::new(),
            session_status: SessionStatus::Idle,
            branch: detect_git_branch(&dir),
            composer_content: text_editor::Content::new(),
            pending_submit: None,
            next_run_id: 1,
            active_runs: HashMap::new(),
            cancelling_runs: HashSet::new(),
            selected_agent: init_agent,
            available_agents: vec!["build".to_string(), "plan".to_string()],
            selected_model: init_model,
            available_models: init_models,
            discovering_models: false,
            collapsed_reasoning: HashSet::new(),
            expanded_tools: HashSet::new(),
            collapsed_diffs: HashSet::new(),
            pending_permissions: Vec::new(),
            pending_questions: Vec::new(),
            error_banner: None,
            follow_bottom: true,
            last_scroll_snap: None,
            last_bus_latency_us: None,
            logo_handle: image::Handle::from_bytes(LOGO_MARK_PNG),
            feed_scroll_id: scrollable::Id::unique(),
        };

        let init_task = Task::perform(
            async move {
                SessionEngine::init_with_paths(paths, dir, skip)
                    .await
                    .map(EngineHandle)
            },
            AppMsg::EngineReady,
        );
        (state, init_task)
    }

    pub fn engine(&self) -> Option<&Arc<SessionEngine>> {
        self.engine.as_ref()
    }

    pub fn init_error(&self) -> Option<&str> {
        self.init_error.as_deref()
    }

    pub fn screen(&self) -> Screen {
        self.screen
    }

    pub fn active_session_id(&self) -> Option<&str> {
        self.active_session_id.as_deref()
    }

    pub fn sessions(&self) -> &[Session] {
        &self.sessions
    }

    pub fn messages(&self) -> &[IrMessage] {
        &self.messages
    }

    pub fn todos(&self) -> &[TodoItem] {
        &self.todos
    }

    pub fn selected_model(&self) -> &str {
        &self.selected_model
    }

    pub fn available_models(&self) -> &[String] {
        &self.available_models
    }

    pub fn selected_agent(&self) -> &str {
        &self.selected_agent
    }

    pub fn pending_permissions(&self) -> &[PendingPermission] {
        &self.pending_permissions
    }

    pub fn pending_questions(&self) -> &[PendingQuestion] {
        &self.pending_questions
    }

    pub fn session_status(&self) -> &SessionStatus {
        &self.session_status
    }

    pub fn error_banner(&self) -> Option<&str> {
        self.error_banner.as_deref()
    }

    pub fn conversation_tab(&self) -> ConversationTab {
        self.conversation_tab
    }

    pub fn file_changes(&self) -> Vec<FileChangeSummary> {
        let active_session = self
            .active_session_id
            .as_deref()
            .and_then(|id| self.sessions.iter().find(|s| s.id == id));
        collect_file_changes(active_session, &self.messages)
    }

    pub fn is_sending(&self) -> bool {
        self.active_session_id
            .as_deref()
            .is_some_and(|id| self.active_runs.contains_key(id))
    }

    pub fn composer_text(&self) -> String {
        self.composer_content
            .lines()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn composer_line_count(&self) -> usize {
        self.composer_content.line_count()
    }

    pub fn has_pending_submit(&self) -> bool {
        self.pending_submit.is_some()
    }

    pub fn can_submit_prompt(&self) -> bool {
        self.engine.is_some()
            && !self.is_sending()
            && self.pending_submit.is_none()
            && !self.composer_content.text().trim().is_empty()
    }

    pub fn is_cancelling(&self) -> bool {
        self.active_session_id
            .as_deref()
            .is_some_and(|id| self.cancelling_runs.contains(id))
    }

    pub fn last_bus_latency_us(&self) -> Option<u64> {
        self.last_bus_latency_us
    }

    fn save_persisted(&mut self) {
        self.persisted.scheme = self.scheme;
        self.persisted.left_open = self.left_open;
        self.persisted.right_open = self.right_open;
        self.persisted.selected_model = Some(self.selected_model.clone());
        self.persisted.selected_agent = Some(self.selected_agent.clone());
        let _ = self.persisted.save(&self.paths);
    }

    fn iced_theme(&self) -> Theme {
        match self.scheme {
            ColorScheme::Light => Theme::Light,
            ColorScheme::Dark => Theme::Dark,
        }
    }

    fn palette(&self) -> Palette {
        Palette::for_scheme(self.scheme)
    }

    pub fn subscription(&self) -> Subscription<AppMsg> {
        let Some(engine) = &self.engine else {
            return Subscription::none();
        };
        let bus = engine.bus.clone();
        Subscription::run_with_id(
            "homecode-engine-bus",
            stream::unfold(bus.subscribe(), |mut rx| async move {
                loop {
                    match rx.recv().await {
                        Ok(ev) => return Some((AppMsg::Bus(ev), rx)),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                    }
                }
            }),
        )
    }

    pub fn update(&mut self, msg: AppMsg) -> Task<AppMsg> {
        match msg {
            AppMsg::EngineReady(Ok(EngineHandle(engine))) => {
                self.engine = Some(engine.clone());
                let mut agents = engine
                    .agents
                    .list()
                    .into_iter()
                    .filter(|a| !a.hidden && a.mode != homecode_core::agent::AgentMode::Subagent)
                    .map(|a| a.name.clone())
                    .collect::<Vec<_>>();
                if !agents.is_empty() {
                    self.available_agents = agents.clone();
                    if !agents.contains(&self.selected_agent) {
                        self.selected_agent = agents.remove(0);
                    }
                }
                self.refresh_models(&engine);
                self.refresh_sessions(&engine);

                let loaded_initial = if let Some(sid) = self.active_session_id.clone() {
                    self.load_session_into_view(&engine, &sid);
                    self.screen = Screen::Agent;
                    self.follow_bottom = true;
                    self.last_scroll_snap = Some(Instant::now());
                    true
                } else {
                    false
                };

                self.discovering_models = true;
                let cfg = (*engine.config).clone();
                let discover_task =
                    Task::perform(discover_local_models(cfg), AppMsg::ModelsDiscovered);
                if loaded_initial {
                    Task::batch([
                        discover_task,
                        scrollable::snap_to(
                            self.feed_scroll_id.clone(),
                            scrollable::RelativeOffset::END,
                        ),
                    ])
                } else {
                    discover_task
                }
            }
            AppMsg::EngineReady(Err(err)) => {
                self.init_error = Some(err);
                Task::none()
            }
            AppMsg::ModelsDiscovered(discovered) => {
                self.discovering_models = false;
                for m in discovered {
                    if !self.available_models.contains(&m) {
                        self.available_models.push(m);
                    }
                }
                Task::none()
            }
            AppMsg::RefreshModels => {
                if let Some(engine) = &self.engine {
                    self.discovering_models = true;
                    let cfg = (*engine.config).clone();
                    return Task::perform(discover_local_models(cfg), AppMsg::ModelsDiscovered);
                }
                Task::none()
            }
            AppMsg::SwitchScreen(screen) => {
                self.screen = screen;
                Task::none()
            }
            AppMsg::ToggleLeftPanel => {
                self.left_open = !self.left_open;
                self.save_persisted();
                Task::none()
            }
            AppMsg::ToggleRightPanel => {
                self.right_open = !self.right_open;
                self.save_persisted();
                Task::none()
            }
            AppMsg::ToggleTheme => {
                self.scheme = match self.scheme {
                    ColorScheme::Light => ColorScheme::Dark,
                    ColorScheme::Dark => ColorScheme::Light,
                };
                self.save_persisted();
                Task::none()
            }
            AppMsg::ToggleSearch => {
                self.search_open = !self.search_open;
                if !self.search_open {
                    self.search_query.clear();
                }
                Task::none()
            }
            AppMsg::SearchChanged(q) => {
                self.search_query = q;
                Task::none()
            }
            AppMsg::ComposerAction(action) => {
                self.composer_content.perform(action);
                Task::none()
            }
            AppMsg::ComposerChanged(val) => {
                self.composer_content = text_editor::Content::with_text(&val);
                Task::none()
            }
            AppMsg::UseStarterPrompt(prompt) => {
                if self.is_sending() || self.pending_submit.is_some() {
                    return Task::none();
                }
                self.composer_content = text_editor::Content::with_text(&prompt);
                self.update(AppMsg::SubmitPrompt)
            }
            AppMsg::SubmitPrompt => {
                let text = self.composer_content.text().trim().to_string();
                if text.is_empty() || self.is_sending() || self.pending_submit.is_some() {
                    return Task::none();
                }
                let Some(engine) = self.engine.clone() else {
                    self.error_banner = Some("Engine is still initializing.".to_string());
                    return Task::none();
                };

                let model_override = (self.selected_model != "default")
                    .then(|| parse_model_ref(&self.selected_model))
                    .flatten();
                if self.selected_model != "default" && model_override.is_none() {
                    self.error_banner = Some(format!(
                        "Invalid model reference '{}' (expected provider/model).",
                        self.selected_model
                    ));
                    return Task::none();
                }
                let agent_name = self.selected_agent.clone();

                let sid = match self.active_session_id.clone() {
                    Some(id) if self.screen == Screen::Agent => id,
                    _ => match engine.create_session(
                        None,
                        Some(agent_name.clone()),
                        model_override.clone(),
                        None,
                    ) {
                        Ok(session) => {
                            let id = session.id.clone();
                            self.active_session_id = Some(id.clone());
                            self.messages.clear();
                            self.todos.clear();
                            self.refresh_sessions(&engine);
                            id
                        }
                        Err(err) => {
                            self.error_banner = Some(err);
                            return Task::none();
                        }
                    },
                };

                if self.active_runs.contains_key(&sid) {
                    return Task::none();
                }

                let run_id = self.next_run_id;
                self.next_run_id += 1;
                // Keep the draft in `composer_content` until the engine confirms handoff
                // via `BusEvent::MessageUpdated` (User) or `PromptDone(Ok)`.
                self.pending_submit = Some((sid.clone(), run_id));
                self.active_runs.insert(sid.clone(), run_id);
                self.cancelling_runs.remove(&sid);
                self.session_status = SessionStatus::Busy;
                self.screen = Screen::Agent;
                self.error_banner = None;
                self.follow_bottom = true;

                let sid_clone = sid.clone();
                let fut = async move {
                    let result = engine
                        .prompt(&sid_clone, &text, Some(&agent_name), model_override)
                        .await;
                    (sid_clone, run_id, result)
                };
                Task::batch([
                    Task::perform(fut, |(session_id, run_id, result)| AppMsg::PromptDone {
                        session_id,
                        run_id,
                        result: Box::new(result),
                    }),
                    scrollable::snap_to(
                        self.feed_scroll_id.clone(),
                        scrollable::RelativeOffset::END,
                    ),
                ])
            }
            AppMsg::PromptDone {
                session_id,
                run_id,
                result,
            } => {
                if self.active_runs.get(&session_id).copied() != Some(run_id) {
                    return Task::none();
                }
                self.active_runs.remove(&session_id);
                self.cancelling_runs.remove(&session_id);
                self.pending_permissions
                    .retain(|p| p.session_id != session_id);
                self.pending_questions
                    .retain(|q| q.session_id != session_id);

                if self.pending_submit.as_ref() == Some(&(session_id.clone(), run_id)) {
                    self.pending_submit = None;
                    if result.is_ok() {
                        self.composer_content = text_editor::Content::new();
                    }
                }

                if self.active_session_id.as_deref() == Some(session_id.as_str()) {
                    self.session_status = SessionStatus::Idle;
                    if let Err(err) = *result {
                        self.error_banner = Some(err);
                    }
                    if let Some(engine) = self.engine.clone() {
                        self.reload_messages_from_store(&engine, &session_id);
                    }
                }
                if let Some(engine) = self.engine.clone() {
                    self.refresh_sessions(&engine);
                }
                if self.follow_bottom && self.screen == Screen::Agent {
                    scrollable::snap_to(
                        self.feed_scroll_id.clone(),
                        scrollable::RelativeOffset::END,
                    )
                } else {
                    Task::none()
                }
            }
            AppMsg::CancelRun => {
                if let (Some(engine), Some(sid)) = (&self.engine, &self.active_session_id)
                    && self.active_runs.contains_key(sid)
                {
                    self.cancelling_runs.insert(sid.clone());
                    engine.cancel(sid);
                }
                Task::none()
            }
            AppMsg::NewTask => {
                self.active_session_id = None;
                self.messages.clear();
                self.todos.clear();
                self.session_status = SessionStatus::Idle;
                self.screen = Screen::NewSession;
                self.error_banner = None;
                self.follow_bottom = true;
                self.selected_model = self
                    .persisted
                    .selected_model
                    .clone()
                    .unwrap_or_else(|| "default".to_string());
                self.selected_agent = self
                    .persisted
                    .selected_agent
                    .clone()
                    .unwrap_or_else(|| "build".to_string());
                Task::none()
            }
            AppMsg::SelectSession(sid) => {
                if let Some(engine) = self.engine.clone() {
                    self.active_session_id = Some(sid.clone());
                    self.error_banner = None;
                    self.follow_bottom = true;
                    self.session_status = if self.active_runs.contains_key(&sid) {
                        SessionStatus::Busy
                    } else {
                        SessionStatus::Idle
                    };
                    self.load_session_into_view(&engine, &sid);
                    self.screen = Screen::Agent;
                    return scrollable::snap_to(
                        self.feed_scroll_id.clone(),
                        scrollable::RelativeOffset::END,
                    );
                }
                Task::none()
            }
            AppMsg::SelectAgent(agent) => {
                self.selected_agent = agent.clone();
                if !self.available_agents.contains(&agent) {
                    self.available_agents.push(agent.clone());
                }
                self.save_persisted();
                if let (Some(engine), Some(sid)) = (&self.engine, &self.active_session_id)
                    && let Ok(Some(mut session)) = engine.store.get_session(sid)
                {
                    session.agent = Some(agent);
                    if let Err(err) = engine.store.upsert_session(&session) {
                        self.error_banner = Some(err.to_string());
                    } else {
                        if let Some(existing) =
                            self.sessions.iter_mut().find(|s| s.id == session.id)
                        {
                            *existing = session.clone();
                        }
                        engine.bus.publish(BusEvent::SessionUpdated {
                            info: Box::new(session),
                        });
                    }
                }
                Task::none()
            }
            AppMsg::SelectModel(model) => {
                self.selected_model = model.clone();
                if !self.available_models.contains(&model) {
                    self.available_models.push(model.clone());
                }
                self.save_persisted();
                if let (Some(engine), Some(sid)) = (&self.engine, &self.active_session_id)
                    && let Ok(Some(mut session)) = engine.store.get_session(sid)
                {
                    session.model = (model != "default")
                        .then(|| parse_model_ref(&model))
                        .flatten();
                    if let Err(err) = engine.store.upsert_session(&session) {
                        self.error_banner = Some(err.to_string());
                    } else {
                        if let Some(existing) =
                            self.sessions.iter_mut().find(|s| s.id == session.id)
                        {
                            *existing = session.clone();
                        }
                        engine.bus.publish(BusEvent::SessionUpdated {
                            info: Box::new(session),
                        });
                    }
                }
                Task::none()
            }
            AppMsg::DeleteSession(sid) => {
                if let Some(engine) = self.engine.clone() {
                    if let Err(err) = engine.store.delete_session(&sid) {
                        self.error_banner = Some(err.to_string());
                    } else {
                        if self.active_session_id.as_deref() == Some(sid.as_str()) {
                            self.active_session_id = None;
                            self.messages.clear();
                            self.todos.clear();
                            self.screen = Screen::NewSession;
                        }
                        self.refresh_sessions(&engine);
                    }
                }
                Task::none()
            }
            AppMsg::SwitchConversationTab(tab) => {
                self.conversation_tab = tab;
                Task::none()
            }
            AppMsg::ToggleReasoning(id) => {
                if !self.collapsed_reasoning.remove(&id) {
                    self.collapsed_reasoning.insert(id);
                }
                Task::none()
            }
            AppMsg::ToggleTool(id) => {
                if !self.expanded_tools.remove(&id) {
                    self.expanded_tools.insert(id);
                }
                Task::none()
            }
            AppMsg::ToggleEditDiff(path) => {
                if !self.collapsed_diffs.remove(&path) {
                    self.collapsed_diffs.insert(path);
                }
                Task::none()
            }
            AppMsg::FeedScrolled(rel_y) => {
                if self
                    .last_scroll_snap
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(250))
                    && rel_y == 0.0
                {
                    return Task::none();
                }
                self.follow_bottom = rel_y >= 0.96;
                Task::none()
            }
            AppMsg::JumpToLatest => {
                self.follow_bottom = true;
                self.last_scroll_snap = Some(Instant::now());
                scrollable::snap_to(self.feed_scroll_id.clone(), scrollable::RelativeOffset::END)
            }
            AppMsg::ReplyPermission { request_id, reply } => {
                if let Some(engine) = &self.engine {
                    let parsed = match reply {
                        "once" => Reply::Once,
                        "always" => Reply::Always,
                        _ => Reply::Reject,
                    };
                    if engine.reply_permission(&request_id, parsed, None) {
                        self.pending_permissions.retain(|p| p.id != request_id);
                    }
                }
                Task::none()
            }
            AppMsg::QuestionInputChanged(val) => {
                if !self.pending_questions.is_empty() {
                    let idx = self
                        .pending_questions
                        .iter()
                        .position(|q| {
                            self.active_session_id.as_deref() == Some(q.session_id.as_str())
                        })
                        .unwrap_or(0);
                    self.pending_questions[idx].custom_answer = val;
                }
                Task::none()
            }
            AppMsg::AnswerQuestion { request_id, answer } => {
                if let Some(engine) = &self.engine
                    && engine
                        .questions
                        .resolve(&request_id, serde_json::json!([[answer]]))
                {
                    self.pending_questions.retain(|q| q.id != request_id);
                }
                Task::none()
            }
            AppMsg::DismissError => {
                self.error_banner = None;
                Task::none()
            }
            AppMsg::Bus(event) => self.handle_bus_event(event),
            AppMsg::Noop => Task::none(),
        }
    }

    pub fn handle_bus_event(&mut self, event: BusEvent) -> Task<AppMsg> {
        let t_start = Instant::now();
        let mut snap = false;
        let mut is_delta = false;
        match event {
            BusEvent::SessionUpdated { info } => {
                if let Some(existing) = self.sessions.iter_mut().find(|s| s.id == info.id) {
                    *existing = *info;
                } else {
                    self.sessions.insert(0, *info);
                }
                self.sessions
                    .sort_by_key(|b| std::cmp::Reverse(b.time_updated));
            }
            BusEvent::SessionStatus { session_id, status }
                if self.active_session_id.as_deref() == Some(session_id.as_str()) =>
            {
                self.session_status = status;
            }
            BusEvent::SessionIdle { session_id }
                if self.active_session_id.as_deref() == Some(session_id.as_str())
                    && !self.active_runs.contains_key(&session_id) =>
            {
                self.session_status = SessionStatus::Idle;
            }
            BusEvent::SessionError { session_id, error }
                if self.active_session_id.as_deref() == Some(session_id.as_str()) =>
            {
                self.error_banner = Some(error);
                if !self.active_runs.contains_key(&session_id) {
                    self.session_status = SessionStatus::Idle;
                }
            }
            BusEvent::MessageUpdated { info } => {
                if info.role == MessageRole::User
                    && self
                        .pending_submit
                        .as_ref()
                        .is_some_and(|(psid, _)| psid == &info.session_id)
                {
                    self.pending_submit = None;
                    self.composer_content = text_editor::Content::new();
                }
                if self.active_session_id.as_deref() == Some(info.session_id.as_str()) {
                    if let Some(existing) = self.messages.iter_mut().find(|m| m.id == info.id) {
                        let preserved_parts = if info.parts.is_empty() && !existing.parts.is_empty()
                        {
                            Some(std::mem::take(&mut existing.parts))
                        } else {
                            None
                        };
                        *existing = *info;
                        if let Some(parts) = preserved_parts {
                            existing.parts = parts;
                        }
                    } else {
                        self.messages.push(*info);
                    }
                    snap = true;
                }
            }
            BusEvent::PartUpdated { part } => {
                let (sid, mid) = part_ids(&part);
                if self.active_session_id.as_deref() == Some(sid)
                    && let Some(msg) = self.messages.iter_mut().find(|m| m.id == mid)
                {
                    if matches!(*part, Part::Tool { ref state, .. } if state.status == ToolStateKind::Error)
                    {
                        self.expanded_tools.insert(part.id().to_string());
                    }
                    if let Some(existing) = msg.parts.iter_mut().find(|p| p.id() == part.id()) {
                        *existing = *part;
                    } else {
                        msg.parts.push(*part);
                    }
                    snap = true;
                }
            }
            BusEvent::PartDelta {
                session_id,
                message_id,
                part_id,
                field,
                delta,
            } => {
                is_delta = true;
                if self.active_session_id.as_deref() == Some(session_id.as_str())
                    && let Some(msg) = self.messages.iter_mut().find(|m| m.id == message_id)
                {
                    let mut updated = false;
                    for p in &mut msg.parts {
                        match p {
                            Part::Text { id, text, .. } if id == &part_id && field == "text" => {
                                text.push_str(&delta);
                                updated = true;
                            }
                            Part::Reasoning { id, text, .. }
                                if id == &part_id && field == "text" =>
                            {
                                text.push_str(&delta);
                                updated = true;
                            }
                            _ => {}
                        }
                    }
                    if !updated && field == "text" {
                        msg.parts.push(Part::Text {
                            id: part_id,
                            session_id,
                            message_id,
                            text: delta,
                            synthetic: false,
                            ignored: false,
                        });
                    }
                    snap = true;
                }
            }
            BusEvent::PermissionAsked {
                id,
                session_id,
                permission,
                patterns,
                metadata,
                always,
            } => {
                self.pending_permissions.push(PendingPermission {
                    id,
                    session_id,
                    permission,
                    patterns,
                    metadata,
                    always,
                });
                snap = true;
            }
            BusEvent::PermissionReplied { request_id, .. } => {
                self.pending_permissions.retain(|p| p.id != request_id);
            }
            BusEvent::QuestionAsked {
                id,
                session_id,
                questions,
            } => {
                self.pending_questions.push(PendingQuestion {
                    id,
                    session_id,
                    questions,
                    custom_answer: String::new(),
                });
                snap = true;
            }
            BusEvent::QuestionReplied { request_id, .. } => {
                self.pending_questions.retain(|q| q.id != request_id);
            }
            BusEvent::TodoUpdated { session_id, todos }
                if self.active_session_id.as_deref() == Some(session_id.as_str()) =>
            {
                self.todos = todos;
            }
            BusEvent::VcsBranchUpdated { branch } => {
                self.branch = branch;
            }
            _ => {}
        }

        self.last_bus_latency_us = Some(t_start.elapsed().as_micros() as u64);

        if snap && self.follow_bottom && self.screen == Screen::Agent {
            let now = Instant::now();
            let throttle_ok = !is_delta
                || self
                    .last_scroll_snap
                    .is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(60));
            if throttle_ok {
                self.last_scroll_snap = Some(now);
                return scrollable::snap_to(
                    self.feed_scroll_id.clone(),
                    scrollable::RelativeOffset::END,
                );
            }
        }
        Task::none()
    }

    fn refresh_models(&mut self, engine: &SessionEngine) {
        let mut models = vec!["default".to_string()];
        if let Some(m) = &engine.config.model
            && !models.contains(m)
        {
            models.push(m.clone());
        }
        for (pid, pcfg) in &engine.config.provider {
            for mid in pcfg.models.keys() {
                let candidate = format!("{pid}/{mid}");
                if !models.contains(&candidate) {
                    models.push(candidate);
                }
            }
        }
        if let Some(saved) = &self.persisted.selected_model
            && !models.contains(saved)
        {
            models.push(saved.clone());
        }
        self.available_models = models;
        if let Some(cfg_model) = &engine.config.model
            && self.persisted.selected_model.is_none()
        {
            self.selected_model = cfg_model.clone();
        }
    }

    fn refresh_sessions(&mut self, engine: &SessionEngine) {
        if let Ok(list) = engine.store.list_sessions(Some(&engine.project.id), 50) {
            self.sessions = list;
        }
    }

    fn reload_messages_from_store(&mut self, engine: &SessionEngine, session_id: &str) {
        if let Ok(msgs) = engine.store.load_messages(session_id) {
            self.messages = msgs;
        } else if let Ok(msgs) = engine.get_or_load_messages(session_id) {
            self.messages = msgs;
        }
        if let Ok(todos) = engine.store.list_todos(session_id) {
            self.todos = todos;
        }
    }

    fn load_session_into_view(&mut self, engine: &SessionEngine, session_id: &str) {
        self.reload_messages_from_store(engine, session_id);
        self.branch = detect_git_branch(&self.options.workspace_dir);

        if let Some(s) = self.sessions.iter().find(|s| s.id == session_id) {
            if let Some(m) = &s.model {
                let full = format!("{}/{}", m.provider_id, m.model_id);
                if !self.available_models.contains(&full) {
                    self.available_models.push(full.clone());
                }
                self.selected_model = full;
            } else {
                self.selected_model = self
                    .persisted
                    .selected_model
                    .clone()
                    .unwrap_or_else(|| "default".to_string());
            }

            if let Some(agent) = &s.agent {
                if !self.available_agents.contains(agent) {
                    self.available_agents.push(agent.clone());
                }
                self.selected_agent = agent.clone();
            }
        }
    }

    pub fn view(&self) -> Element<'_, AppMsg> {
        let p = self.palette();
        if let Some(err) = &self.init_error {
            return container(
                column![
                    text("HomeCode failed to initialize").size(20).color(p.red),
                    text(err).size(14).color(p.ink),
                ]
                .spacing(10),
            )
            .center(Length::Fill)
            .style(move |_| theme::plain_bg(p.app_bg))
            .into();
        }

        let topbar = self.view_topbar(p);
        let mut body = row![].spacing(12).height(Length::Fill).width(Length::Fill);

        if self.left_open {
            body = body.push(self.view_left_sidebar(p));
        }

        let center = match self.screen {
            Screen::NewSession => self.view_new_session(p),
            Screen::Dashboard => self.view_dashboard(p),
            Screen::Agent => self.view_agent(p),
            Screen::Library => self.view_library(p),
            Screen::Settings => self.view_settings(p),
        };
        body = body.push(
            container(center)
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| theme::surface(p.main_bg, p.border, 18.0)),
        );

        if self.right_open && self.screen == Screen::Agent {
            body = body.push(self.view_right_context(p));
        }

        let mut root = column![topbar, body]
            .spacing(0)
            .padding(Padding {
                top: 0.0,
                right: 14.0,
                bottom: 14.0,
                left: 14.0,
            })
            .height(Length::Fill)
            .width(Length::Fill);

        if self.screen != Screen::Agent
            && let Some(perm) = self.pending_permissions.first()
        {
            let sid = perm.session_id.clone();
            root = root.push(
                container(
                    row![
                        text(format!(
                            "Permission required in background session: {} ({})",
                            perm.permission,
                            perm.patterns.join(", ")
                        ))
                        .size(12.5)
                        .color(p.amber)
                        .width(Length::Fill),
                        button(text("Open Session →").size(12))
                            .padding([4, 10])
                            .on_press(AppMsg::SelectSession(sid))
                            .style(theme::primary_button(p)),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                )
                .padding([8, 14])
                .width(Length::Fill)
                .style(move |_| theme::surface(p.card_bg, p.amber, 10.0)),
            );
        }

        container(root)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| theme::plain_bg(p.app_bg))
            .into()
    }

    fn view_topbar(&self, p: Palette) -> Element<'_, AppMsg> {
        let brand = button(
            row![
                image(self.logo_handle.clone()).width(26).height(26),
                text("HomeCode").size(16).color(p.ink),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding([6, 8])
        .on_press(AppMsg::SwitchScreen(Screen::NewSession))
        .style(move |_, _| button::Style {
            background: None,
            text_color: p.ink,
            ..Default::default()
        });

        let sidebar_btn = button(text(if self.left_open { "<" } else { ">" }).size(14))
            .padding([6, 10])
            .on_press(AppMsg::ToggleLeftPanel)
            .style(theme::subtle_button(p));

        let search_area: Element<'_, AppMsg> = if self.search_open {
            row![
                text_input("Search sessions...", &self.search_query)
                    .on_input(AppMsg::SearchChanged)
                    .padding([6, 10])
                    .width(240)
                    .style(theme::search_input(p)),
                button(text("×").size(13))
                    .padding([6, 9])
                    .on_press(AppMsg::ToggleSearch)
                    .style(theme::subtle_button(p)),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into()
        } else {
            button(text("Search").size(13))
                .padding([6, 12])
                .on_press(AppMsg::ToggleSearch)
                .style(theme::subtle_button(p))
                .into()
        };

        let (hg_ok, hm_ok) = self
            .engine
            .as_ref()
            .map(|e| {
                (
                    e.companions.homegrep.is_available(),
                    e.companions.homemem.is_available(),
                )
            })
            .unwrap_or((false, false));

        let companions = row![
            status_chip(
                if hg_ok { "HomeGrep •" } else { "Exact Grep" },
                if hg_ok { p.green } else { p.muted },
                p,
            ),
            status_chip(
                if hm_ok { "HomeMem •" } else { "HomeMem off" },
                if hm_ok { p.green } else { p.muted },
                p,
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let theme_btn = button(
            text(match self.scheme {
                ColorScheme::Light => "Dark",
                ColorScheme::Dark => "Light",
            })
            .size(12.5),
        )
        .padding([6, 10])
        .on_press(AppMsg::ToggleTheme)
        .style(theme::subtle_button(p));

        let right_btn = button(
            text(if self.right_open {
                "Context >"
            } else {
                "< Context"
            })
            .size(12.5),
        )
        .padding([6, 10])
        .on_press(AppMsg::ToggleRightPanel)
        .style(theme::subtle_button(p));

        let new_btn = button(text("+ New Task").size(13))
            .padding([7, 13])
            .on_press(AppMsg::NewTask)
            .style(theme::primary_button(p));

        container(
            row![
                sidebar_btn,
                brand,
                search_area,
                horizontal_space(),
                companions,
                theme_btn,
                right_btn,
                new_btn,
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .height(60)
        .width(Length::Fill)
        .padding([8, 6])
        .into()
    }

    fn view_left_sidebar(&self, p: Palette) -> Element<'_, AppMsg> {
        let nav_items = column![
            nav_button(
                "New Task",
                self.screen == Screen::NewSession,
                Screen::NewSession,
                p
            ),
            nav_button(
                "Dashboard",
                self.screen == Screen::Dashboard,
                Screen::Dashboard,
                p
            ),
            nav_button("Agent", self.screen == Screen::Agent, Screen::Agent, p),
            nav_button(
                "Library",
                self.screen == Screen::Library,
                Screen::Library,
                p
            ),
            nav_button(
                "Settings",
                self.screen == Screen::Settings,
                Screen::Settings,
                p
            ),
        ]
        .spacing(4)
        .width(Length::Fill);

        let needle = self.search_query.trim().to_lowercase();
        let filtered: Vec<&Session> = self
            .sessions
            .iter()
            .filter(|s| {
                needle.is_empty()
                    || s.title.to_lowercase().contains(&needle)
                    || s.id.to_lowercase().contains(&needle)
            })
            .take(20)
            .collect();

        let mut sessions_col = column![].spacing(4).width(Length::Fill);
        if filtered.is_empty() {
            sessions_col = sessions_col.push(
                text(if self.engine.is_none() {
                    "Loading..."
                } else {
                    "No sessions yet"
                })
                .size(12.5)
                .color(p.muted),
            );
        } else {
            for s in filtered {
                let is_active = self.active_session_id.as_deref() == Some(s.id.as_str());
                let sid = s.id.clone();
                let title = if s.title.is_empty() {
                    "Untitled session".to_string()
                } else {
                    s.title.clone()
                };
                sessions_col = sessions_col.push(
                    row![
                        button(
                            column![
                                text(title)
                                    .size(13)
                                    .color(if is_active { p.ink } else { p.muted }),
                                text(format_ts_short(s.time_updated))
                                    .size(11)
                                    .color(p.muted),
                            ]
                            .spacing(2)
                            .width(Length::Fill),
                        )
                        .width(Length::Fill)
                        .padding([7, 10])
                        .on_press(AppMsg::SelectSession(sid.clone()))
                        .style(theme::pill_button(p, is_active)),
                        button(text("×").size(12).color(p.muted))
                            .padding([6, 8])
                            .on_press(AppMsg::DeleteSession(sid))
                            .style(theme::pill_button(p, false)),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                );
            }
        }

        let promo = container(
            column![
                text("• Build more tomorrow, today.")
                    .size(12.5)
                    .color(p.ink),
                text(format!(
                    "HomeCode v{} · {}",
                    env!("CARGO_PKG_VERSION"),
                    self.options
                        .workspace_dir
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "workspace".to_string())
                ))
                .size(11.5)
                .color(p.muted),
            ]
            .spacing(4),
        )
        .padding([12, 12])
        .width(Length::Fill)
        .style(move |_| theme::surface(p.soft, p.border, 12.0));

        container(
            column![
                nav_items,
                vertical_space().height(12),
                row![
                    text("RECENT TASKS").size(11).color(p.muted),
                    horizontal_space(),
                    text(self.sessions.len().to_string())
                        .size(11)
                        .color(p.muted),
                ]
                .width(Length::Fill),
                scrollable(sessions_col).height(Length::Fill),
                promo,
            ]
            .spacing(8)
            .width(Length::Fill)
            .height(Length::Fill),
        )
        .width(248)
        .height(Length::Fill)
        .padding([12, 12])
        .style(move |_| theme::surface(p.panel, p.border, 18.0))
        .into()
    }

    fn view_new_session(&self, p: Palette) -> Element<'_, AppMsg> {
        let header = column![
            image(self.logo_handle.clone()).width(48).height(48),
            text("What are we building today?").size(26).color(p.ink),
            text(format!(
                "Workspace: {}",
                self.options.workspace_dir.display()
            ))
            .size(13)
            .color(p.muted),
        ]
        .spacing(10)
        .align_x(Alignment::Center);

        let composer =
            self.view_composer_card(p, "Describe a coding task, refactor, or question...");

        let starters = row![
            starter_chip("Explain repository structure", p),
            starter_chip("Review git status & recent commits", p),
            starter_chip("Run checks & fix warnings", p),
        ]
        .spacing(8)
        .wrap();

        let mut content = column![header, composer, starters]
            .spacing(22)
            .max_width(760)
            .align_x(Alignment::Center);

        if let Some(err) = &self.error_banner {
            content = content.push(render_error_banner(err, p));
        }

        container(content).center(Length::Fill).padding(32).into()
    }

    fn view_dashboard(&self, p: Palette) -> Element<'_, AppMsg> {
        let project_name = self
            .options
            .workspace_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "HomeCode".to_string());

        let resume_card: Element<'_, AppMsg> = if let Some(latest) = self.sessions.first() {
            let sid = latest.id.clone();
            container(
                row![
                    column![
                        text("RESUME LATEST TASK").size(11).color(p.muted),
                        text(&latest.title).size(18).color(p.ink),
                        text(format!("Updated {}", format_ts_short(latest.time_updated)))
                            .size(12.5)
                            .color(p.muted),
                    ]
                    .spacing(4)
                    .width(Length::Fill),
                    button(text("Open Session →").size(13.5))
                        .padding([10, 16])
                        .on_press(AppMsg::SelectSession(sid))
                        .style(theme::primary_button(p)),
                ]
                .spacing(16)
                .align_y(Alignment::Center),
            )
            .padding(20)
            .width(Length::Fill)
            .style(move |_| theme::card_shadow(p.card_bg, p.border, 16.0))
            .into()
        } else {
            container(
                row![
                    column![
                        text("READY").size(11).color(p.muted),
                        text("Start your first session").size(18).color(p.ink),
                        text("Local-first AI engineering with native Rust speed")
                            .size(13)
                            .color(p.muted),
                    ]
                    .spacing(4)
                    .width(Length::Fill),
                    button(text("+ New Task").size(13.5))
                        .padding([10, 16])
                        .on_press(AppMsg::NewTask)
                        .style(theme::primary_button(p)),
                ]
                .spacing(16)
                .align_y(Alignment::Center),
            )
            .padding(20)
            .width(Length::Fill)
            .style(move |_| theme::card_shadow(p.card_bg, p.border, 16.0))
            .into()
        };

        let (hg, hm) = self
            .engine
            .as_ref()
            .map(|e| {
                (
                    e.companions.homegrep.is_available(),
                    e.companions.homemem.is_available(),
                )
            })
            .unwrap_or((false, false));

        let stats = row![
            stat_card(
                "Sessions",
                &self.sessions.len().to_string(),
                "Stored in SQLite",
                p
            ),
            stat_card(
                "Companions",
                &format!("{}/2", usize::from(hg) + usize::from(hm)),
                if hg && hm {
                    "HomeGrep + HomeMem"
                } else if hg {
                    "HomeGrep active"
                } else if hm {
                    "HomeMem active"
                } else {
                    "Built-in exact grep"
                },
                p,
            ),
            stat_card(
                "Workspace",
                &project_name,
                self.branch.as_deref().unwrap_or("no vcs branch"),
                p,
            ),
        ]
        .spacing(14)
        .width(Length::Fill);

        let mut recent_list = column![].spacing(8).width(Length::Fill);
        for s in self.sessions.iter().take(8) {
            let sid = s.id.clone();
            let tokens = s.tokens.input + s.tokens.output;
            recent_list = recent_list.push(
                button(
                    row![
                        column![
                            text(&s.title).size(14).color(p.ink),
                            text(format!(
                                "{} · {} tokens",
                                format_ts_short(s.time_updated),
                                tokens
                            ))
                            .size(12)
                            .color(p.muted),
                        ]
                        .spacing(3)
                        .width(Length::Fill),
                        text("Open →").size(12.5).color(p.blue),
                    ]
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([12, 14])
                .on_press(AppMsg::SelectSession(sid))
                .style(theme::subtle_button(p)),
            );
        }

        let mut dash_col = column![
            text("Dashboard").size(22).color(p.ink),
            resume_card,
            stats,
            text("Recent Sessions").size(16).color(p.ink),
            recent_list,
        ]
        .spacing(18)
        .padding(24)
        .width(Length::Fill);

        if let Some(err) = &self.error_banner {
            dash_col = dash_col.push(render_error_banner(err, p));
        }

        scrollable(dash_col).height(Length::Fill).into()
    }

    fn view_agent(&self, p: Palette) -> Element<'_, AppMsg> {
        let total_tokens: u64 = self
            .messages
            .iter()
            .map(|m| m.tokens.input + m.tokens.output + m.tokens.reasoning)
            .sum();

        let is_sending = self.is_sending();
        let is_cancelling = self.is_cancelling();
        let (status_label, status_color) = if is_cancelling {
            ("Cancelling...", p.amber)
        } else {
            match &self.session_status {
                SessionStatus::Busy => ("Streaming...", p.green),
                SessionStatus::Retry { attempt, .. } => {
                    if *attempt > 0 {
                        ("Retrying...", p.amber)
                    } else {
                        ("Working", p.amber)
                    }
                }
                SessionStatus::Idle => ("Ready", p.muted),
            }
        };

        let toolbar = container(
            row![
                row![
                    button(text("Messages").size(13))
                        .padding([6, 12])
                        .on_press(AppMsg::SwitchConversationTab(ConversationTab::Messages))
                        .style(theme::pill_button(
                            p,
                            self.conversation_tab == ConversationTab::Messages
                        )),
                    button(text("Edits").size(13))
                        .padding([6, 12])
                        .on_press(AppMsg::SwitchConversationTab(ConversationTab::Edits))
                        .style(theme::pill_button(
                            p,
                            self.conversation_tab == ConversationTab::Edits
                        )),
                ]
                .spacing(4),
                horizontal_space(),
                status_chip(status_label, status_color, p),
                text(format!("{total_tokens} tok"))
                    .size(12.5)
                    .color(p.muted),
                if is_sending {
                    Element::from(
                        button(text(if is_cancelling { "Stopping..." } else { "Stop" }).size(12.5))
                            .padding([6, 12])
                            .on_press(AppMsg::CancelRun)
                            .style(theme::action_chip(p.soft, p.red, p.red)),
                    )
                } else {
                    Element::from(horizontal_space().width(0))
                }
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding([12, 18])
        .width(Length::Fill);

        let files = self.file_changes();

        let main_feed: Element<'_, AppMsg> = match self.conversation_tab {
            ConversationTab::Messages => {
                let mut feed = column![]
                    .spacing(14)
                    .padding(Padding {
                        top: 8.0,
                        right: 22.0,
                        bottom: 18.0,
                        left: 22.0,
                    })
                    .width(Length::Fill);
                if self.messages.is_empty() {
                    feed = feed.push(
                        container(
                            column![
                                text("No messages in this session yet")
                                    .size(15)
                                    .color(p.ink),
                                text("Write a prompt below to get started.")
                                    .size(13)
                                    .color(p.muted),
                            ]
                            .spacing(4),
                        )
                        .padding(24)
                        .width(Length::Fill)
                        .style(move |_| theme::surface(p.soft, p.border, 12.0)),
                    );
                } else {
                    for msg in &self.messages {
                        feed = feed.push(self.view_message_card(msg, p));
                    }
                }
                scrollable(feed)
                    .id(self.feed_scroll_id.clone())
                    .on_scroll(|vp| AppMsg::FeedScrolled(vp.relative_offset().y))
                    .height(Length::Fill)
                    .width(Length::Fill)
                    .into()
            }
            ConversationTab::Edits => {
                let mut edit_col = column![
                    text("Files Changed").size(17).color(p.ink),
                    text(format!("{} files touched in this session", files.len()))
                        .size(13)
                        .color(p.muted),
                ]
                .spacing(10)
                .padding(22)
                .width(Length::Fill);

                for f in files {
                    let path_key = f.path.clone();
                    let show_diff = f.patch.is_some() && !self.collapsed_diffs.contains(&f.path);
                    let header = button(
                        row![
                            text(if f.patch.is_some() {
                                if show_diff { "v" } else { ">" }
                            } else {
                                "•"
                            })
                            .size(12)
                            .color(p.muted),
                            text(f.status).size(12).color(p.blue),
                            text(f.path).size(13).color(p.ink).width(Length::Fill),
                            text(format!("+{} -{}", f.additions, f.deletions))
                                .size(12.5)
                                .color(p.green),
                        ]
                        .spacing(10)
                        .align_y(Alignment::Center),
                    )
                    .padding([10, 14])
                    .width(Length::Fill)
                    .on_press(AppMsg::ToggleEditDiff(path_key))
                    .style(theme::subtle_button(p));

                    let mut card_col = column![header].spacing(6).width(Length::Fill);
                    if show_diff && let Some(patch_str) = &f.patch {
                        card_col = card_col.push(render_unified_diff(patch_str, p));
                    }

                    edit_col = edit_col.push(
                        container(card_col)
                            .padding(6)
                            .width(Length::Fill)
                            .style(move |_| theme::surface(p.card_bg, p.border, 10.0)),
                    );
                }
                scrollable(edit_col)
                    .height(Length::Fill)
                    .width(Length::Fill)
                    .into()
            }
        };

        let mut col = column![toolbar, main_feed]
            .spacing(0)
            .width(Length::Fill)
            .height(Length::Fill);

        if self.conversation_tab == ConversationTab::Messages
            && !self.follow_bottom
            && !self.messages.is_empty()
        {
            col = col.push(
                container(
                    row![
                        horizontal_space(),
                        button(text("↓ Jump to latest").size(12))
                            .padding([5, 12])
                            .on_press(AppMsg::JumpToLatest)
                            .style(theme::subtle_button(p)),
                    ]
                    .width(Length::Fill),
                )
                .padding([4, 18]),
            );
        }

        if let SessionStatus::Retry {
            attempt, message, ..
        } = &self.session_status
            && *attempt > 0
        {
            col = col.push(
                container(
                    container(
                        text(format!("Retry #{attempt}: {message}"))
                            .size(12.5)
                            .color(p.amber),
                    )
                    .padding([8, 16])
                    .width(Length::Fill)
                    .style(move |_| theme::surface(p.soft, p.amber, 10.0)),
                )
                .padding(Padding {
                    top: 0.0,
                    right: 18.0,
                    bottom: 8.0,
                    left: 18.0,
                })
                .width(Length::Fill),
            );
        }

        if let Some(err) = &self.error_banner {
            col = col.push(
                container(render_error_banner(err, p))
                    .padding(Padding {
                        top: 0.0,
                        right: 18.0,
                        bottom: 8.0,
                        left: 18.0,
                    })
                    .width(Length::Fill),
            );
        }

        if let Some(perm) = self
            .pending_permissions
            .iter()
            .find(|p| self.active_session_id.as_deref() == Some(p.session_id.as_str()))
        {
            let rid_once = perm.id.clone();
            let rid_always = perm.id.clone();
            let rid_reject = perm.id.clone();
            let mut perm_col = column![
                text(format!("Permission Required: {}", perm.permission))
                    .size(14)
                    .color(p.ink),
                text(perm.patterns.join(", ")).size(12.5).color(p.muted),
            ]
            .spacing(8);

            if let Some(cmd) = perm.metadata.get("command").and_then(Value::as_str) {
                perm_col = perm_col.push(
                    container(
                        text(format!("$ {cmd}"))
                            .size(12)
                            .font(Font {
                                family: Family::Monospace,
                                ..Font::DEFAULT
                            })
                            .color(p.ink),
                    )
                    .padding([6, 10])
                    .width(Length::Fill)
                    .style(move |_| theme::surface(p.code_bg, p.border, 8.0)),
                );
            } else if let Some(diff) = perm.metadata.get("diff").and_then(Value::as_str)
                && !diff.trim().is_empty()
            {
                let preview: String = diff.lines().take(16).collect::<Vec<_>>().join("\n");
                perm_col = perm_col.push(render_unified_diff(&preview, p));
            } else if let Some(reason) = perm.metadata.get("reason").and_then(Value::as_str) {
                perm_col = perm_col.push(text(reason).size(12).color(p.amber));
            }

            perm_col = perm_col.push(
                row![
                    button(text("Allow Once").size(12.5))
                        .padding([6, 12])
                        .on_press(AppMsg::ReplyPermission {
                            request_id: rid_once,
                            reply: "once",
                        })
                        .style(theme::primary_button(p)),
                    button(text("Always Allow").size(12.5))
                        .padding([6, 12])
                        .on_press(AppMsg::ReplyPermission {
                            request_id: rid_always,
                            reply: "always",
                        })
                        .style(theme::subtle_button(p)),
                    button(text("Reject").size(12.5))
                        .padding([6, 12])
                        .on_press(AppMsg::ReplyPermission {
                            request_id: rid_reject,
                            reply: "reject",
                        })
                        .style(theme::action_chip(p.soft, p.red, p.red)),
                ]
                .spacing(8),
            );

            col = col.push(
                container(
                    container(perm_col)
                        .padding(14)
                        .width(Length::Fill)
                        .style(move |_| theme::card_shadow(p.card_bg, p.amber, 12.0)),
                )
                .padding(Padding {
                    top: 0.0,
                    right: 18.0,
                    bottom: 8.0,
                    left: 18.0,
                })
                .width(Length::Fill),
            );
        }

        if let Some(q) = self
            .pending_questions
            .iter()
            .find(|q| self.active_session_id.as_deref() == Some(q.session_id.as_str()))
        {
            let rid = q.id.clone();
            let first_q = q.questions.as_array().and_then(|arr| arr.first());
            let qtext = first_q
                .and_then(|item| item.get("question").and_then(|v| v.as_str()))
                .unwrap_or("Input requested by agent");
            let answer = q.custom_answer.clone();
            let mut q_col = column![text(qtext).size(14).color(p.ink)].spacing(8);

            if let Some(options) = first_q
                .and_then(|item| item.get("options"))
                .and_then(Value::as_array)
                && !options.is_empty()
            {
                let mut opt_row = row![].spacing(8);
                for opt in options {
                    if let Some(label) = opt.get("label").and_then(Value::as_str) {
                        opt_row = opt_row.push(
                            button(text(label).size(12.5))
                                .padding([6, 12])
                                .on_press(AppMsg::AnswerQuestion {
                                    request_id: rid.clone(),
                                    answer: label.to_string(),
                                })
                                .style(theme::subtle_button(p)),
                        );
                    }
                }
                q_col = q_col.push(opt_row);
            }

            q_col = q_col.push(
                row![
                    text_input("Type answer...", &q.custom_answer)
                        .on_input(AppMsg::QuestionInputChanged)
                        .on_submit(AppMsg::AnswerQuestion {
                            request_id: rid.clone(),
                            answer: answer.clone(),
                        })
                        .padding([8, 10])
                        .width(Length::Fill)
                        .style(theme::search_input(p)),
                    button(text("Send Answer").size(12.5))
                        .padding([8, 12])
                        .on_press_maybe((!answer.trim().is_empty()).then_some(
                            AppMsg::AnswerQuestion {
                                request_id: rid,
                                answer,
                            }
                        ),)
                        .style(theme::primary_button(p)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );

            col = col.push(
                container(
                    container(q_col)
                        .padding(14)
                        .width(Length::Fill)
                        .style(move |_| theme::card_shadow(p.card_bg, p.blue, 12.0)),
                )
                .padding(Padding {
                    top: 0.0,
                    right: 18.0,
                    bottom: 8.0,
                    left: 18.0,
                })
                .width(Length::Fill),
            );
        }

        col.push(
            container(self.view_composer_card(p, "Ask a follow-up or instruct HomeCode..."))
                .padding(Padding {
                    top: 0.0,
                    right: 18.0,
                    bottom: 16.0,
                    left: 18.0,
                })
                .width(Length::Fill),
        )
        .into()
    }

    fn view_message_card<'a>(&'a self, msg: &'a IrMessage, p: Palette) -> Element<'a, AppMsg> {
        let mut inner = column![].spacing(8).width(Length::Fill);

        if msg.role == MessageRole::User {
            for part in &msg.parts {
                if let Part::Text { text: content, .. } = part {
                    inner = inner.push(text(content).size(14).color(p.ink));
                }
            }
            return container(column![text("You").size(11.5).color(p.muted), inner,].spacing(4))
                .padding([12, 16])
                .width(Length::Fill)
                .style(move |_| theme::surface(p.soft, p.border, 14.0))
                .into();
        }

        let agent_label = msg.agent.as_deref().unwrap_or("assistant");
        let model_label = msg
            .model
            .as_ref()
            .map(|m| format!("{}/{}", m.provider_id, m.model_id))
            .unwrap_or_default();

        inner = inner.push(
            row![
                text(agent_label).size(12).color(p.blue),
                text(model_label).size(11.5).color(p.muted),
            ]
            .spacing(8),
        );

        for part in &msg.parts {
            match part {
                Part::Reasoning {
                    id, text: thought, ..
                } => {
                    if thought.trim().is_empty() {
                        continue;
                    }
                    let expanded = !self.collapsed_reasoning.contains(id);
                    let pid = id.clone();
                    let header = button(
                        row![
                            text(if expanded { "v Thinking" } else { "> Thinking" })
                                .size(12)
                                .color(p.muted),
                            horizontal_space(),
                            text(format!("{} chars", thought.len()))
                                .size(11.5)
                                .color(p.muted),
                        ]
                        .width(Length::Fill),
                    )
                    .padding([6, 10])
                    .width(Length::Fill)
                    .on_press(AppMsg::ToggleReasoning(pid))
                    .style(theme::subtle_button(p));

                    let mut r_col = column![header].spacing(6).width(Length::Fill);
                    if expanded {
                        r_col = r_col.push(
                            container(text(thought).size(12.5).color(p.muted))
                                .padding([8, 12])
                                .width(Length::Fill)
                                .style(move |_| theme::surface(p.code_bg, p.border, 8.0)),
                        );
                    }
                    inner = inner.push(r_col);
                }
                Part::Text { text: content, .. } => {
                    if !content.is_empty() {
                        inner = inner.push(markdown::render_markdown(content, p));
                    }
                }
                Part::Tool {
                    id, tool, state, ..
                } => {
                    let expanded = self.expanded_tools.contains(id);
                    let tid = id.clone();
                    let status_color = match state.status {
                        ToolStateKind::Completed => p.green,
                        ToolStateKind::Error => p.red,
                        ToolStateKind::Running => p.amber,
                        ToolStateKind::Pending => p.muted,
                    };
                    let duration_lbl = match (state.time_start, state.time_end) {
                        (Some(s), Some(e)) if e >= s => {
                            format!("{:.2}s", (e - s) as f64 / 1000.0)
                        }
                        _ => String::new(),
                    };
                    let title = state.title.as_deref().unwrap_or(tool.as_str());
                    let summary = button(
                        row![
                            text(if expanded { "v" } else { ">" })
                                .size(12)
                                .color(p.muted),
                            text(tool).size(12).color(p.blue),
                            text(title).size(12.5).color(p.ink).width(Length::Fill),
                            text(duration_lbl).size(11).color(p.muted),
                            text(format!("{:?}", state.status))
                                .size(11.5)
                                .color(status_color),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .padding([8, 12])
                    .width(Length::Fill)
                    .on_press(AppMsg::ToggleTool(tid))
                    .style(theme::subtle_button(p));

                    let mut t_col = column![summary].spacing(6).width(Length::Fill);
                    if !expanded
                        && state.status == ToolStateKind::Error
                        && let Some(err) = &state.error
                    {
                        t_col = t_col.push(text(err).size(12).color(p.red));
                    }
                    if expanded {
                        let input_str = serde_json::to_string_pretty(&state.input)
                            .unwrap_or_else(|_| state.input.to_string());
                        let out_str = state
                            .output
                            .as_deref()
                            .or(state.error.as_deref())
                            .unwrap_or("");
                        let preview: String = out_str.chars().take(1600).collect();
                        let mut detail_col = column![
                            text("INPUT").size(10.5).color(p.muted),
                            text(input_str)
                                .size(12)
                                .font(Font {
                                    family: Family::Monospace,
                                    ..Font::DEFAULT
                                })
                                .color(p.ink),
                            text(if state.status == ToolStateKind::Error {
                                "ERROR"
                            } else {
                                "OUTPUT"
                            })
                            .size(10.5)
                            .color(
                                if state.status == ToolStateKind::Error {
                                    p.red
                                } else {
                                    p.muted
                                }
                            ),
                            text(preview)
                                .size(12)
                                .color(if state.status == ToolStateKind::Error {
                                    p.red
                                } else {
                                    p.ink
                                }),
                        ]
                        .spacing(6);

                        if let Some(diff) = state.metadata.get("diff").and_then(Value::as_str)
                            && !diff.trim().is_empty()
                        {
                            detail_col = detail_col.push(text("DIFF").size(10.5).color(p.muted));
                            detail_col = detail_col.push(render_unified_diff(diff, p));
                        }

                        t_col = t_col.push(
                            container(detail_col)
                                .padding(10)
                                .width(Length::Fill)
                                .style(move |_| theme::surface(p.code_bg, p.border, 8.0)),
                        );
                    }
                    inner = inner.push(t_col);
                }
                Part::Patch { files, .. } => {
                    if !files.is_empty() {
                        inner = inner.push(
                            text(format!("Patch applied: {}", files.join(", ")))
                                .size(12)
                                .color(p.green),
                        );
                    }
                }
                Part::Subtask {
                    agent, description, ..
                } => {
                    inner = inner.push(
                        container(
                            text(format!("Subtask @{agent}: {description}"))
                                .size(12)
                                .color(p.blue),
                        )
                        .padding([6, 10])
                        .width(Length::Fill)
                        .style(move |_| theme::surface(p.soft, p.border, 8.0)),
                    );
                }
                Part::Compaction { auto, .. } => {
                    inner = inner.push(
                        text(if *auto {
                            "— Auto context compaction —"
                        } else {
                            "— Context compacted —"
                        })
                        .size(11.5)
                        .color(p.muted),
                    );
                }
                Part::File { filename, mime, .. } => {
                    let name = filename.as_deref().unwrap_or("attachment");
                    inner = inner.push(
                        text(format!("Attachment: {name} ({mime})"))
                            .size(12)
                            .color(p.muted),
                    );
                }
                Part::StepFinish { .. } | Part::StepStart { .. } => {}
            }
        }

        if let Some(err) = &msg.error {
            inner = inner.push(text(err).size(13).color(p.red));
        }

        container(inner)
            .padding([14, 16])
            .width(Length::Fill)
            .style(move |_| theme::surface(p.card_bg, p.border, 14.0))
            .into()
    }

    fn view_composer_card<'a>(&'a self, p: Palette, placeholder: &'a str) -> Element<'a, AppMsg> {
        let line_count = self.composer_content.line_count().clamp(2, 7);
        let editor_height = (line_count as f32 * 20.0 + 18.0).clamp(56.0, 162.0);
        let editor = text_editor(&self.composer_content)
            .placeholder(placeholder)
            .on_action(AppMsg::ComposerAction)
            .key_binding(|key_press| {
                if key_press.status != text_editor::Status::Focused {
                    return None;
                }
                if matches!(
                    key_press.key.as_ref(),
                    keyboard::Key::Named(keyboard::key::Named::Enter)
                ) && (key_press.modifiers.control() || key_press.modifiers.command())
                {
                    return Some(text_editor::Binding::Custom(AppMsg::SubmitPrompt));
                }
                text_editor::Binding::from_key_press(key_press)
            })
            .padding([10, 12])
            .size(14)
            .wrapping(Wrapping::WordOrGlyph)
            .height(Length::Fixed(editor_height))
            .style(theme::composer_editor(p));

        let agent_picker = pick_list(
            self.available_agents.as_slice(),
            Some(&self.selected_agent),
            AppMsg::SelectAgent,
        )
        .text_size(12.5)
        .padding([6, 10]);

        let model_picker = pick_list(
            self.available_models.as_slice(),
            Some(&self.selected_model),
            AppMsg::SelectModel,
        )
        .text_size(12.5)
        .padding([6, 10]);

        let can_send = self.can_submit_prompt();
        let send_btn = button(text("Send ↑").size(13))
            .padding([8, 16])
            .on_press_maybe(can_send.then_some(AppMsg::SubmitPrompt))
            .style(theme::primary_button(p));

        let mut controls = row![
            row![text("Agent:").size(12).color(p.muted), agent_picker]
                .spacing(6)
                .align_y(Alignment::Center),
            row![text("Model:").size(12).color(p.muted), model_picker]
                .spacing(6)
                .align_y(Alignment::Center),
            text("Enter: newline · Ctrl+Enter: send")
                .size(11)
                .color(p.muted),
        ]
        .spacing(8);

        if self.is_cancelling() {
            controls = controls.push(
                button(text("Cancelling...").size(13))
                    .padding([8, 14])
                    .on_press(AppMsg::CancelRun)
                    .style(theme::action_chip(p.soft, p.amber, p.amber)),
            );
        } else if self.is_sending() {
            controls = controls.push(
                button(text("Stop").size(13))
                    .padding([8, 14])
                    .on_press(AppMsg::CancelRun)
                    .style(theme::action_chip(p.soft, p.red, p.red)),
            );
        }

        let footer = row![container(controls.wrap()).width(Length::Fill), send_btn]
            .spacing(10)
            .align_y(Alignment::Center);

        container(column![editor, footer].spacing(10))
            .padding(14)
            .width(Length::Fill)
            .style(move |_| theme::card_shadow(p.card_bg, p.border, 16.0))
            .into()
    }

    fn view_right_context(&self, p: Palette) -> Element<'_, AppMsg> {
        let active = self
            .active_session_id
            .as_deref()
            .and_then(|id| self.sessions.iter().find(|s| s.id == id));

        let project_name = self
            .options
            .workspace_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "HomeCode".to_string());
        let task_title = active
            .map(|s| s.title.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("New Task");
        let created = active
            .map(|s| format_ts_short(s.time_created))
            .unwrap_or_else(|| "Now".to_string());
        let elapsed_lbl = format_elapsed(active, &self.messages);
        let status_str = if self.is_cancelling() {
            "Cancelling"
        } else if self.is_sending() {
            "Running"
        } else {
            "Idle"
        };

        let done_todos = self
            .todos
            .iter()
            .filter(|t| t.status == TodoStatus::Completed)
            .count();
        let mut todo_col = column![].spacing(6).width(Length::Fill);
        if self.todos.is_empty() {
            todo_col = todo_col.push(text("No active TODO items").size(12).color(p.muted));
        } else {
            for t in &self.todos {
                let (mark, col) = match t.status {
                    TodoStatus::Completed => ("[x]", p.green),
                    TodoStatus::InProgress => ("[•]", p.blue),
                    TodoStatus::Pending => ("[ ]", p.muted),
                    TodoStatus::Cancelled => ("[-]", p.red),
                };
                todo_col = todo_col.push(
                    row![
                        text(mark).size(12).color(col),
                        text(&t.content).size(12.5).color(p.ink),
                    ]
                    .spacing(6),
                );
            }
        }

        let files = self.file_changes();
        let modified_cnt = files.iter().filter(|f| f.status == "M").count();
        let added_cnt = files.iter().filter(|f| f.status == "A").count();
        let deleted_cnt = files.iter().filter(|f| f.status == "D").count();

        let mut file_col = column![].spacing(4).width(Length::Fill);
        for f in files.iter().take(12) {
            file_col = file_col.push(
                row![
                    text(f.status.clone()).size(11.5).color(p.blue),
                    text(f.path.clone())
                        .size(12)
                        .color(p.ink)
                        .width(Length::Fill),
                ]
                .spacing(6),
            );
        }

        let latest_tokens = self
            .messages
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::Assistant)
            .map(|m| m.tokens.input + m.tokens.output)
            .unwrap_or(0);
        let max_ctx: u64 = 128_000;
        let pct = ((latest_tokens as f32 / max_ctx as f32) * 100.0).min(100.0);
        let work_dir_str = self.options.workspace_dir.display().to_string();

        let content = column![
            row![
                text("Task Context").size(16).color(p.ink),
                horizontal_space(),
                button(text("×").size(12))
                    .padding([4, 7])
                    .on_press(AppMsg::ToggleRightPanel)
                    .style(theme::subtle_button(p)),
            ]
            .align_y(Alignment::Center),
            meta_row("Project", &project_name, p),
            meta_row("Task", task_title, p),
            meta_row("Created", &created, p),
            meta_row("Elapsed", &elapsed_lbl, p),
            meta_row("Status", status_str, p),
            meta_row("Branch", self.branch.as_deref().unwrap_or("-"), p),
            meta_row("Work Dir", &work_dir_str, p),
            container(
                column![
                    text("MODEL & AGENT").size(11).color(p.muted),
                    text(&self.selected_model).size(13).color(p.ink),
                    text(format!("Agent: {}", self.selected_agent))
                        .size(12)
                        .color(p.muted),
                ]
                .spacing(4),
            )
            .padding(10)
            .width(Length::Fill)
            .style(move |_| theme::surface(p.soft, p.border, 10.0)),
            row![
                text("RUN TODO").size(11).color(p.muted),
                horizontal_space(),
                text(format!("{done_todos} / {}", self.todos.len()))
                    .size(11)
                    .color(p.muted),
            ],
            todo_col,
            row![
                text("FILES CHANGED").size(11).color(p.muted),
                horizontal_space(),
                text(files.len().to_string()).size(11).color(p.muted),
            ],
            text(format!(
                "{modified_cnt} modified · {added_cnt} created · {deleted_cnt} deleted"
            ))
            .size(11.5)
            .color(p.muted),
            file_col,
            vertical_space().height(12),
            row![
                text("CONTEXT USAGE").size(11).color(p.muted),
                horizontal_space(),
                text(format!("{:.0}%", pct)).size(11.5).color(p.ink),
            ],
            progress_bar(0.0..=100.0, pct).height(6),
            row![
                text(format!("{latest_tokens} tokens"))
                    .size(11)
                    .color(p.muted),
                horizontal_space(),
                text("128k max").size(11).color(p.muted),
            ],
        ]
        .spacing(10)
        .width(Length::Fill);

        container(scrollable(content).height(Length::Fill))
            .width(300)
            .height(Length::Fill)
            .padding(14)
            .style(move |_| theme::surface(p.panel, p.border, 18.0))
            .into()
    }

    fn view_library(&self, p: Palette) -> Element<'_, AppMsg> {
        let mut col = column![
            text("Library & Capabilities").size(22).color(p.ink),
            text("Agents, Skills, Native Tools, and Detected Companions")
                .size(13)
                .color(p.muted),
        ]
        .spacing(14)
        .padding(24)
        .width(Length::Fill);

        if let Some(engine) = &self.engine {
            let tools = engine.tools.all();
            col = col.push(
                container(
                    column![
                        text(format!("Native Tools ({})", tools.len()))
                            .size(15)
                            .color(p.ink),
                        text(tools.iter().map(|t| t.id()).collect::<Vec<_>>().join(" · "))
                            .size(13)
                            .color(p.muted),
                    ]
                    .spacing(6),
                )
                .padding(16)
                .width(Length::Fill)
                .style(move |_| theme::surface(p.card_bg, p.border, 12.0)),
            );

            let skills = engine.skills.list();
            col = col.push(
                container(
                    column![
                        text(format!("Loaded Skills ({})", skills.len()))
                            .size(15)
                            .color(p.ink),
                        text(if skills.is_empty() {
                            "No workspace skills found".to_string()
                        } else {
                            skills
                                .iter()
                                .map(|s| s.name.as_str())
                                .collect::<Vec<_>>()
                                .join(" · ")
                        })
                        .size(13)
                        .color(p.muted),
                    ]
                    .spacing(6),
                )
                .padding(16)
                .width(Length::Fill)
                .style(move |_| theme::surface(p.card_bg, p.border, 12.0)),
            );

            let commands = engine.commands.list();
            col = col.push(
                container(
                    column![
                        text(format!("Slash Commands ({})", commands.len()))
                            .size(15)
                            .color(p.ink),
                        text(if commands.is_empty() {
                            "Built-in engine ready".to_string()
                        } else {
                            commands
                                .iter()
                                .map(|c| format!("/{}", c.name))
                                .collect::<Vec<_>>()
                                .join(" · ")
                        })
                        .size(13)
                        .color(p.muted),
                    ]
                    .spacing(6),
                )
                .padding(16)
                .width(Length::Fill)
                .style(move |_| theme::surface(p.card_bg, p.border, 12.0)),
            );
        }

        scrollable(col).height(Length::Fill).into()
    }

    fn view_settings(&self, p: Palette) -> Element<'_, AppMsg> {
        let theme_label = match self.scheme {
            ColorScheme::Light => "Light (Switch to Dark)",
            ColorScheme::Dark => "Dark (Switch to Light)",
        };

        let mut providers_col = column![].spacing(6);
        if let Some(engine) = &self.engine {
            for (pid, pcfg) in &engine.config.provider {
                providers_col = providers_col.push(
                    row![
                        text(pid).size(13.5).color(p.ink).width(140),
                        text(pcfg.base_url.as_deref().unwrap_or("(default endpoint)"))
                            .size(13)
                            .color(p.muted),
                    ]
                    .spacing(12),
                );
            }
        }

        scrollable(
            column![
                text("Settings").size(22).color(p.ink),
                container(
                    row![
                        column![
                            text("Color Theme").size(15).color(p.ink),
                            text("Matches HomeCode Light & Dark palettes")
                                .size(12.5)
                                .color(p.muted),
                        ]
                        .spacing(3)
                        .width(Length::Fill),
                        button(text(theme_label).size(13))
                            .padding([8, 14])
                            .on_press(AppMsg::ToggleTheme)
                            .style(theme::primary_button(p)),
                    ]
                    .align_y(Alignment::Center),
                )
                .padding(16)
                .width(Length::Fill)
                .style(move |_| theme::surface(p.card_bg, p.border, 12.0)),
                container(
                    column![
                        row![
                            text("Configured Providers & Local Models")
                                .size(15)
                                .color(p.ink)
                                .width(Length::Fill),
                            button(
                                text(if self.discovering_models {
                                    "Probing..."
                                } else {
                                    "Refresh Models"
                                })
                                .size(12.5),
                            )
                            .padding([6, 12])
                            .on_press(AppMsg::RefreshModels)
                            .style(theme::subtle_button(p)),
                        ]
                        .align_y(Alignment::Center),
                        text(format!(
                            "Active model: {} ({} available)",
                            self.selected_model,
                            self.available_models.len()
                        ))
                        .size(12.5)
                        .color(p.muted),
                        providers_col,
                    ]
                    .spacing(10),
                )
                .padding(16)
                .width(Length::Fill)
                .style(move |_| theme::surface(p.card_bg, p.border, 12.0)),
            ]
            .spacing(16)
            .padding(24)
            .width(Length::Fill),
        )
        .height(Length::Fill)
        .into()
    }
}

fn nav_button<'a>(label: &'a str, active: bool, target: Screen, p: Palette) -> Element<'a, AppMsg> {
    button(text(label).size(13.5))
        .width(Length::Fill)
        .padding([9, 12])
        .on_press(AppMsg::SwitchScreen(target))
        .style(theme::pill_button(p, active))
        .into()
}

fn status_chip<'a>(label: &'a str, color: iced::Color, p: Palette) -> Element<'a, AppMsg> {
    container(text(label).size(11.5).color(color))
        .padding([4, 9])
        .style(move |_| theme::surface(p.soft, p.border, 999.0))
        .into()
}

fn starter_chip<'a>(prompt: &'a str, p: Palette) -> Element<'a, AppMsg> {
    button(text(prompt).size(12.5))
        .padding([8, 12])
        .on_press(AppMsg::UseStarterPrompt(prompt.to_string()))
        .style(theme::subtle_button(p))
        .into()
}

fn stat_card<'a>(title: &'a str, value: &str, subtitle: &str, p: Palette) -> Element<'a, AppMsg> {
    container(
        column![
            text(title).size(12).color(p.muted),
            text(value.to_string()).size(22).color(p.ink),
            text(subtitle.to_string()).size(12).color(p.muted),
        ]
        .spacing(4),
    )
    .padding(16)
    .width(Length::Fill)
    .style(move |_| theme::surface(p.card_bg, p.border, 14.0))
    .into()
}

fn meta_row<'a>(label: &'a str, value: &str, p: Palette) -> Element<'a, AppMsg> {
    row![
        text(label).size(12).color(p.muted).width(84),
        text(value.to_string()).size(12).color(p.ink),
    ]
    .spacing(8)
    .into()
}

fn part_ids(part: &Part) -> (&str, &str) {
    match part {
        Part::Text {
            session_id,
            message_id,
            ..
        }
        | Part::Reasoning {
            session_id,
            message_id,
            ..
        }
        | Part::Tool {
            session_id,
            message_id,
            ..
        }
        | Part::File {
            session_id,
            message_id,
            ..
        }
        | Part::Compaction {
            session_id,
            message_id,
            ..
        }
        | Part::Patch {
            session_id,
            message_id,
            ..
        }
        | Part::StepStart {
            session_id,
            message_id,
            ..
        }
        | Part::StepFinish {
            session_id,
            message_id,
            ..
        }
        | Part::Subtask {
            session_id,
            message_id,
            ..
        } => (session_id.as_str(), message_id.as_str()),
    }
}

fn render_error_banner<'a>(err: &str, p: Palette) -> Element<'a, AppMsg> {
    container(
        row![
            text(err.to_string())
                .size(12.5)
                .color(p.red)
                .width(Length::Fill),
            button(text("Dismiss").size(12))
                .padding([4, 8])
                .on_press(AppMsg::DismissError)
                .style(theme::subtle_button(p)),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .padding([8, 16])
    .width(Length::Fill)
    .style(move |_| theme::surface(p.soft, p.red, 10.0))
    .into()
}

fn render_unified_diff<'a>(diff: &str, p: Palette) -> Element<'a, AppMsg> {
    let mono = Font {
        family: Family::Monospace,
        ..Font::DEFAULT
    };
    let mut col = column![].spacing(2).width(Length::Fill);
    for (count, line) in diff.lines().enumerate() {
        if count >= 400 {
            col = col.push(
                text("... diff truncated at 400 lines ...")
                    .size(11)
                    .color(p.muted),
            );
            break;
        }
        let color = if line.starts_with('+') && !line.starts_with("+++") {
            p.green
        } else if line.starts_with('-') && !line.starts_with("---") {
            p.red
        } else if line.starts_with("@@") {
            p.blue
        } else {
            p.muted
        };
        col = col.push(
            text(line.to_string())
                .size(11.5)
                .font(mono)
                .wrapping(Wrapping::WordOrGlyph)
                .color(color),
        );
    }
    container(col)
        .padding([8, 12])
        .width(Length::Fill)
        .style(move |_| theme::surface(p.code_bg, p.border, 8.0))
        .into()
}

fn format_elapsed(session: Option<&Session>, messages: &[IrMessage]) -> String {
    let start = messages
        .first()
        .map(|m| m.time_created)
        .or_else(|| session.map(|s| s.time_created));
    let end = messages.iter().rev().find_map(|m| m.time_completed);
    match (start, end) {
        (Some(s), Some(e)) if e >= s => {
            let secs = (e - s) as f64 / 1000.0;
            if secs < 60.0 {
                format!("{secs:.1}s")
            } else {
                format!("{:.1}m", secs / 60.0)
            }
        }
        _ => "-".to_string(),
    }
}

fn format_ts_short(ms: i64) -> String {
    match Local.timestamp_millis_opt(ms).single() {
        Some(dt) => {
            let now: DateTime<Local> = Local::now();
            if dt.date_naive() == now.date_naive() {
                dt.format("%H:%M").to_string()
            } else {
                dt.format("%b %d").to_string()
            }
        }
        None => "-".to_string(),
    }
}

fn detect_git_branch(dir: &std::path::Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}
