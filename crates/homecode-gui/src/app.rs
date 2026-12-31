use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, TimeZone};
use futures::stream;
use homecode_core::agent::parse_model_ref;
use homecode_core::bus::BusEvent;
use homecode_core::ir::{
    Message as IrMessage, MessageRole, Part, Session, SessionStatus, TodoItem, ToolStateKind, Usage,
};
use homecode_core::model_profile;
use homecode_core::paths::AppPaths;
use homecode_core::permission::Reply;
use homecode_mobile::qr::QrCode;
use homecode_mobile::{
    ConnectStatusDto, MobileController, MobileSettings, PairedDeviceDto, PairingBundle, RelayConfig,
};
use homecode_session::SessionEngine;
use iced::font::Family;
use iced::keyboard;
use iced::widget::image::Handle as ImageHandle;
use iced::widget::{scrollable, text_editor};
use iced::{Element, Font, Size, Subscription, Task, Theme, window};
use serde_json::Value;

use crate::state::{
    FileChangeSummary, PersistedGuiState, collect_file_changes, discover_local_models,
};
use crate::theme::{ColorScheme, Palette};
use crate::views;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Mobile,
    Providers,
    Appearance,
}

#[derive(Debug, Clone, Copy)]
pub enum MobileField {
    BindAddr,
    ServerName,
    RelayControl,
    RelayPublic,
    RelayNode,
    RelayToken,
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
    pub tab: usize,
    pub answers: Vec<Vec<String>>,
    pub custom: Vec<String>,
    pub custom_on: Vec<bool>,
    pub editing: bool,
    pub focus: usize,
}

impl PendingQuestion {
    fn new(id: String, session_id: String, questions: Value) -> Self {
        let count = questions
            .as_array()
            .map(Vec::len)
            .unwrap_or_default()
            .max(1);
        Self {
            id,
            session_id,
            questions,
            custom_answer: String::new(),
            tab: 0,
            answers: vec![Vec::new(); count],
            custom: vec![String::new(); count],
            custom_on: vec![false; count],
            editing: false,
            focus: 0,
        }
    }

    pub fn parsed(&self) -> Vec<QuestionView> {
        parse_questions(&self.questions)
    }

    pub fn current_tab(&self) -> usize {
        self.tab.min(self.answers.len().saturating_sub(1))
    }

    pub fn answer_for(&self, index: usize) -> &[String] {
        self.answers
            .get(index)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn custom_value(&self, index: usize) -> &str {
        self.custom.get(index).map(String::as_str).unwrap_or("")
    }

    pub fn custom_enabled(&self, index: usize) -> bool {
        self.custom_on.get(index).copied().unwrap_or(false)
    }

    pub fn answered(&self, index: usize) -> bool {
        !self.answer_for(index).is_empty()
            || (self.custom_enabled(index) && !self.custom_value(index).trim().is_empty())
    }

    pub fn answers_json(&self, defs: &[QuestionView]) -> Value {
        Value::Array(
            defs.iter()
                .enumerate()
                .map(|(index, _)| {
                    Value::Array(
                        self.answer_for(index)
                            .iter()
                            .cloned()
                            .map(Value::String)
                            .collect(),
                    )
                })
                .collect(),
        )
    }
}

#[derive(Debug, Clone)]
pub struct QuestionOptionView {
    pub label: String,
    pub description: String,
    pub recommended: bool,
}

#[derive(Debug, Clone)]
pub struct QuestionView {
    pub question: String,
    pub header: String,
    pub context: String,
    pub options: Vec<QuestionOptionView>,
    pub multiple: bool,
    pub allow_custom: bool,
}

fn parse_questions(value: &Value) -> Vec<QuestionView> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            let options = item
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|opt| {
                    let label = opt.get("label").and_then(Value::as_str)?.to_string();
                    Some(QuestionOptionView {
                        label,
                        description: opt
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        recommended: opt
                            .get("recommended")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                })
                .collect();
            QuestionView {
                question: item
                    .get("question")
                    .and_then(Value::as_str)
                    .unwrap_or("Input requested by agent")
                    .to_string(),
                header: item
                    .get("header")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                context: item
                    .get("context")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                options,
                multiple: item
                    .get("multiple")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                allow_custom: item.get("custom").and_then(Value::as_bool).unwrap_or(true),
            }
        })
        .collect()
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
    SetScheme(ColorScheme),
    SystemThemeChecked(bool),
    ToggleSearch,
    CloseSearch,
    SearchChanged(String),
    SearchSubmitted,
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
    QuestionTabChanged {
        request_id: String,
        tab: usize,
    },
    QuestionSelectOption {
        request_id: String,
        question_index: usize,
        label: String,
    },
    QuestionCustomToggled {
        request_id: String,
        question_index: usize,
    },
    QuestionCustomChanged {
        request_id: String,
        question_index: usize,
        value: String,
    },
    QuestionSubmit {
        request_id: String,
    },
    QuestionReject {
        request_id: String,
    },
    OpenSettings(SettingsTab),
    CloseSettings,
    SetSettingsTab(SettingsTab),
    ToggleNewLayout,
    ToggleAutoSave,
    ToggleTaskProgress,
    ToggleReasoningSummaries,
    ToggleCheckUpdates,
    SetUiFont(String),
    SetCodeFont(String),
    Tick,
    Escape,
    WindowResized(window::Id, Size),
    DragWindow,
    ResizeWindow(window::Direction),
    MinimizeWindow,
    ToggleMaximizeWindow,
    CloseWindow,
    DismissError,
    MobileSynced(Result<(ConnectStatusDto, Vec<PairedDeviceDto>), String>),
    MobileToggle(bool),
    MobileInput(MobileField, String),
    MobileSaveConfig,
    MobileGeneratePairing,
    MobilePairingReady(Result<PairingBundle, String>),
    MobileRevoke(String),
    MobileErrorDismiss,
    WindowCloseRequested(window::Id),
    WindowActivate,
    Noop,
}

#[derive(Debug, Clone)]
pub struct ContextUsage {
    pub tokens: u64,
    pub limit: u64,
    pub percent: f32,
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost: f64,
    pub model_id: String,
    pub provider_id: String,
    pub model_label: String,
    pub provider_label: String,
}

