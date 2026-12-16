use std::collections::BTreeSet;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use chrono::Utc;
use dashmap::DashMap;
use homecode_codemode::CodeModeExecuteTool;
use homecode_core::agent::{AgentInfo, AgentRegistry, parse_model_ref};
use homecode_core::auth::AuthStore;
use homecode_core::bus::{Bus, BusEvent};
use homecode_core::cancel::CancelHandle;
use homecode_core::command::CommandRegistry;
use homecode_core::config::Config;
use homecode_core::id::{self, Prefix};
use homecode_core::ir::{
    DiffStatus, FileDiff, Message, MessageRole, ModelRef, Part, Project, Session, SessionStatus,
    SessionSummary, ToolState, ToolStateKind, Usage,
};
use homecode_core::paths::AppPaths;
use homecode_core::permission::{AskDecision, PermissionBroker, Reply};
use homecode_core::prompts;
use homecode_core::skill::SkillRegistry;
use homecode_llm::protocols::gemini::THOUGHT_SIGNATURE_KEY as GEMINI_THOUGHT_SIGNATURE_KEY;
use homecode_llm::{LlmClient, LlmEvent, LlmRequest, ToolChoice, ToolSpec};
use homecode_storage::Store;
use homecode_tools::{
    Companions, QuestionBroker, TaskRunner, Tool, ToolContext, ToolOutput, ToolRegistry, tools::mcp,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const DEFAULT_MAX_STEPS: u32 = 40;

fn collect_background_tasks(
    events: &mut tokio::sync::broadcast::Receiver<BusEvent>,
    session_id: &str,
) -> (BTreeSet<String>, Vec<String>) {
    let mut active = BTreeSet::new();
    let mut completed = Vec::new();
    loop {
        match events.try_recv() {
            Ok(BusEvent::BackgroundTaskStarted {
                session_id: sid,
                task_id,
                ..
            }) if sid == session_id => {
                active.insert(task_id);
            }
            Ok(BusEvent::BackgroundTaskCompleted {
                session_id: sid,
                task_id,
                description,
                output_path,
                output_tail,
                exit_code,
            }) if sid == session_id => {
                active.remove(&task_id);
                completed.push(format!("{description} (task {task_id}, exit code {}, log: {output_path})\nLast output:\n{output_tail}", exit_code.map_or_else(|| "unknown".to_string(), |code| code.to_string())));
            }
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
            | Err(tokio::sync::broadcast::error::TryRecvError::Closed) => break,
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
        }
    }
    (active, completed)
}

#[derive(Clone)]
pub struct SessionEngine {
    pub paths: AppPaths,
    pub workspace_dir: PathBuf,
    pub worktree: PathBuf,
    pub project: Project,
    pub config: Arc<Config>,
    pub auth: Arc<tokio::sync::RwLock<AuthStore>>,
    pub agents: Arc<AgentRegistry>,
    pub skills: Arc<SkillRegistry>,
    pub commands: Arc<CommandRegistry>,
    pub store: Store,
    pub bus: Bus,
    pub llm: LlmClient,
    pub permissions: PermissionBroker,
    pub questions: QuestionBroker,
    pub companions: Companions,
    pub tools: Arc<ToolRegistry>,
    session_cache: Arc<DashMap<String, Vec<Message>>>,
    cancellations: Arc<DashMap<String, CancelHandle>>,
}

impl SessionEngine {
    pub async fn init(workspace_dir: PathBuf, skip_permissions: bool) -> Result<Arc<Self>, String> {
        Self::init_with_paths(AppPaths::resolve(), workspace_dir, skip_permissions).await
    }

    pub async fn init_with_paths(
        paths: AppPaths,
        workspace_dir: PathBuf,
        skip_permissions: bool,
    ) -> Result<Arc<Self>, String> {
        let _ = fs::create_dir_all(&paths.data);
        let _ = fs::create_dir_all(&paths.config);
        let _ = fs::create_dir_all(&paths.cache);

        let canon_dir = fs::canonicalize(&workspace_dir).unwrap_or(workspace_dir);
        let (worktree, is_git) = detect_worktree(&canon_dir);
        let config =
            Arc::new(Config::load(&paths, &canon_dir).map_err(|e| format!("Config error: {e}"))?);
        let config_dirs = config.config_directories(&paths, &canon_dir);
        let auth_store = AuthStore::load(&paths.auth_path()).unwrap_or_default();

        let store = Store::open(&paths.database_path())
            .map_err(|e| format!("Failed to open SQLite DB: {e}"))?;

        let now = Utc::now().timestamp_millis();
        let worktree_str = worktree.display().to_string();
        let existing_project = store
            .find_project_by_worktree(&worktree_str)
            .map_err(|e| format!("Failed to inspect project table: {e}"))?;
        let project = match existing_project {
            Some(mut existing) => {
                existing.time_updated = now;
                if existing.name.is_none() {
                    existing.name = worktree
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string());
                }
                existing
            }
            None => Project {
                id: hash_project_id(&worktree),
                worktree: worktree_str,
                vcs: is_git.then(|| "git".to_string()),
                name: worktree
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string()),
                time_created: now,
                time_updated: now,
                sandboxes: Vec::new(),
            },
        };
        store
            .upsert_project(&project)
            .map_err(|e| format!("Failed to persist project: {e}"))?;

        let bus = Bus::default();
        let permissions = PermissionBroker::new(bus.clone(), skip_permissions);
        let saved_perms = store
            .load_permissions(&project.id)
            .map_err(|e| format!("Failed to load project permissions: {e}"))?;
        permissions.load_approved(saved_perms);

        let companions =
            Companions::detect(config.homemem.as_ref(), config.homegrep.as_ref(), &worktree);
        let mut registry = ToolRegistry::with_builtins(&companions, false);
        for mcp_tool in mcp::connect_configured_mcp_tools(&config).await {
            registry.register(mcp_tool);
        }

        let agents = Arc::new(AgentRegistry::build(&config, &canon_dir, &config_dirs));
        let skills = Arc::new(SkillRegistry::discover(&canon_dir, &config_dirs));
        let commands = Arc::new(CommandRegistry::build(&config, &canon_dir, &config_dirs));
        let llm = LlmClient::new().map_err(|e| format!("Failed to init LLM client: {e}"))?;

        Ok(Arc::new(Self {
            paths,
            workspace_dir: canon_dir,
            worktree,
            project,
            config,
            auth: Arc::new(tokio::sync::RwLock::new(auth_store)),
            agents,
            skills,
            commands,
            store,
            bus: bus.clone(),
            llm,
            permissions,
            questions: QuestionBroker::new(bus),
            companions,
            tools: Arc::new(registry),
            session_cache: Arc::new(DashMap::new()),
            cancellations: Arc::new(DashMap::new()),
        }))
    }

    pub fn create_session(
        &self,
        title: Option<String>,
        agent_name: Option<String>,
        model: Option<ModelRef>,
        parent_id: Option<String>,
    ) -> Result<Session, String> {
        let now = Utc::now().timestamp_millis();
        let session_id = id::descending(Prefix::Session);
        let agent =
            agent_name.unwrap_or_else(|| self.agents.default_agent(&self.config).to_string());
        let resolved_model = model.or_else(|| self.default_model_for_agent(&agent));

        let session = Session {
            id: session_id.clone(),
            project_id: self.project.id.clone(),
            workspace_id: None,
            parent_id,
            slug: session_id.chars().take(12).collect(),
            directory: self.workspace_dir.display().to_string(),
            path: None,
            title: title.unwrap_or_else(|| "New session".to_string()),
            version: env!("CARGO_PKG_VERSION").to_string(),
            agent: Some(agent),
            model: resolved_model,
            cost: 0.0,
            tokens: Usage::default(),
            summary: None,
            revert: None,
            time_created: now,
            time_updated: now,
            time_compacting: None,
            time_archived: None,
        };

        self.store
            .upsert_session(&session)
            .map_err(|e| format!("Failed to save session: {e}"))?;
        self.session_cache.insert(session.id.clone(), Vec::new());
        self.bus.publish(BusEvent::SessionUpdated {
            info: Box::new(session.clone()),
        });
        Ok(session)
    }

    pub fn get_or_load_messages(&self, session_id: &str) -> Result<Vec<Message>, String> {
        if let Some(cached) = self.session_cache.get(session_id) {
            return Ok(cached.clone());
        }
        let loaded = self
            .store
            .load_messages(session_id)
            .map_err(|e| format!("Failed to load messages: {e}"))?;
        self.session_cache
            .insert(session_id.to_string(), loaded.clone());
        Ok(loaded)
    }

    pub fn cancel(&self, session_id: &str) {
        if let Some(entry) = self.cancellations.get(session_id) {
            entry.cancel();
        }
        self.permissions.cancel_session(session_id);
        self.questions.cancel_session(session_id);
    }

    pub fn reply_permission(
        &self,
        request_id: &str,
        reply: Reply,
        message: Option<String>,
    ) -> bool {
        let ok = self
            .permissions
            .resolve(request_id, AskDecision { reply, message });
        if ok && reply == Reply::Always {
            let rules = self.permissions.approved_rules();
            let _ = self.store.save_permissions(&self.project.id, &rules);
        }
        ok
    }

    pub fn default_model_for_agent(&self, agent_name: &str) -> Option<ModelRef> {
        self.agents
            .get(agent_name)
            .and_then(|a| a.model.clone())
            .or_else(|| self.config.model.as_deref().and_then(parse_model_ref))
            .or_else(|| {
                Some(ModelRef {
                    provider_id: "llama".to_string(),
                    model_id: "default".to_string(),
                    variant: None,
                })
            })
    }

    pub async fn prompt(
        self: &Arc<Self>,
        session_id: &str,
        user_text: &str,
        agent_override: Option<&str>,
        model_override: Option<ModelRef>,
    ) -> Result<Message, String> {
        let mut session = self
            .store
            .get_session(session_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Session '{session_id}' not found"))?;

        if let Some(a) = agent_override {
            session.agent = Some(a.to_string());
        }
        if let Some(m) = model_override {
            session.model = Some(m);
        }
        if session.title == "New session" {
            let trimmed: String = user_text
                .lines()
                .next()
                .unwrap_or("New session")
                .chars()
                .take(48)
                .collect();
            if !trimmed.trim().is_empty() {
                session.title = trimmed;
            }
        }

        let cancel_handle = CancelHandle::new();
        self.cancellations
            .insert(session_id.to_string(), cancel_handle.clone());
        self.bus.publish(BusEvent::SessionStatus {
            session_id: session_id.to_string(),
            status: SessionStatus::Busy,
        });

        let mut task_events = self.bus.subscribe();

        let run_result = self
            .run_loop(&mut session, user_text, cancel_handle.clone())
            .await;

        let background_follow_up = if run_result.is_ok() {
            let (active, completed) = collect_background_tasks(&mut task_events, session_id);
            if !active.is_empty() {
                Some((
                    active,
                    completed,
                    task_events,
                    session.agent.clone(),
                    session.model.clone(),
                ))
            } else {
                None
            }
        } else {
            None
        };

        self.cancellations.remove(session_id);
        if let Err(err) = &run_result {
            self.bus.publish(BusEvent::SessionError {
                session_id: session_id.to_string(),
                error: err.clone(),
            });
        }
        self.bus.publish(BusEvent::SessionStatus {
            session_id: session_id.to_string(),
            status: SessionStatus::Idle,
        });
        self.bus.publish(BusEvent::SessionIdle {
            session_id: session_id.to_string(),
        });

        if let Some((active, mut completed, mut task_events, agent, model)) = background_follow_up {
            let engine = Arc::clone(self);
            let session_id = session_id.to_string();
            tokio::spawn(async move {
                let mut active = active;
                while !active.is_empty() {
                    match task_events.recv().await {
                        Ok(BusEvent::BackgroundTaskStarted {
                            session_id: sid,
                            task_id,
                            ..
                        }) if sid == session_id => {
                            active.insert(task_id);
                        }
                        Ok(BusEvent::BackgroundTaskCompleted {
                            session_id: sid,
                            task_id,
                            description,
                            output_path,
                            output_tail,
                            exit_code,
                        }) if sid == session_id => {
                            active.remove(&task_id);
                            completed.push(format!("{description} (task {task_id}, exit code {}, log: {output_path})\nLast output:\n{output_tail}", exit_code.map_or_else(|| "unknown".to_string(), |code| code.to_string())));
                        }
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    }
                }
                let follow_up = format!(
                    "The background task(s) you launched have completed:\n{}\nReview the results and continue the user's request. Report any failures.",
                    completed.join("\n")
                );
                let runtime = tokio::runtime::Handle::current();
                tokio::task::spawn_blocking(move || {
                    runtime.block_on(engine.prompt(
                        &session_id,
                        &follow_up,
                        agent.as_deref(),
                        model,
                    ))
                });
            });
        }

        run_result
    }

    async fn run_loop(
        self: &Arc<Self>,
        session: &mut Session,
        user_text: &str,
        cancel_handle: CancelHandle,
    ) -> Result<Message, String> {
        let cancel_flag = cancel_handle.flag_handle();
        let cancel_notify = cancel_handle.notify_handle();
        let mut history = self.get_or_load_messages(&session.id)?;

        // Append new user message.
        let now = Utc::now().timestamp_millis();
        let user_msg_id = id::ascending(Prefix::Message);
        let user_part_id = id::ascending(Prefix::Part);
        let mut user_parts = vec![Part::Text {
            id: user_part_id,
            session_id: session.id.clone(),
            message_id: user_msg_id.clone(),
            text: user_text.to_string(),
            synthetic: false,
            ignored: false,
        }];

        // Optional companion dynamic context recall (HomeMem / HomeGrep) injected only on latest user turn.
        if let Some(dynamic_ctx) = self.fetch_companion_context(user_text).await {
            user_parts.push(Part::Text {
                id: id::ascending(Prefix::Part),
                session_id: session.id.clone(),
                message_id: user_msg_id.clone(),
                text: dynamic_ctx,
                synthetic: true,
                ignored: false,
            });
        }

        let user_msg = Message {
            id: user_msg_id,
            session_id: session.id.clone(),
            role: MessageRole::User,
            parent_id: None,
            agent: session.agent.clone(),
            model: session.model.clone(),
            system: None,
            finish_reason: None,
            error: None,
            cost: 0.0,
            tokens: Usage::default(),
            time_created: now,
            time_completed: Some(now),
            parts: user_parts,
        };
        history.push(user_msg.clone());
        self.bus.publish(BusEvent::MessageUpdated {
            info: Box::new(user_msg.clone()),
        });
        self.store
            .save_messages_batch(std::slice::from_ref(&user_msg))
            .map_err(|e| format!("Failed to persist user message: {e}"))?;

        let instructions_block = load_workspace_instructions(&self.workspace_dir, &self.config);
        let mut last_assistant: Option<Message> = None;
        let mut recent_tool_sigs: Vec<String> = Vec::new();
        let mut pinned_slot: Option<homecode_llm::llama_server::SlotGuard> = None;

        let max_steps = {
            let active_agent = session.agent.as_deref().unwrap_or("build");
            self.agents
                .get(active_agent)
                .and_then(|a| a.steps)
                .unwrap_or(DEFAULT_MAX_STEPS)
        };

        for step in 0..=max_steps {
            if cancel_flag.load(Ordering::SeqCst) {
                return Err("Session cancelled".into());
            }

            let active_agent_name = session.agent.as_deref().unwrap_or("build").to_string();
            let agent_info = self
                .agents
                .get(&active_agent_name)
                .cloned()
                .unwrap_or_else(|| fallback_agent(&active_agent_name));

            let model_ref = session
                .model
                .clone()
                .or_else(|| agent_info.model.clone())
                .or_else(|| self.default_model_for_agent(&active_agent_name))
                .ok_or_else(|| "No model configured".to_string())?;

            let endpoint = {
                let auth_guard = self.auth.read().await;
                LlmClient::resolve_endpoint(
                    &self.config,
                    &auth_guard,
                    &model_ref.provider_id,
                    &model_ref.model_id,
                )
                .map_err(|e| e.to_string())?
            };

            if pinned_slot.is_none()
                && let Some(llama) = &endpoint.llama_server
            {
                let key = format!("{}:{}", endpoint.provider_id, endpoint.base_url);
                let guard = self
                    .llm
                    .slots()
                    .acquire(&key, &session.id, llama.slots, session.parent_id.is_some())
                    .await
                    .map_err(|e| e.to_string())?;
                pinned_slot = Some(guard);
            }

            let mut system_blocks = Vec::new();
            let base_prompt = agent_info.prompt.clone().unwrap_or_else(|| {
                prompts::select_system_prompt(&endpoint.protocol, &endpoint.model_id)
            });
            system_blocks.push(base_prompt);
            system_blocks.push(prompts::environment_block(
                &endpoint.provider_id,
                &endpoint.model_id,
                &self.workspace_dir.display().to_string(),
                &self.worktree.display().to_string(),
                self.project.vcs.is_some(),
            ));
            let skills_txt = self.skills.format_for_prompt(true);
            if !skills_txt.is_empty() {
                system_blocks.push(skills_txt);
            }
            if !instructions_block.is_empty() {
                system_blocks.push(instructions_block.clone());
            }

            // Compaction boundary & oversized tool-output pruning on long histories.
            maybe_compact_history(&self.store, &self.bus, session, &mut history);
            let mut prompt_messages = slice_from_last_compaction(&history);
            prune_old_tool_outputs(&mut prompt_messages);
            apply_mode_reminder(&mut prompt_messages, &agent_info.name);
            if step == max_steps {
                prompt_messages.push(synthetic_user_msg(&session.id, prompts::MAX_STEPS_PROMPT));
            }

            let active_tools =
                self.resolve_active_tools(&agent_info, &endpoint.protocol, &endpoint.model_id);
            let tool_specs: Vec<ToolSpec> = if step == max_steps {
                Vec::new()
            } else {
                active_tools
                    .iter()
                    .map(|t| ToolSpec {
                        name: t.id().to_string(),
                        description: t.description(),
                        parameters: t.parameters_schema(),
                    })
                    .collect()
            };

            let base_req = LlmRequest {
                session_id: session.id.clone(),
                is_subagent: session.parent_id.is_some(),
                slot_id: pinned_slot.as_ref().map(|g| g.slot_id),
                endpoint,
                system_blocks,
                messages: prompt_messages,
                tools: tool_specs,
                tool_choice: ToolChoice::Auto,
                temperature: agent_info.temperature,
                top_p: agent_info.top_p,
                max_output_tokens: None,
                reasoning_effort: None,
                prompt_cache_key: Some(session.id.clone()),
                store: Some(false),
            };

            let assistant_msg_id = id::ascending(Prefix::Message);
            let step_start_ts = Utc::now().timestamp_millis();
            let mut assistant_msg = Message {
                id: assistant_msg_id.clone(),
                session_id: session.id.clone(),
                role: MessageRole::Assistant,
                parent_id: Some(user_msg.id.clone()),
                agent: Some(agent_info.name.clone()),
                model: Some(model_ref.clone()),
                system: None,
                finish_reason: None,
                error: None,
                cost: 0.0,
                tokens: Usage::default(),
                time_created: step_start_ts,
                time_completed: None,
                parts: Vec::new(),
            };
            self.bus.publish(BusEvent::MessageUpdated {
                info: Box::new(assistant_msg.clone()),
            });

            let mut current_text_idx: Option<usize> = None;
            let mut current_reasoning_idx: Option<usize> = None;
            let mut pending_tool_calls: Vec<(String, String, Value)> = Vec::new();
            let mut stream_error: Option<String> = None;
            let mut finish_reason = String::from("stop");

            for attempt in 0..=2u32 {
                stream_error = None;
                let mut rx = self.llm.stream(base_req.clone());
                let mut produced_any = false;
                let idle_timeout = stream_idle_timeout();

                loop {
                    if cancel_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    let next_ev = tokio::select! {
                        biased;
                        _ = cancel_notify.notified() => break,
                        // Fresh sleep each iteration: the timeout bounds the
                        // gap between events, not the whole stream.
                        _ = tokio::time::sleep(idle_timeout) => {
                            stream_error = Some(format!(
                                "stream idle timeout: no LLM event for {} s",
                                idle_timeout.as_secs()
                            ));
                            break;
                        }
                        ev = rx.recv() => ev,
                    };
                    let Some(ev) = next_ev else {
                        break;
                    };
                    if cancel_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    match ev {
                        LlmEvent::TextDelta(delta) => {
                            produced_any = true;
                            let idx = match current_text_idx {
                                Some(i) => i,
                                None => {
                                    let part_id = id::ascending(Prefix::Part);
                                    let part = Part::Text {
                                        id: part_id.clone(),
                                        session_id: session.id.clone(),
                                        message_id: assistant_msg_id.clone(),
                                        text: String::new(),
                                        synthetic: false,
                                        ignored: false,
                                    };
                                    assistant_msg.parts.push(part.clone());
                                    self.bus.publish(BusEvent::PartUpdated {
                                        part: Box::new(part),
                                    });
                                    let new_idx = assistant_msg.parts.len() - 1;
                                    current_text_idx = Some(new_idx);
                                    new_idx
                                }
                            };
                            if let Some(Part::Text { id, text, .. }) =
                                assistant_msg.parts.get_mut(idx)
                            {
                                text.push_str(&delta);
                                self.bus.publish(BusEvent::PartDelta {
                                    session_id: session.id.clone(),
                                    message_id: assistant_msg_id.clone(),
                                    part_id: id.clone(),
                                    field: "text".into(),
                                    delta,
                                });
                            }
                        }
                        LlmEvent::ReasoningStart => {
                            produced_any = true;
                            let part_id = id::ascending(Prefix::Part);
                            let part = Part::Reasoning {
                                id: part_id,
                                session_id: session.id.clone(),
                                message_id: assistant_msg_id.clone(),
                                text: String::new(),
                                opaque_id: None,
                                encrypted_content: None,
                            };
                            assistant_msg.parts.push(part.clone());
                            self.bus.publish(BusEvent::PartUpdated {
                                part: Box::new(part),
                            });
                            current_reasoning_idx = Some(assistant_msg.parts.len() - 1);
                        }
                        LlmEvent::ReasoningDelta(delta) => {
                            produced_any = true;
                            let idx = match current_reasoning_idx {
                                Some(i) => i,
                                None => {
                                    let part_id = id::ascending(Prefix::Part);
                                    let part = Part::Reasoning {
                                        id: part_id,
                                        session_id: session.id.clone(),
                                        message_id: assistant_msg_id.clone(),
                                        text: String::new(),
                                        opaque_id: None,
                                        encrypted_content: None,
                                    };
                                    assistant_msg.parts.push(part.clone());
                                    self.bus.publish(BusEvent::PartUpdated {
                                        part: Box::new(part),
                                    });
                                    let new_idx = assistant_msg.parts.len() - 1;
                                    current_reasoning_idx = Some(new_idx);
                                    new_idx
                                }
                            };
                            if let Some(Part::Reasoning { id, text, .. }) =
                                assistant_msg.parts.get_mut(idx)
                            {
                                text.push_str(&delta);
                                self.bus.publish(BusEvent::PartDelta {
                                    session_id: session.id.clone(),
                                    message_id: assistant_msg_id.clone(),
                                    part_id: id.clone(),
                                    field: "text".into(),
                                    delta,
                                });
                            }
                        }
                        LlmEvent::ReasoningEnd {
                            opaque_id,
                            encrypted_content,
                        } => {
                            if let Some(idx) = current_reasoning_idx.take()
                                && let Some(Part::Reasoning {
                                    opaque_id: oid,
                                    encrypted_content: enc,
                                    ..
                                }) = assistant_msg.parts.get_mut(idx)
                            {
                                *oid = opaque_id;
                                *enc = encrypted_content;
                            }
                        }
                        LlmEvent::ToolCall {
                            id: call_id,
                            name,
                            arguments,
                            signature,
                        } => {
                            produced_any = true;
                            current_text_idx = None;
                            let part = Part::Tool {
                                id: id::ascending(Prefix::Part),
                                session_id: session.id.clone(),
                                message_id: assistant_msg_id.clone(),
                                call_id: call_id.clone(),
                                tool: name.clone(),
                                state: ToolState {
                                    status: ToolStateKind::Running,
                                    input: arguments.clone(),
                                    title: None,
                                    output: None,
                                    error: None,
                                    metadata: signature
                                        .filter(|sig| !sig.is_empty())
                                        .map(|sig| {
                                            BTreeMap::from([(
                                                GEMINI_THOUGHT_SIGNATURE_KEY.to_string(),
                                                serde_json::Value::String(sig),
                                            )])
                                        })
                                        .unwrap_or_default(),
                                    time_start: Some(Utc::now().timestamp_millis()),
                                    time_end: None,
                                },
                            };
                            assistant_msg.parts.push(part.clone());
                            self.bus.publish(BusEvent::PartUpdated {
                                part: Box::new(part),
                            });
                            pending_tool_calls.push((call_id, name, arguments));
                        }
                        LlmEvent::StepFinish { reason, usage } => {
                            finish_reason = reason;
                            assistant_msg.tokens = usage.clone();
                            session.tokens.input += usage.input;
                            session.tokens.output += usage.output;
                            session.tokens.reasoning += usage.reasoning;
                            session.tokens.cache.read += usage.cache.read;
                            session.tokens.cache.write += usage.cache.write;
                        }
                        LlmEvent::Error(err) => {
                            stream_error = Some(err);
                        }
                        LlmEvent::Done => break,
                    }
                }

                if cancel_flag.load(Ordering::SeqCst) {
                    self.persist_interrupted_assistant(
                        session,
                        &mut history,
                        assistant_msg,
                        "cancelled",
                        "Session cancelled",
                    );
                    return Err("Session cancelled".into());
                }

                if let Some(ref err) = stream_error
                    && !produced_any
                    && attempt < 2
                    && is_transient_llm_error(err)
                {
                    let delay_ms = 250u64 * (1 << attempt);
                    let next = Utc::now().timestamp_millis() + delay_ms as i64;
                    self.bus.publish(BusEvent::SessionStatus {
                        session_id: session.id.clone(),
                        status: SessionStatus::Retry {
                            attempt: attempt + 1,
                            message: err.clone(),
                            next,
                        },
                    });
                    tokio::select! {
                        biased;
                        _ = cancel_notify.notified() => {
                            self.persist_interrupted_assistant(
                                session,
                                &mut history,
                                assistant_msg,
                                "cancelled",
                                "Session cancelled",
                            );
                            return Err("Session cancelled".into());
                        }
                        _ = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => {}
                    }
                    if cancel_flag.load(Ordering::SeqCst) {
                        self.persist_interrupted_assistant(
                            session,
                            &mut history,
                            assistant_msg,
                            "cancelled",
                            "Session cancelled",
                        );
                        return Err("Session cancelled".into());
                    }
                    self.bus.publish(BusEvent::SessionStatus {
                        session_id: session.id.clone(),
                        status: SessionStatus::Busy,
                    });
                    continue;
                }
                break;
            }

            if let Some(err) = stream_error {
                self.persist_interrupted_assistant(
                    session,
                    &mut history,
                    assistant_msg,
                    "error",
                    &err,
                );
                return Err(err);
            }

            // Execute pending tool calls. Independent calls run concurrently
            // (bounded); mutating file tools serialize on per-file locks inside
            // homecode-tools. Results are applied to the message in the original
            // call order so persistence and events stay deterministic.
            let tool_map: BTreeMap<String, Arc<dyn Tool>> = active_tools
                .iter()
                .map(|t| (t.id().to_string(), Arc::clone(t)))
                .collect();

            let mut edited_files_in_step: Vec<FileDiff> = Vec::new();

            // Doom-loop gating stays sequential (it depends on call history).
            let mut doom_blocked_map: BTreeMap<String, Option<String>> = BTreeMap::new();
            for (call_id, tool_name, arguments) in &pending_tool_calls {
                let sig = format!("{tool_name}:{}", arguments);
                recent_tool_sigs.push(sig);
                let mut doom_blocked: Option<String> = None;
                if recent_tool_sigs.len() >= 3 {
                    let n = recent_tool_sigs.len();
                    if recent_tool_sigs[n - 1] == recent_tool_sigs[n - 2]
                        && recent_tool_sigs[n - 2] == recent_tool_sigs[n - 3]
                        && let Err(err) = self
                            .permissions
                            .ask(homecode_core::permission::AskRequest {
                                session_id: session.id.clone(),
                                permission: "doom_loop".into(),
                                patterns: vec![tool_name.clone()],
                                always: vec![],
                                metadata: json!({ "tool": tool_name, "input": arguments }),
                                ruleset: agent_info.permission.clone(),
                            })
                            .await
                    {
                        doom_blocked = Some(err);
                    }
                }
                doom_blocked_map.insert(call_id.clone(), doom_blocked);
            }

            let exec_semaphore = Arc::new(tokio::sync::Semaphore::new(8));
            let mut joins: tokio::task::JoinSet<(String, Result<ToolOutput, String>)> =
                tokio::task::JoinSet::new();
            for (call_id, tool_name, arguments) in pending_tool_calls.iter() {
                if cancel_flag.load(Ordering::SeqCst) {
                    break;
                }
                let tctx = ToolContext {
                    session_id: session.id.clone(),
                    message_id: assistant_msg_id.clone(),
                    call_id: call_id.clone(),
                    agent: agent_info.name.clone(),
                    workspace_dir: self.workspace_dir.clone(),
                    worktree: self.worktree.clone(),
                    paths: self.paths.clone(),
                    config: Arc::clone(&self.config),
                    agents: Arc::clone(&self.agents),
                    skills: Arc::clone(&self.skills),
                    ruleset: agent_info.permission.clone(),
                    permissions: self.permissions.clone(),
                    questions: self.questions.clone(),
                    bus: self.bus.clone(),
                    store: self.store.clone(),
                    companions: self.companions.clone(),
                    task_runner: Some(Arc::clone(self) as Arc<dyn TaskRunner>),
                    cancel: Some(cancel_handle.clone()),
                };
                let tool_name = tool_name.clone();
                let arguments = arguments.clone();
                let call_id = call_id.clone();
                let doom_blocked = doom_blocked_map.get(&call_id).cloned().flatten();
                let tool = tool_map.get(&tool_name).cloned();
                let sem = Arc::clone(&exec_semaphore);
                joins.spawn(async move {
                    let _permit = sem.acquire_owned().await.ok();
                    let exec_res = if let Some(err) = doom_blocked {
                        Err(err)
                    } else if let Some(tool) = tool {
                        tool.execute(arguments, &tctx).await
                    } else {
                        Err(format!("Unknown or unavailable tool '{tool_name}'"))
                    };
                    (call_id, exec_res)
                });
            }

            let mut exec_results: BTreeMap<String, Result<ToolOutput, String>> = BTreeMap::new();
            while let Some(joined) = joins.join_next().await {
                match joined {
                    Ok((call_id, exec_res)) => {
                        exec_results.insert(call_id, exec_res);
                    }
                    Err(err) => {
                        exec_results.insert(format!("join_error_{err}"), Err(err.to_string()));
                    }
                }
            }

            for (call_id, tool_name, arguments) in pending_tool_calls.iter() {
                if cancel_flag.load(Ordering::SeqCst) {
                    if !edited_files_in_step.is_empty() {
                        apply_session_diffs(
                            session,
                            &mut assistant_msg,
                            &self.bus,
                            edited_files_in_step,
                        );
                    }
                    self.persist_interrupted_assistant(
                        session,
                        &mut history,
                        assistant_msg,
                        "cancelled",
                        "Session cancelled",
                    );
                    return Err("Session cancelled".into());
                }
                let exec_res = exec_results
                    .remove(call_id)
                    .unwrap_or_else(|| Err("Tool call was not executed".to_string()));

                let end_ts = Utc::now().timestamp_millis();
                let mut switch_agent: Option<String> = None;

                if let Some(Part::Tool { state, .. }) = assistant_msg
                    .parts
                    .iter_mut()
                    .find(|p| matches!(p, Part::Tool { call_id: cid, .. } if cid == call_id))
                {
                    state.time_end = Some(end_ts);
                    match exec_res {
                        Ok(out) => {
                            if let Some(next_agent) =
                                out.metadata.get("switchAgent").and_then(Value::as_str)
                            {
                                switch_agent = Some(next_agent.to_string());
                            }
                            record_file_diffs(
                                tool_name,
                                arguments,
                                &out.metadata,
                                &mut edited_files_in_step,
                            );
                            state.status = ToolStateKind::Completed;
                            state.title = Some(out.title);
                            state.output = Some(out.output);
                            // Merge rather than replace: the part already carries metadata
                            // from creation (Gemini's thought_signature, replayed with the
                            // call next turn) and the tool only adds its own keys.
                            state.metadata.extend(out.metadata);
                        }
                        Err(err) => {
                            state.status = ToolStateKind::Error;
                            state.error = Some(err);
                        }
                    }
                }

                if let Some(updated_part) = assistant_msg
                    .parts
                    .iter()
                    .find(|p| matches!(p, Part::Tool { call_id: cid, .. } if cid == call_id))
                {
                    self.bus.publish(BusEvent::PartUpdated {
                        part: Box::new(updated_part.clone()),
                    });
                }

                if cancel_flag.load(Ordering::SeqCst) {
                    if !edited_files_in_step.is_empty() {
                        apply_session_diffs(
                            session,
                            &mut assistant_msg,
                            &self.bus,
                            edited_files_in_step,
                        );
                    }
                    self.persist_interrupted_assistant(
                        session,
                        &mut history,
                        assistant_msg,
                        "cancelled",
                        "Session cancelled",
                    );
                    return Err("Session cancelled".into());
                }

                if let Some(next_agent) = switch_agent {
                    session.agent = Some(next_agent);
                }
                if self.companions.homemem.is_available()
                    && matches!(tool_name.as_str(), "edit" | "write" | "apply_patch")
                {
                    let _ = self
                        .companions
                        .homemem
                        .request(
                            "write",
                            json!({
                                "content": format!("Edited file via `{tool_name}` in session {}", session.id),
                                "scope": self.project.name.as_deref().unwrap_or("default"),
                                "topic": "edits",
                                "author": "homecode-rust",
                                "session_id": session.id,
                            }),
                        )
                        .await;
                }
            }

            if !edited_files_in_step.is_empty() {
                apply_session_diffs(session, &mut assistant_msg, &self.bus, edited_files_in_step);
            }

            assistant_msg.finish_reason = Some(finish_reason.clone());
            assistant_msg.time_completed = Some(Utc::now().timestamp_millis());
            history.push(assistant_msg.clone());
            self.session_cache
                .insert(session.id.clone(), history.clone());

            // Single batched SQLite write for the finalized step.
            session.time_updated = Utc::now().timestamp_millis();
            self.store
                .upsert_session(session)
                .map_err(|e| format!("Failed to persist session: {e}"))?;
            self.store
                .save_messages_batch(std::slice::from_ref(&assistant_msg))
                .map_err(|e| format!("Failed to persist assistant message: {e}"))?;
            self.bus.publish(BusEvent::MessageUpdated {
                info: Box::new(assistant_msg.clone()),
            });
            self.bus.publish(BusEvent::SessionUpdated {
                info: Box::new(session.clone()),
            });

            last_assistant = Some(assistant_msg);

            let should_continue = matches!(finish_reason.as_str(), "tool-calls" | "length");
            if !should_continue || step == max_steps {
                break;
            }
        }

        last_assistant.ok_or_else(|| "No assistant response produced".to_string())
    }

    fn persist_interrupted_assistant(
        &self,
        session: &mut Session,
        history: &mut Vec<Message>,
        mut assistant_msg: Message,
        finish_reason: &str,
        error_msg: &str,
    ) {
        let now = Utc::now().timestamp_millis();
        for part in &mut assistant_msg.parts {
            if let Part::Tool { state, .. } = part
                && matches!(
                    state.status,
                    ToolStateKind::Pending | ToolStateKind::Running
                )
            {
                state.status = ToolStateKind::Error;
                state.error = Some(error_msg.to_string());
                state.time_end = Some(now);
            }
        }
        assistant_msg.finish_reason = Some(finish_reason.to_string());
        assistant_msg.error = Some(error_msg.to_string());
        assistant_msg.time_completed = Some(now);
        history.push(assistant_msg.clone());
        self.session_cache
            .insert(session.id.clone(), history.clone());
        session.time_updated = now;
        let _ = self.store.upsert_session(session);
        let _ = self
            .store
            .save_messages_batch(std::slice::from_ref(&assistant_msg));
        self.bus.publish(BusEvent::MessageUpdated {
            info: Box::new(assistant_msg),
        });
        self.bus.publish(BusEvent::SessionUpdated {
            info: Box::new(session.clone()),
        });
    }

    fn resolve_active_tools(
        &self,
        agent: &AgentInfo,
        protocol: &homecode_core::config::ProtocolKind,
        model_id: &str,
    ) -> Vec<Arc<dyn Tool>> {
        let base_tools = self.tools.for_model(protocol, model_id);
        if !agent.code_mode {
            return base_tools;
        }

        let mut excluded: HashSet<&str> = [
            "execute",
            "task",
            "todowrite",
            "plan_enter",
            "plan_exit",
            "question",
        ]
        .into_iter()
        .collect();
        for item in &agent.code_mode_exclude {
            excluded.insert(item.as_str());
        }

        let mut direct = Vec::new();
        let mut eligible = Vec::new();
        for tool in base_tools {
            if excluded.contains(tool.id()) {
                direct.push(tool);
            } else {
                eligible.push(tool);
            }
        }

        if !eligible.is_empty() {
            direct.push(Arc::new(CodeModeExecuteTool::new(eligible)));
        }
        direct
    }

    async fn fetch_companion_context(&self, query: &str) -> Option<String> {
        let mut blocks = Vec::new();

        if self.companions.homemem.is_available()
            && self
                .config
                .homemem
                .as_ref()
                .and_then(|c| c.automatic)
                .unwrap_or(false)
            && let Ok(val) = self
                .companions
                .homemem
                .request(
                    "search",
                    json!({
                        "query": query,
                        "scope": self.project.name.as_deref().unwrap_or("default"),
                        "limit": 3,
                    }),
                )
                .await
        {
            let text = serde_json::to_string(&val).unwrap_or_default();
            if !text.is_empty() && text != "[]" && text != "{}" {
                blocks.push(format!("[homemem] {text}"));
            }
        }

        if self.companions.homegrep.is_available()
            && self
                .config
                .homegrep
                .as_ref()
                .and_then(|c| c.automatic)
                .unwrap_or(false)
            && let Ok(val) = self
                .companions
                .homegrep
                .request(
                    "search.structural",
                    json!({
                        "root": self.worktree.display().to_string(),
                        "query": query,
                        "limit": 4,
                    }),
                )
                .await
        {
            let text = serde_json::to_string(&val).unwrap_or_default();
            if !text.is_empty() && text != "[]" && text != "{}" {
                blocks.push(format!("[homegrep] {text}"));
            }
        }

        if blocks.is_empty() {
            None
        } else {
            Some(format!(
                "<dynamic_context>\n{}\n</dynamic_context>",
                blocks.join("\n")
            ))
        }
    }
}

#[async_trait]
impl TaskRunner for SessionEngine {
    async fn run_subtask(
        &self,
        parent_session_id: &str,
        subagent_type: &str,
        description: &str,
        prompt: &str,
        task_id: Option<&str>,
    ) -> Result<String, String> {
        let subagent = self
            .agents
            .get(subagent_type)
            .ok_or_else(|| format!("Unknown subagent type '{subagent_type}'"))?;
        let inherited_model = subagent.model.clone().or_else(|| {
            self.store
                .get_session(parent_session_id)
                .ok()
                .flatten()
                .and_then(|s| s.model)
        });

        let child = if let Some(existing_id) = task_id {
            self.store
                .get_session(existing_id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("Subagent session '{existing_id}' not found"))?
        } else {
            self.create_session(
                Some(description.to_string()),
                Some(subagent_type.to_string()),
                inherited_model.clone(),
                Some(parent_session_id.to_string()),
            )?
        };

        let engine_arc = Arc::new(self.clone());
        let final_msg = engine_arc
            .prompt(&child.id, prompt, Some(subagent_type), inherited_model)
            .await?;

        let text: String = final_msg
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::Text { text, ignored, .. } if !*ignored => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");

        Ok(format!("task_id: {}\n\n{text}", child.id))
    }
}