pub struct GuiState {
    pub(crate) options: LaunchOptions,
    pub(crate) paths: AppPaths,
    pub(crate) persisted: PersistedGuiState,
    pub(crate) engine: Option<Arc<SessionEngine>>,
    pub(crate) init_error: Option<String>,
    pub(crate) screen: Screen,
    pub(crate) scheme: ColorScheme,
    pub(crate) system_dark: bool,
    pub(crate) last_theme_poll: Instant,
    pub(crate) left_open: bool,
    pub(crate) right_open: bool,
    pub(crate) search_open: bool,
    pub(crate) search_query: String,
    pub(crate) settings_open: bool,
    pub(crate) settings_tab: SettingsTab,
    pub(crate) conversation_tab: ConversationTab,

    pub(crate) sessions: Vec<Session>,
    pub(crate) active_session_id: Option<String>,
    pub(crate) messages: Vec<IrMessage>,
    pub(crate) todos: Vec<TodoItem>,
    pub(crate) session_status: SessionStatus,
    pub(crate) branch: Option<String>,

    pub(crate) composer_content: text_editor::Content,
    pub(crate) pending_submit: Option<(String, u64)>,
    pub(crate) next_run_id: u64,
    pub(crate) active_runs: HashMap<String, u64>,
    pub(crate) cancelling_runs: HashSet<String>,
    pub(crate) selected_agent: String,
    pub(crate) available_agents: Vec<String>,
    pub(crate) selected_model: String,
    pub(crate) available_models: Vec<String>,
    pub(crate) discovering_models: bool,

    pub(crate) collapsed_reasoning: HashSet<String>,
    pub(crate) expanded_tools: HashSet<String>,
    pub(crate) collapsed_diffs: HashSet<String>,
    pub(crate) pending_permissions: Vec<PendingPermission>,
    pub(crate) pending_questions: Vec<PendingQuestion>,
    pub(crate) error_banner: Option<String>,

    pub(crate) follow_bottom: bool,
    pub(crate) last_scroll_snap: Option<Instant>,
    pub(crate) last_bus_latency_us: Option<u64>,
    pub(crate) scrollbar_visible_until: Option<Instant>,
    pub(crate) now_ms: i64,
    pub(crate) now_instant: Instant,

    pub(crate) window_id: Option<window::Id>,
    pub(crate) window_width: f32,
    pub(crate) window_height: f32,
    pub(crate) window_maximized: bool,

    pub(crate) feed_scroll_id: iced::widget::Id,

    pub(crate) mobile: Option<Arc<MobileController>>,
    pub(crate) mobile_status: Option<ConnectStatusDto>,
    pub(crate) mobile_devices: Vec<PairedDeviceDto>,
    pub(crate) mobile_pairing: Option<PairingBundle>,
    pub(crate) mobile_qr: Option<ImageHandle>,
    pub(crate) mobile_error: Option<String>,
    pub(crate) mobile_busy: bool,
    pub(crate) mobile_last_poll: Instant,
    pub(crate) mobile_bind_addr: String,
    pub(crate) mobile_server_name: String,
    pub(crate) mobile_relay_control: String,
    pub(crate) mobile_relay_public: String,
    pub(crate) mobile_relay_node: String,
    pub(crate) mobile_relay_token: String,
    pub(crate) last_activation_gen: u64,
}

#[derive(Clone)]
struct BusSubscriptionData {
    id: usize,
    bus: homecode_core::bus::Bus,
}