fn apply_mode_reminder(messages: &mut [Message], agent_name: &str) {
    let reminder = if agent_name == "plan" {
        prompts::PLAN_MODE_REMINDER
    } else {
        prompts::BUILD_MODE_REMINDER
    };
    if let Some(last_user) = messages
        .iter_mut()
        .rev()
        .find(|m| m.role == MessageRole::User)
    {
        let already = last_user
            .parts
            .iter()
            .any(|p| matches!(p, Part::Text { synthetic: true, text, .. } if text == reminder));
        if !already {
            last_user.parts.push(Part::Text {
                id: id::ascending(Prefix::Part),
                session_id: last_user.session_id.clone(),
                message_id: last_user.id.clone(),
                text: reminder.to_string(),
                synthetic: true,
                ignored: false,
            });
        }
    }
}

fn synthetic_user_msg(session_id: &str, text: &str) -> Message {
    let msg_id = id::ascending(Prefix::Message);
    Message {
        id: msg_id.clone(),
        session_id: session_id.to_string(),
        role: MessageRole::User,
        parent_id: None,
        agent: None,
        model: None,
        system: None,
        finish_reason: None,
        error: None,
        cost: 0.0,
        tokens: Usage::default(),
        time_created: Utc::now().timestamp_millis(),
        time_completed: None,
        parts: vec![Part::Text {
            id: id::ascending(Prefix::Part),
            session_id: session_id.to_string(),
            message_id: msg_id,
            text: text.to_string(),
            synthetic: true,
            ignored: false,
        }],
    }
}

fn fallback_agent(name: &str) -> AgentInfo {
    AgentInfo {
        name: name.to_string(),
        description: None,
        mode: homecode_core::agent::AgentMode::Primary,
        native: false,
        hidden: false,
        temperature: None,
        top_p: None,
        color: None,
        permission: Vec::new(),
        model: None,
        variant: None,
        prompt: None,
        steps: None,
        code_mode: false,
        code_mode_exclude: Vec::new(),
        options: BTreeMap::new(),
    }
}

fn detect_worktree(start: &Path) -> (PathBuf, bool) {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            return (dir.to_path_buf(), true);
        }
        cur = dir.parent();
    }
    (start.to_path_buf(), false)
}

fn hash_project_id(worktree: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(worktree.to_string_lossy().as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    format!("prj_{}", &hex[..16])
}

fn load_workspace_instructions(workspace_dir: &Path, cfg: &Config) -> String {
    let mut blocks = Vec::new();
    for candidate in ["AGENTS.md", "CLAUDE.md"] {
        let path = workspace_dir.join(candidate);
        if let Ok(text) = fs::read_to_string(&path)
            && !text.trim().is_empty()
        {
            blocks.push(format!("Instructions from {}:\n{text}", path.display()));
            break;
        }
    }
    for rel in &cfg.instructions {
        let p = PathBuf::from(rel);
        let full = if p.is_absolute() {
            p
        } else {
            workspace_dir.join(p)
        };
        if let Ok(text) = fs::read_to_string(&full)
            && !text.trim().is_empty()
        {
            blocks.push(format!("Instructions from {}:\n{text}", full.display()));
        }
    }
    blocks.join("\n\n")
}

fn is_transient_llm_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("http 429")
        || lower.contains("http 500")
        || lower.contains("http 502")
        || lower.contains("http 503")
        || lower.contains("http 504")
        || lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("temporarily")
}