impl std::hash::Hash for BusSubscriptionData {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

fn engine_bus_stream(source: &BusSubscriptionData) -> futures::stream::BoxStream<'static, AppMsg> {
    use futures::StreamExt;
    stream::unfold(source.bus.subscribe(), |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(ev) => return Some((AppMsg::Bus(ev), rx)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
    .boxed()
}

static ACTIVATION_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn instance_socket_path(paths: &AppPaths) -> PathBuf {
    paths.state.join("gui-instance.sock")
}

fn try_activate_existing(paths: &AppPaths) -> bool {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    let path = instance_socket_path(paths);
    if let Ok(mut stream) = UnixStream::connect(&path) {
        return stream.write_all(b"show\n").is_ok();
    }
    false
}

fn start_instance_listener(paths: &AppPaths) {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    let path = instance_socket_path(paths);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(&path);
    let Ok(listener) = UnixListener::bind(&path) else {
        return;
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() && line.trim() == "show" {
                ACTIVATION_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
    });
}

pub fn run_gui(options: LaunchOptions) -> iced::Result {
    let instance_paths = AppPaths::resolve();
    if try_activate_existing(&instance_paths) {
        return Ok(());
    }
    start_instance_listener(&instance_paths);
    let icon =
        window::icon::from_file_data(include_bytes!("../../../assets/homecode-512.png"), None).ok();
    #[cfg(target_os = "linux")]
    let platform_specific = window::settings::PlatformSpecific {
        application_id: "homecode".to_string(),
        ..Default::default()
    };
    let window_settings = window::Settings {
        size: Size::new(1380.0, 964.0),
        min_size: Some(Size::new(920.0, 600.0)),
        icon,
        decorations: false,
        transparent: true,
        exit_on_close_request: false,
        #[cfg(target_os = "linux")]
        platform_specific,
        ..Default::default()
    };

    iced::application(
        move || GuiState::boot(options.clone()),
        GuiState::update,
        GuiState::view,
    )
    .title("HomeCode")
    .font(include_bytes!("../../../assets/Inter.ttf").as_slice())
    .font(include_bytes!("../../../assets/GoogleSansFlex.ttf").as_slice())
    .font(include_bytes!("../../../assets/Montserrat-Regular.ttf").as_slice())
    .font(include_bytes!("../../../assets/Montserrat-Medium.ttf").as_slice())
    .font(include_bytes!("../../../assets/Montserrat-SemiBold.ttf").as_slice())
    .font(include_bytes!("../../../assets/Montserrat-Bold.ttf").as_slice())
    .font(include_bytes!("../../../assets/Montserrat-ExtraBold.ttf").as_slice())
    .font(include_bytes!("../../../assets/Montserrat-Black.ttf").as_slice())
    .default_font(Font::with_name("Inter"))
    .theme(GuiState::iced_theme)
    .subscription(GuiState::subscription)
    .window(window_settings)
    .run()
}

impl GuiState {
    pub fn boot(options: LaunchOptions) -> (Self, Task<AppMsg>) {
        Self::boot_with_paths(options, AppPaths::resolve())
    }

    pub fn boot_with_paths(options: LaunchOptions, paths: AppPaths) -> (Self, Task<AppMsg>) {
        let dir = options.workspace_dir.clone();
        let skip = options.skip_permissions;
        let persisted = PersistedGuiState::load(&paths);
        let mobile_settings = MobileSettings::load(&paths);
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
            screen: Screen::Agent,
            scheme: persisted.scheme,
            system_dark: detect_system_dark(),
            last_theme_poll: Instant::now(),
            left_open: persisted.left_open,
            right_open: persisted.right_open,
            search_open: false,
            search_query: String::new(),
            settings_open: false,
            settings_tab: SettingsTab::General,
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
            scrollbar_visible_until: None,
            now_ms: chrono::Utc::now().timestamp_millis(),
            now_instant: Instant::now(),
            window_id: None,
            window_width: 1380.0,
            window_height: 964.0,
            window_maximized: false,
            feed_scroll_id: iced::widget::Id::unique(),
            mobile: None,
            mobile_status: None,
            mobile_devices: Vec::new(),
            mobile_pairing: None,
            mobile_qr: None,
            mobile_error: None,
            mobile_busy: false,
            mobile_last_poll: Instant::now(),
            mobile_bind_addr: mobile_settings.bind_addr.clone(),
            mobile_server_name: mobile_settings.server_name.clone(),
            mobile_relay_control: mobile_settings
                .relay
                .as_ref()
                .map(|r| r.control_url.clone())
                .unwrap_or_default(),
            mobile_relay_public: mobile_settings
                .relay
                .as_ref()
                .map(|r| r.public_url.clone())
                .unwrap_or_default(),
            mobile_relay_node: mobile_settings
                .relay
                .as_ref()
                .map(|r| r.node_id.clone())
                .unwrap_or_default(),
            mobile_relay_token: mobile_settings
                .relay
                .as_ref()
                .map(|r| r.token.clone())
                .unwrap_or_default(),
            last_activation_gen: 0,
        };

        let init_task = Task::batch([
            Task::perform(
                async move {
                    SessionEngine::init_with_paths(paths, dir, skip)
                        .await
                        .map(EngineHandle)
                },
                AppMsg::EngineReady,
            ),
            window::latest().map(|id| match id {
                Some(id) => AppMsg::WindowResized(id, Size::new(1380.0, 964.0)),
                None => AppMsg::Noop,
            }),
        ]);
        (state, init_task)
    }

    pub fn engine(&self) -> Option<&Arc<SessionEngine>> {
        self.engine.as_ref()
    }

    pub(crate) fn mobile_settings_from_inputs(&self, enabled: bool) -> MobileSettings {
        let relay_configured = !self.mobile_relay_control.trim().is_empty()
            || !self.mobile_relay_public.trim().is_empty()
            || !self.mobile_relay_node.trim().is_empty();
        MobileSettings {
            enabled,
            bind_addr: if self.mobile_bind_addr.trim().is_empty() {
                "0.0.0.0:8443".to_string()
            } else {
                self.mobile_bind_addr.trim().to_string()
            },
            server_name: if self.mobile_server_name.trim().is_empty() {
                "HomeCode Desktop".to_string()
            } else {
                self.mobile_server_name.trim().to_string()
            },
            lan_url: None,
            relay: relay_configured.then(|| RelayConfig {
                control_url: self.mobile_relay_control.trim().to_string(),
                public_url: self.mobile_relay_public.trim().to_string(),
                node_id: self.mobile_relay_node.trim().to_string(),
                token: self.mobile_relay_token.trim().to_string(),
            }),
        }
    }

    fn mobile_sync_task(controller: Arc<MobileController>) -> Task<AppMsg> {
        Task::perform(
            async move {
                let status = controller.status();
                let devices = controller.devices().map_err(|e| e.envelope.error.message)?;
                Ok((status, devices))
            },
            AppMsg::MobileSynced,
        )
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

    pub fn active_session(&self) -> Option<&Session> {
        let id = self.active_session_id.as_deref()?;
        self.sessions.iter().find(|s| s.id == id)
    }

    pub fn active_title(&self) -> String {
        self.active_session()
            .map(|s| s.title.clone())
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| "New task".to_string())
    }

    pub fn file_changes(&self) -> Vec<FileChangeSummary> {
        collect_file_changes(self.active_session(), &self.messages)
    }

    pub fn is_sending(&self) -> bool {
        self.active_session_id
            .as_deref()
            .is_some_and(|id| self.active_runs.contains_key(id))
    }

    pub fn composer_text(&self) -> String {
        self.composer_content
            .lines()
            .map(|l| l.text.to_string())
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

    pub fn context_usage(&self) -> ContextUsage {
        let session = self.active_session();
        let mut cost = 0.0f64;
        for message in &self.messages {
            if message.role == MessageRole::Assistant {
                cost += message.cost;
            }
        }
        let token_total = |usage: &Usage| -> u64 {
            usage.input + usage.output + usage.reasoning + usage.cache.read + usage.cache.write
        };
        let last_with_tokens = self
            .messages
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::Assistant && token_total(&m.tokens) > 0);
        let usage = if let Some(message) = last_with_tokens {
            message.tokens.clone()
        } else {
            self.messages
                .iter()
                .rev()
                .find(|m| m.role == MessageRole::Assistant)
                .map(|m| m.tokens.clone())
                .or_else(|| session.map(|s| s.tokens.clone()))
                .unwrap_or_default()
        };
        let tokens = token_total(&usage);

        let last_assistant = self
            .messages
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::Assistant);
        let model_ref = last_assistant
            .and_then(|m| m.model.clone())
            .or_else(|| session.and_then(|s| s.model.clone()))
            .or_else(|| {
                (self.selected_model != "default")
                    .then(|| parse_model_ref(&self.selected_model))
                    .flatten()
            });

        let (provider_id, model_id) = model_ref
            .as_ref()
            .map(|m| (m.provider_id.clone(), m.model_id.clone()))
            .unwrap_or_default();
        let (provider_label, model_label) = if let Some(engine) = &self.engine {
            let provider = engine.config.provider.get(&provider_id);
            let provider_label = provider
                .and_then(|p| p.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| provider_id.clone());
            let model_label = provider
                .and_then(|p| p.models.get(&model_id))
                .and_then(|m| m.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| model_id.clone());
            (provider_label, model_label)
        } else {
            (provider_id.clone(), model_id.clone())
        };

        let limit = if let (Some(engine), Some(model_ref)) = (&self.engine, &model_ref) {
            model_profile::resolve_model_profile(
                &engine.config,
                &model_ref.provider_id,
                &model_ref.model_id,
            )
            .effective_context_window
        } else {
            0
        };
        let percent = if limit > 0 {
            ((tokens as f64 / limit as f64) * 100.0).min(100.0) as f32
        } else {
            0.0
        };

        ContextUsage {
            tokens,
            limit,
            percent,
            input: usage.input,
            output: usage.output,
            reasoning: usage.reasoning,
            cache_read: usage.cache.read,
            cache_write: usage.cache.write,
            cost,
            model_id,
            provider_id,
            model_label,
            provider_label,
        }
    }