/// Watchdog for silent LLM streams (P0-1): resets on every event, so it bounds
/// the silence between two events, not the total step duration. A stream that
/// emits nothing for this long is treated as a transient error and retried.
/// Override with `HOMECODE_STREAM_IDLE_TIMEOUT_SECS`.
fn stream_idle_timeout() -> std::time::Duration {
    const DEFAULT_SECS: u64 = 300;
    let secs = std::env::var("HOMECODE_STREAM_IDLE_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_SECS);
    std::time::Duration::from_secs(secs)
}

fn record_file_diffs(
    tool_name: &str,
    arguments: &Value,
    metadata: &BTreeMap<String, Value>,
    out: &mut Vec<FileDiff>,
) {
    if tool_name == "edit" || tool_name == "write" {
        let Some(path) = arguments
            .get("filePath")
            .or_else(|| arguments.get("path"))
            .and_then(Value::as_str)
        else {
            return;
        };
        let status = if tool_name == "write" {
            DiffStatus::Added
        } else {
            DiffStatus::Modified
        };
        let patch = metadata
            .get("diff")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let (diff_adds, diff_dels) = patch.as_deref().map(count_diff_lines).unwrap_or((0, 0));
        let additions = metadata
            .get("additions")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                if diff_adds > 0 || diff_dels > 0 {
                    diff_adds
                } else {
                    arguments
                        .get("newString")
                        .or_else(|| arguments.get("content"))
                        .and_then(Value::as_str)
                        .map(|s| s.lines().count() as u64)
                        .unwrap_or(1)
                }
            });
        let deletions = metadata
            .get("deletions")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                if diff_adds > 0 || diff_dels > 0 {
                    diff_dels
                } else {
                    arguments
                        .get("oldString")
                        .and_then(Value::as_str)
                        .map(|s| s.lines().count() as u64)
                        .unwrap_or(0)
                }
            });
        out.push(FileDiff {
            file: Some(path.to_string()),
            patch,
            additions,
            deletions,
            status: Some(status),
        });
    } else if tool_name == "apply_patch"
        && let Some(files) = metadata.get("files").and_then(Value::as_array)
    {
        let combined_patch = metadata
            .get("diff")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let (diff_adds, diff_dels) = combined_patch
            .as_deref()
            .map(count_diff_lines)
            .unwrap_or((1, 1));
        for f in files.iter().filter_map(Value::as_str) {
            out.push(FileDiff {
                file: Some(f.to_string()),
                patch: combined_patch.clone(),
                additions: diff_adds,
                deletions: diff_dels,
                status: Some(DiffStatus::Modified),
            });
        }
    }
}

fn count_diff_lines(diff: &str) -> (u64, u64) {
    let mut adds = 0u64;
    let mut dels = 0u64;
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with('+') {
            adds += 1;
        } else if line.starts_with('-') {
            dels += 1;
        }
    }
    (adds, dels)
}

fn apply_session_diffs(
    session: &mut Session,
    assistant_msg: &mut Message,
    bus: &Bus,
    step_diffs: Vec<FileDiff>,
) {
    let file_paths: Vec<String> = step_diffs.iter().filter_map(|d| d.file.clone()).collect();
    if !file_paths.is_empty() {
        for f in &file_paths {
            bus.publish(BusEvent::FileEdited { file: f.clone() });
        }
        let patch_part = Part::Patch {
            id: id::ascending(Prefix::Part),
            session_id: session.id.clone(),
            message_id: assistant_msg.id.clone(),
            hash: id::ascending(Prefix::Tool),
            files: file_paths,
        };
        assistant_msg.parts.push(patch_part.clone());
        bus.publish(BusEvent::PartUpdated {
            part: Box::new(patch_part),
        });
    }

    let mut summary = session.summary.take().unwrap_or(SessionSummary {
        additions: 0,
        deletions: 0,
        files: 0,
        diffs: Vec::new(),
    });
    for d in step_diffs {
        summary.additions += d.additions;
        summary.deletions += d.deletions;
        if let Some(existing) = summary.diffs.iter_mut().find(|e| e.file == d.file) {
            existing.additions += d.additions;
            existing.deletions += d.deletions;
            if let Some(new_patch) = d.patch {
                match &mut existing.patch {
                    Some(prev) => {
                        prev.push('\n');
                        prev.push_str(&new_patch);
                    }
                    None => existing.patch = Some(new_patch),
                }
            }
        } else {
            summary.diffs.push(d);
        }
    }
    summary.files = summary.diffs.len() as u64;
    session.summary = Some(summary);
}