    pub fn elapsed_label(&self) -> String {
        let turn_start = self
            .messages
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::User)
            .map(|m| m.time_created);
        let turn_end = self
            .messages
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::Assistant)
            .map(|m| m.time_completed.unwrap_or(self.now_ms))
            .unwrap_or(self.now_ms);
        let Some(start) = turn_start else {
            return "0s".to_string();
        };
        let millis = (turn_end - start).max(0) as u64;
        let seconds = millis / 1000;
        if seconds < 60 {
            format!("{seconds}s")
        } else if seconds < 3600 {
            format!("{}m {}s", seconds / 60, seconds % 60)
        } else {
            format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60)
        }
    }

    pub fn save_persisted(&mut self) {
        self.persisted.scheme = self.scheme;
        self.persisted.left_open = self.left_open;
        self.persisted.right_open = self.right_open;
        self.persisted.selected_model = Some(self.selected_model.clone());
        self.persisted.selected_agent = Some(self.selected_agent.clone());
        let _ = self.persisted.save(&self.paths);
    }

    fn iced_theme(&self) -> Theme {
        let colors = self.palette();
        let mut palette = if colors.dark {
            iced::theme::Palette::DARK
        } else {
            iced::theme::Palette::LIGHT
        };
        palette.background = iced::Color::TRANSPARENT;
        palette.text = colors.ink;
        palette.primary = colors.blue;
        palette.danger = colors.red;
        Theme::custom(
            if colors.dark {
                "HomeCode Dark".to_string()
            } else {
                "HomeCode Light".to_string()
            },
            palette,
        )
    }

    pub(crate) fn effective_scheme(&self) -> ColorScheme {
        match self.scheme {
            ColorScheme::Auto => {
                if self.system_dark {
                    ColorScheme::Dark
                } else {
                    ColorScheme::Light
                }
            }
            explicit => explicit,
        }
    }

    pub(crate) fn palette(&self) -> Palette {
        Palette::for_scheme(self.effective_scheme())
    }

    pub fn subscription(&self) -> Subscription<AppMsg> {
        let tick = iced::time::every(Duration::from_secs(1)).map(|_| AppMsg::Tick);
        let resize = window::resize_events().map(|(id, size)| AppMsg::WindowResized(id, size));
        let close_requests = window::close_requests().map(AppMsg::WindowCloseRequested);
        let shortcuts = keyboard::listen().filter_map(|event| match event {
            keyboard::Event::KeyPressed { key, modifiers, .. } => handle_shortcut(key, modifiers),
            _ => None,
        });
        if let Some(engine) = &self.engine {
            let source = BusSubscriptionData {
                id: &engine.bus as *const homecode_core::bus::Bus as usize,
                bus: engine.bus.clone(),
            };
            let bus_sub = Subscription::run_with(source, engine_bus_stream);
            Subscription::batch([bus_sub, tick, resize, close_requests, shortcuts])
        } else {
            Subscription::batch([tick, resize, close_requests, shortcuts])
        }
    }

    pub fn update(&mut self, msg: AppMsg) -> Task<AppMsg> {
        match msg {
            AppMsg::Tick => {
                self.now_ms = chrono::Utc::now().timestamp_millis();
                self.now_instant = Instant::now();
                let activation = ACTIVATION_GEN.load(std::sync::atomic::Ordering::SeqCst);
                if activation != self.last_activation_gen {
                    self.last_activation_gen = activation;
                    return self.update(AppMsg::WindowActivate);
                }
                if let Some(pairing) = &self.mobile_pairing
                    && self.now_ms > pairing.expires_at_ms
                {
                    self.mobile_pairing = None;
                    self.mobile_qr = None;
                }
                if let Some(controller) = self.mobile.clone()
                    && self.mobile_last_poll.elapsed() >= Duration::from_secs(5)
                {
                    self.mobile_last_poll = Instant::now();
                    return Self::mobile_sync_task(controller);
                }
                if self.scheme == ColorScheme::Auto
                    && self.last_theme_poll.elapsed() >= Duration::from_secs(3)
                {
                    self.last_theme_poll = Instant::now();
                    return Task::perform(
                        async {
                            tokio::task::spawn_blocking(detect_system_dark)
                                .await
                                .unwrap_or(false)
                        },
                        AppMsg::SystemThemeChecked,
                    );
                }
                Task::none()
            }
            AppMsg::SetScheme(scheme) => {
                self.scheme = scheme;
                self.save_persisted();
                Task::none()
            }
            AppMsg::SystemThemeChecked(is_dark) => {
                if self.system_dark != is_dark {
                    self.system_dark = is_dark;
                }
                Task::none()
            }
            AppMsg::Escape => {
                if self.settings_open {
                    return self.update(AppMsg::CloseSettings);
                }
                if self.search_open {
                    return self.update(AppMsg::CloseSearch);
                }
                if let Some(question) = self.pending_questions.iter().find(|q| {
                    self.active_session_id
                        .as_deref()
                        .is_none_or(|sid| sid == q.session_id)
                }) {
                    let request_id = question.id.clone();
                    return self.update(AppMsg::QuestionReject { request_id });
                }
                Task::none()
            }
            AppMsg::WindowResized(id, size) => {
                self.window_id = Some(id);
                self.window_width = size.width;
                self.window_height = size.height;
                Task::none()
            }
            AppMsg::DragWindow => {
                if let Some(id) = self.window_id {
                    return window::drag::<AppMsg>(id);
                }
                Task::none()
            }
            AppMsg::ResizeWindow(direction) => {
                if let Some(id) = self.window_id {
                    return window::drag_resize::<AppMsg>(id, direction);
                }
                Task::none()
            }
            AppMsg::MinimizeWindow => {
                if let Some(id) = self.window_id {
                    return window::minimize::<AppMsg>(id, true);
                }
                Task::none()
            }
            AppMsg::ToggleMaximizeWindow => {
                if let Some(id) = self.window_id {
                    self.window_maximized = !self.window_maximized;
                    return window::toggle_maximize::<AppMsg>(id);
                }
                Task::none()
            }
            AppMsg::CloseWindow => {
                if let Some(id) = self.window_id {
                    return self.update(AppMsg::WindowCloseRequested(id));
                }
                Task::none()
            }
            AppMsg::WindowCloseRequested(id) => {
                let keep_alive = self.mobile_status.as_ref().is_some_and(|s| s.enabled)
                    || !self.active_runs.is_empty()
                    || !self.pending_permissions.is_empty()
                    || !self.pending_questions.is_empty();
                if keep_alive {
                    window::set_mode(id, window::Mode::Hidden)
                } else {
                    window::close(id)
                }
            }
            AppMsg::WindowActivate => {
                if let Some(id) = self.window_id {
                    Task::batch([
                        window::set_mode(id, window::Mode::Windowed),
                        window::request_user_attention(
                            id,
                            Some(window::UserAttention::Informational),
                        ),
                    ])
                } else {
                    Task::none()
                }
            }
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
                let mobile_task = match MobileController::load(engine.clone(), self.paths.clone()) {
                    Ok(controller) => {
                        self.mobile = Some(controller.clone());
                        let controller_start = controller.clone();
                        Task::perform(
                            async move {
                                let _ = controller_start.start_if_enabled().await;
                                let status = controller_start.status();
                                let devices = controller_start
                                    .devices()
                                    .map_err(|e| e.envelope.error.message)?;
                                Ok((status, devices))
                            },
                            AppMsg::MobileSynced,
                        )
                    }
                    Err(err) => {
                        self.mobile_error = Some(err);
                        Task::none()
                    }
                };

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
                        mobile_task,
                        iced::widget::operation::snap_to(
                            self.feed_scroll_id.clone(),
                            scrollable::RelativeOffset::END,
                        ),
                    ])
                } else {
                    Task::batch([discover_task, mobile_task])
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
                if screen == Screen::Settings {
                    self.settings_open = true;
                }
                self.screen = screen;
                Task::none()
            }
            AppMsg::OpenSettings(tab) => {
                self.settings_tab = tab;
                self.settings_open = true;
                Task::none()
            }
            AppMsg::CloseSettings => {
                self.settings_open = false;
                if self.screen == Screen::Settings {
                    self.screen = Screen::Dashboard;
                }
                Task::none()
            }
            AppMsg::SetSettingsTab(tab) => {
                self.settings_tab = tab;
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
                self.scheme = match self.effective_scheme() {
                    ColorScheme::Light => ColorScheme::Dark,
                    ColorScheme::Dark | ColorScheme::Auto => ColorScheme::Light,
                };
                self.save_persisted();
                Task::none()
            }
            AppMsg::ToggleNewLayout => {
                self.persisted.new_layout_designs = !self.persisted.new_layout_designs;
                if let Err(err) = self.persisted.save(&self.paths) {
                    self.error_banner = Some(err);
                }
                Task::none()
            }
            AppMsg::ToggleAutoSave => {
                self.persisted.auto_save = !self.persisted.auto_save;
                if let Err(err) = self.persisted.save(&self.paths) {
                    self.error_banner = Some(err);
                }
                Task::none()
            }
            AppMsg::ToggleTaskProgress => {
                self.persisted.show_task_progress = !self.persisted.show_task_progress;
                if let Err(err) = self.persisted.save(&self.paths) {
                    self.error_banner = Some(err);
                }
                Task::none()
            }
            AppMsg::ToggleReasoningSummaries => {
                self.persisted.show_reasoning_summaries = !self.persisted.show_reasoning_summaries;
                if let Err(err) = self.persisted.save(&self.paths) {
                    self.error_banner = Some(err);
                }
                Task::none()
            }
            AppMsg::ToggleCheckUpdates => {
                self.persisted.check_updates = !self.persisted.check_updates;
                if let Err(err) = self.persisted.save(&self.paths) {
                    self.error_banner = Some(err);
                }
                Task::none()
            }
            AppMsg::SetUiFont(font) => {
                self.persisted.ui_font = font;
                if let Err(err) = self.persisted.save(&self.paths) {
                    self.error_banner = Some(err);
                }
                Task::none()
            }
            AppMsg::SetCodeFont(font) => {
                self.persisted.code_font = font;
                if let Err(err) = self.persisted.save(&self.paths) {
                    self.error_banner = Some(err);
                }
                Task::none()
            }
            AppMsg::ToggleSearch => {
                self.search_open = !self.search_open;
                if !self.search_open {
                    self.search_query.clear();
                }
                Task::none()
            }
            AppMsg::CloseSearch => {
                self.search_open = false;
                self.search_query.clear();
                Task::none()
            }
            AppMsg::SearchChanged(q) => {
                self.search_query = q;
                Task::none()
            }
            AppMsg::SearchSubmitted => {
                let needle = self.search_query.trim().to_lowercase();
                if !needle.is_empty()
                    && let Some(session) = self
                        .sessions
                        .iter()
                        .find(|s| {
                            s.title.to_lowercase().contains(&needle) || s.id.contains(&needle)
                        })
                        .cloned()
                {
                    self.search_open = false;
                    self.search_query.clear();
                    return self.update(AppMsg::SelectSession(session.id));
                }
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
                self.pending_submit = Some((sid.clone(), run_id));
                self.active_runs.insert(sid.clone(), run_id);
                self.cancelling_runs.remove(&sid);
                self.session_status = SessionStatus::Busy;
                self.screen = Screen::Agent;
                self.settings_open = false;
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
                    iced::widget::operation::snap_to(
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
                    iced::widget::operation::snap_to(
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
                self.screen = Screen::Agent;
                self.settings_open = false;
                self.error_banner = None;
                self.follow_bottom = true;
                self.pending_permissions.clear();
                self.pending_questions.clear();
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
                    self.settings_open = false;
                    self.session_status = if self.active_runs.contains_key(&sid) {
                        SessionStatus::Busy
                    } else {
                        SessionStatus::Idle
                    };
                    self.load_session_into_view(&engine, &sid);
                    self.screen = Screen::Agent;
                    return iced::widget::operation::snap_to(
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
                self.scrollbar_visible_until = Some(Instant::now() + Duration::from_millis(2500));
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
                iced::widget::operation::snap_to(
                    self.feed_scroll_id.clone(),
                    scrollable::RelativeOffset::END,
                )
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
                let active_sid = self.active_session_id.clone();
                let index = self
                    .pending_questions
                    .iter()
                    .position(|q| active_sid.as_deref().is_none_or(|sid| sid == q.session_id))
                    .or_else(|| (!self.pending_questions.is_empty()).then_some(0));
                if let Some(index) = index {
                    let question = &mut self.pending_questions[index];
                    let tab = question.current_tab();
                    let previous = question.custom.get(tab).cloned().unwrap_or_default();
                    question.custom_answer = val.clone();
                    if let Some(slot) = question.custom.get_mut(tab) {
                        *slot = val;
                    }
                    update_custom_answer(question, tab, &previous);
                }
                Task::none()
            }
            AppMsg::QuestionTabChanged { request_id, tab } => {
                if let Some(question) = self
                    .pending_questions
                    .iter_mut()
                    .find(|q| q.id == request_id)
                {
                    let max_tab = question.answers.len().saturating_sub(1);
                    question.tab = tab.min(max_tab);
                    question.editing = false;
                }
                Task::none()
            }
            AppMsg::QuestionSelectOption {
                request_id,
                question_index,
                label,
            } => {
                if let Some(question) = self
                    .pending_questions
                    .iter_mut()
                    .find(|q| q.id == request_id)
                {
                    let defs = question.parsed();
                    let multiple = defs
                        .get(question_index)
                        .map(|d| d.multiple)
                        .unwrap_or(false);
                    if question_index < question.answers.len() {
                        if multiple {
                            let current = &mut question.answers[question_index];
                            if let Some(pos) = current.iter().position(|v| v == &label) {
                                current.remove(pos);
                            } else {
                                current.push(label);
                            }
                        } else {
                            question.answers[question_index] = vec![label];
                            if let Some(flag) = question.custom_on.get_mut(question_index) {
                                *flag = false;
                            }
                        }
                        question.editing = false;
                    }
                }
                Task::none()
            }
            AppMsg::QuestionCustomToggled {
                request_id,
                question_index,
            } => {
                if let Some(question) = self
                    .pending_questions
                    .iter_mut()
                    .find(|q| q.id == request_id)
                {
                    let defs = question.parsed();
                    let multiple = defs
                        .get(question_index)
                        .map(|d| d.multiple)
                        .unwrap_or(false);
                    if question_index < question.custom_on.len() {
                        if multiple {
                            let next = !question.custom_on[question_index];
                            question.custom_on[question_index] = next;
                            question.editing = next;
                            if !next {
                                let value = question.custom[question_index].trim().to_string();
                                if !value.is_empty() {
                                    question.answers[question_index]
                                        .retain(|item| item.trim() != value);
                                }
                            } else {
                                let previous = question.custom[question_index].clone();
                                update_custom_answer(question, question_index, &previous);
                            }
                        } else {
                            question.custom_on[question_index] = true;
                            question.editing = true;
                            let previous = String::new();
                            update_custom_answer(question, question_index, &previous);
                        }
                    }
                }
                Task::none()
            }
            AppMsg::QuestionCustomChanged {
                request_id,
                question_index,
                value,
            } => {
                if let Some(question) = self
                    .pending_questions
                    .iter_mut()
                    .find(|q| q.id == request_id)
                    && question_index < question.custom.len()
                {
                    let previous = question.custom[question_index].clone();
                    question.custom_answer = value.clone();
                    question.custom[question_index] = value;
                    update_custom_answer(question, question_index, &previous);
                }
                Task::none()
            }
            AppMsg::QuestionSubmit { request_id } => {
                let Some(index) = self
                    .pending_questions
                    .iter()
                    .position(|q| q.id == request_id)
                else {
                    return Task::none();
                };
                let question = &self.pending_questions[index];
                let defs = question.parsed();
                let answers = question.answers_json(&defs);
                if let Some(engine) = &self.engine
                    && engine.questions.resolve(&request_id, answers)
                {
                    self.pending_questions.remove(index);
                }
                Task::none()
            }
            AppMsg::QuestionReject { request_id } => {
                if let Some(engine) = &self.engine {
                    let _ = engine.questions.reject(&request_id);
                }
                self.pending_questions.retain(|q| q.id != request_id);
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
            AppMsg::MobileSynced(result) => {
                match result {
                    Ok((status, devices)) => {
                        self.mobile_status = Some(status);
                        self.mobile_devices = devices;
                        self.mobile_error = None;
                    }
                    Err(err) => self.mobile_error = Some(err),
                }
                self.mobile_busy = false;
                Task::none()
            }
            AppMsg::MobileToggle(enabled) => {
                let Some(controller) = self.mobile.clone() else {
                    self.mobile_error = Some("Mobile controller is not initialized".to_string());
                    return Task::none();
                };
                let settings = self.mobile_settings_from_inputs(enabled);
                self.mobile_busy = true;
                self.mobile_pairing = None;
                self.mobile_qr = None;
                let c = controller.clone();
                Task::perform(
                    async move {
                        let result = if enabled {
                            c.enable(settings).await
                        } else {
                            c.disable().await
                        };
                        match result {
                            Ok(_) => {
                                let status = c.status();
                                let devices = c.devices().map_err(|e| e.envelope.error.message)?;
                                Ok((status, devices))
                            }
                            Err(err) => Err(err),
                        }
                    },
                    AppMsg::MobileSynced,
                )
            }
            AppMsg::MobileInput(field, value) => {
                match field {
                    MobileField::BindAddr => self.mobile_bind_addr = value,
                    MobileField::ServerName => self.mobile_server_name = value,
                    MobileField::RelayControl => self.mobile_relay_control = value,
                    MobileField::RelayPublic => self.mobile_relay_public = value,
                    MobileField::RelayNode => self.mobile_relay_node = value,
                    MobileField::RelayToken => self.mobile_relay_token = value,
                }
                Task::none()
            }
            AppMsg::MobileSaveConfig => {
                let Some(controller) = self.mobile.clone() else {
                    self.mobile_error = Some("Mobile controller is not initialized".to_string());
                    return Task::none();
                };
                let enabled = self
                    .mobile_status
                    .as_ref()
                    .map(|s| s.enabled)
                    .unwrap_or(false);
                let settings = self.mobile_settings_from_inputs(enabled);
                self.mobile_busy = true;
                let c = controller.clone();
                Task::perform(
                    async move {
                        c.save_and_restart(settings).await?;
                        let status = c.status();
                        let devices = c.devices().map_err(|e| e.envelope.error.message)?;
                        Ok((status, devices))
                    },
                    AppMsg::MobileSynced,
                )
            }
            AppMsg::MobileGeneratePairing => {
                let Some(controller) = self.mobile.clone() else {
                    return Task::none();
                };
                self.mobile_busy = true;
                let c = controller.clone();
                Task::perform(
                    async move { c.pairing_bundle().await },
                    AppMsg::MobilePairingReady,
                )
            }
            AppMsg::MobilePairingReady(result) => {
                self.mobile_busy = false;
                match result {
                    Ok(bundle) => match QrCode::encode_text(&bundle.uri) {
                        Ok(qr) => {
                            self.mobile_qr = Some(qr_rgba_handle(&qr));
                            self.mobile_pairing = Some(bundle);
                            self.mobile_error = None;
                        }
                        Err(err) => {
                            self.mobile_pairing = Some(bundle);
                            self.mobile_qr = None;
                            self.mobile_error = Some(err);
                        }
                    },
                    Err(err) => self.mobile_error = Some(err),
                }
                Task::none()
            }
            AppMsg::MobileRevoke(device_id) => {
                let Some(controller) = self.mobile.clone() else {
                    return Task::none();
                };
                match controller.revoke_device(&device_id) {
                    Ok(true) => {
                        self.mobile_error = None;
                        Self::mobile_sync_task(controller)
                    }
                    Ok(false) => {
                        self.mobile_error = Some("Device was already revoked".to_string());
                        Self::mobile_sync_task(controller)
                    }
                    Err(err) => {
                        self.mobile_error = Some(err.envelope.error.message);
                        Task::none()
                    }
                }
            }
            AppMsg::MobileErrorDismiss => {
                self.mobile_error = None;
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
                let info_id = info.id.clone();
                let info_agent = info.agent.clone();
                if let Some(existing) = self.sessions.iter_mut().find(|s| s.id == info.id) {
                    *existing = *info;
                } else {
                    self.sessions.insert(0, *info);
                }
                self.sessions
                    .sort_by_key(|b| std::cmp::Reverse(b.time_updated));
                if info_id == self.active_session_id.as_deref().unwrap_or("")
                    && let Some(agent) = &info_agent
                    && self.available_agents.contains(agent)
                {
                    self.selected_agent = agent.clone();
                }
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
                if self.active_session_id.as_deref() == Some(sid) {
                    if matches!(*part, Part::Tool { ref state, .. } if state.status == ToolStateKind::Error)
                    {
                        self.expanded_tools.insert(part.id().to_string());
                    }
                    if let Some(msg) = self.messages.iter_mut().find(|m| m.id == mid) {
                        if let Some(existing) = msg.parts.iter_mut().find(|p| p.id() == part.id()) {
                            *existing = *part;
                        } else {
                            msg.parts.push(*part);
                        }
                    } else {
                        let now = chrono::Utc::now().timestamp_millis();
                        let part_id = part.id().to_string();
                        self.messages.push(IrMessage {
                            id: mid.to_string(),
                            session_id: sid.to_string(),
                            role: MessageRole::Assistant,
                            parent_id: None,
                            agent: Some(self.selected_agent.clone()),
                            model: None,
                            system: None,
                            finish_reason: None,
                            error: None,
                            cost: 0.0,
                            tokens: Usage::default(),
                            time_created: now,
                            time_completed: None,
                            parts: vec![*part],
                        });
                        if matches!(self.messages.last(), Some(IrMessage { parts, .. }) if parts.iter().any(|p| p.id() == part_id && matches!(p, Part::Tool { state, .. } if state.status == ToolStateKind::Error)))
                        {
                            self.expanded_tools.insert(part_id);
                        }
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
                if !self.pending_permissions.iter().any(|p| p.id == id) {
                    self.pending_permissions.push(PendingPermission {
                        id,
                        session_id,
                        permission,
                        patterns,
                        metadata,
                        always,
                    });
                }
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
                if !self.pending_questions.iter().any(|q| q.id == id) {
                    self.pending_questions
                        .push(PendingQuestion::new(id, session_id, questions));
                }
                snap = true;
            }
            BusEvent::QuestionReplied { request_id, .. }
            | BusEvent::QuestionRejected { request_id, .. } => {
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
                return iced::widget::operation::snap_to(
                    self.feed_scroll_id.clone(),
                    scrollable::RelativeOffset::END,
                );
            }
        }
        Task::none()
    }

    pub(crate) fn refresh_models(&mut self, engine: &SessionEngine) {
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

    pub(crate) fn refresh_sessions(&mut self, engine: &SessionEngine) {
        if let Ok(list) = engine.store.list_sessions(Some(&engine.project.id), 50) {
            self.sessions = list;
        }
    }

    pub(crate) fn reload_messages_from_store(&mut self, engine: &SessionEngine, session_id: &str) {
        if let Ok(msgs) = engine.store.load_messages(session_id) {
            self.messages = msgs;
        } else if let Ok(msgs) = engine.get_or_load_messages(session_id) {
            self.messages = msgs;
        }
        if let Ok(todos) = engine.store.list_todos(session_id) {
            self.todos = todos;
        }
    }

    pub(crate) fn load_session_into_view(&mut self, engine: &SessionEngine, session_id: &str) {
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
        views::root(self)
    }
}

fn detect_system_dark() -> bool {
    if let Ok(override_scheme) = std::env::var("HOMECODE_COLOR_SCHEME") {
        let value = override_scheme.trim().to_ascii_lowercase();
        if value == "dark" || value == "prefer-dark" {
            return true;
        }
        if value == "light" || value == "prefer-light" {
            return false;
        }
    }

    if let Some(scheme) = gsettings_value("org.gnome.desktop.interface", "color-scheme") {
        let value = scheme.to_ascii_lowercase();
        if value.contains("prefer-dark") || value.contains("'dark'") || value.contains("dark") {
            return true;
        }
        if value.contains("prefer-light") || value.contains("'light'") {
            return false;
        }
    }
    if let Some(theme) = gsettings_value("org.gnome.desktop.interface", "gtk-theme")
        && theme.to_ascii_lowercase().contains("dark")
    {
        return true;
    }
    if let Ok(theme) = std::env::var("GTK_THEME")
        && theme.to_ascii_lowercase().contains("dark")
    {
        return true;
    }

    matches!(dark_light::detect(), Ok(dark_light::Mode::Dark))
}

fn gsettings_value(schema: &str, key: &str) -> Option<String> {
    let output = std::process::Command::new("gsettings")
        .args(["get", schema, key])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn handle_shortcut(key: keyboard::Key, modifiers: keyboard::Modifiers) -> Option<AppMsg> {
    match key.as_ref() {
        keyboard::Key::Character(ch)
            if (modifiers.control() || modifiers.command()) && ch.eq_ignore_ascii_case("f") =>
        {
            Some(AppMsg::ToggleSearch)
        }
        keyboard::Key::Named(keyboard::key::Named::Escape) => Some(AppMsg::Escape),
        _ => None,
    }
}

fn update_custom_answer(question: &mut PendingQuestion, index: usize, previous: &str) {
    if index >= question.custom.len() || index >= question.custom_on.len() {
        return;
    }
    if !question.custom_on[index] {
        return;
    }
    let trimmed = question.custom[index].trim().to_string();
    let previous_trimmed = previous.trim().to_string();
    let defs = question.parsed();
    let multiple = defs.get(index).map(|d| d.multiple).unwrap_or(false);
    if multiple {
        let current = &mut question.answers[index];
        if !previous_trimmed.is_empty() {
            current.retain(|item| item.trim() != previous_trimmed);
        }
        if !trimmed.is_empty() && !current.iter().any(|item| item.trim() == trimmed) {
            current.push(trimmed);
        }
    } else {
        question.answers[index] = if trimmed.is_empty() {
            Vec::new()
        } else {
            vec![trimmed]
        };
    }
}

pub(crate) fn part_ids(part: &Part) -> (&str, &str) {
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

pub(crate) fn detect_git_branch(dir: &std::path::Path) -> Option<String> {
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

pub(crate) fn format_ts_short(ms: i64) -> String {
    match Local.timestamp_millis_opt(ms).single() {
        Some(dt) => {
            let now: DateTime<Local> = Local::now();
            if dt.date_naive() == now.date_naive() {
                dt.format("%H:%M").to_string()
            } else {
                dt.format("%b %d").to_string()
            }
        }
        None => "—".to_string(),
    }
}

pub(crate) fn format_ts_long(ms: i64) -> String {
    match Local.timestamp_millis_opt(ms).single() {
        Some(dt) => dt.format("%b %d, %Y, %H:%M").to_string(),
        None => "—".to_string(),
    }
}

pub(crate) fn format_number(value: u64) -> String {
    let raw = value.to_string();
    let mut out = String::new();
    for (i, ch) in raw.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub(crate) fn format_token_metric(value: u64) -> String {
    if value >= 1000 {
        format!("{:.1}K", value as f64 / 1000.0)
    } else {
        format_number(value)
    }
}

pub(crate) fn mono_font() -> Font {
    Font {
        family: Family::Monospace,
        ..Font::DEFAULT
    }
}

pub(crate) fn heading_font(weight: iced::font::Weight) -> Font {
    Font {
        family: Family::Name("Montserrat"),
        weight,
        ..Font::DEFAULT
    }
}

fn qr_rgba_handle(qr: &QrCode) -> ImageHandle {
    let border = 4usize;
    let scale = 6usize;
    let modules = qr.size() + border * 2;
    let dim = modules * scale;
    let mut pixels = vec![255u8; dim * dim * 4];
    for y in 0..qr.size() {
        for x in 0..qr.size() {
            if !qr.dark(x, y) {
                continue;
            }
            let px0 = (x + border) * scale;
            let py0 = (y + border) * scale;
            for py in py0..py0 + scale {
                for px in px0..px0 + scale {
                    let idx = (py * dim + px) * 4;
                    pixels[idx] = 0;
                    pixels[idx + 1] = 0;
                    pixels[idx + 2] = 0;
                    pixels[idx + 3] = 255;
                }
            }
        }
    }
    ImageHandle::from_rgba(dim as u32, dim as u32, pixels)
}