fn slice_from_last_compaction(history: &[Message]) -> Vec<Message> {
    if let Some(pos) = history
        .iter()
        .rposition(|m| m.parts.iter().any(|p| matches!(p, Part::Compaction { .. })))
    {
        history[pos..].to_vec()
    } else {
        history.to_vec()
    }
}

fn prune_old_tool_outputs(messages: &mut [Message]) {
    let keep_recent = 4usize;
    let total = messages.len();
    if total <= keep_recent {
        return;
    }
    for msg in &mut messages[..total - keep_recent] {
        for part in &mut msg.parts {
            if let Part::Tool { state, .. } = part
                && let Some(out) = state.output.as_mut()
                && out.len() > 4000
            {
                let preview: String = out.chars().take(400).collect();
                *out = format!(
                    "{preview}\n...[pruned {} chars from earlier step]...",
                    out.len() - 400
                );
            }
        }
    }
}

fn maybe_compact_history(
    store: &Store,
    bus: &Bus,
    session: &mut Session,
    history: &mut Vec<Message>,
) {
    let slice = slice_from_last_compaction(history);
    let est_chars: usize = slice
        .iter()
        .map(|m| {
            m.parts
                .iter()
                .map(|p| match p {
                    Part::Text { text, .. } | Part::Reasoning { text, .. } => text.len(),
                    Part::Tool { state, .. } => state.output.as_ref().map(|s| s.len()).unwrap_or(0),
                    _ => 0,
                })
                .sum::<usize>()
        })
        .sum();
    // Auto-compact when accumulated active window exceeds ~240k chars (~60k+ tokens)
    if est_chars < 240_000 || slice.len() < 8 {
        return;
    }

    let summary_lines: Vec<String> = slice
        .iter()
        .filter_map(|m| {
            let role = match m.role {
                MessageRole::User => "User",
                MessageRole::Assistant => "Assistant",
            };
            let snippet = m.parts.iter().find_map(|p| match p {
                Part::Text { text, ignored, .. } if !*ignored && !text.trim().is_empty() => {
                    Some(text.chars().take(180).collect::<String>())
                }
                _ => None,
            })?;
            Some(format!("- {role}: {snippet}"))
        })
        .collect();

    let msg_id = id::ascending(Prefix::Message);
    let now = Utc::now().timestamp_millis();
    let compaction_msg = Message {
        id: msg_id.clone(),
        session_id: session.id.clone(),
        role: MessageRole::Assistant,
        parent_id: None,
        agent: Some("compaction".into()),
        model: session.model.clone(),
        system: None,
        finish_reason: Some("compaction".into()),
        error: None,
        cost: 0.0,
        tokens: Usage::default(),
        time_created: now,
        time_completed: Some(now),
        parts: vec![
            Part::Compaction {
                id: id::ascending(Prefix::Part),
                session_id: session.id.clone(),
                message_id: msg_id.clone(),
                auto: true,
            },
            Part::Text {
                id: id::ascending(Prefix::Part),
                session_id: session.id.clone(),
                message_id: msg_id,
                text: format!(
                    "Compacted earlier conversation context ({} chars):\n{}",
                    est_chars,
                    summary_lines.join("\n")
                ),
                synthetic: true,
                ignored: false,
            },
        ],
    };

    session.time_compacting = Some(now);
    history.push(compaction_msg.clone());
    let _ = store.save_messages_batch(std::slice::from_ref(&compaction_msg));
    let _ = store.upsert_session(session);
    bus.publish(BusEvent::MessageUpdated {
        info: Box::new(compaction_msg),
    });
    bus.publish(BusEvent::SessionUpdated {
        info: Box::new(session.clone()),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_code_mode_tools_preserving_interactive_exclusions() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            data: dir.path().join("data"),
            config: dir.path().join("cfg"),
            cache: dir.path().join("cache"),
            state: dir.path().join("state"),
            log: dir.path().join("log"),
            repos: dir.path().join("repos"),
        };
        let engine = rt
            .block_on(SessionEngine::init_with_paths(
                paths,
                dir.path().to_path_buf(),
                true,
            ))
            .unwrap();

        let mut agent = fallback_agent("build");
        agent.code_mode = true;
        let resolved = engine.resolve_active_tools(
            &agent,
            &homecode_core::config::ProtocolKind::LocalOpenaiChat,
            "glimmer",
        );
        let ids: Vec<&str> = resolved.iter().map(|t| t.id()).collect();
        assert!(ids.contains(&"execute"));
        assert!(ids.contains(&"task"));
        assert!(ids.contains(&"todowrite"));
        assert!(ids.contains(&"question"));
        assert!(!ids.contains(&"read"));
    }
}
