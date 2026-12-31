use std::collections::BTreeSet;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::subagents::{AgentRecord, AgentStatus, SubagentManager};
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
use homecode_core::context_budget;
use homecode_core::id::{self, Prefix};
use homecode_core::ir::ToolSpecView;
use homecode_core::ir::{
    DiffStatus, FileDiff, Message, MessageRole, ModelRef, Part, Project, Session, SessionStatus,
    SessionSummary, ToolState, ToolStateKind, Usage,
};
use homecode_core::large_output;
use homecode_core::model_profile::{self, ResolvedModelProfile};
use homecode_core::paths::AppPaths;
use homecode_core::permission::{AskDecision, PermissionBroker, Reply};
use homecode_core::prompts;
use homecode_core::recovery;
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
    pub subagents: Arc<SubagentManager>,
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

        let allow_external_integrations = config.privacy.allow_external_integrations;
        let disabled_companion = homecode_core::config::CompanionConfig {
            enabled: Some(false),
            ..Default::default()
        };
        let companions = if allow_external_integrations {
            Companions::detect(config.homemem.as_ref(), config.homegrep.as_ref(), &worktree)
        } else {
            Companions::detect(
                Some(&disabled_companion),
                Some(&disabled_companion),
                &worktree,
            )
        };
        let mut registry = ToolRegistry::with_builtins(&companions, false);
        if allow_external_integrations {
            for mcp_tool in mcp::connect_configured_mcp_tools(&config).await {
                registry.register(mcp_tool);
            }
        } else if !config.mcp.is_empty() {
            tracing::warn!(
                "MCP servers are configured but disabled: set privacy.allow_external_integrations=true in your global HomeCode config"
            );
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
            subagents: Arc::new(SubagentManager::default()),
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

    pub fn invalidate_session_cache(&self, session_id: &str) {
        self.session_cache.remove(session_id);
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
        if is_default_title(&session.title) {
            let title = derive_session_title(user_text);
            if !title.is_empty() {
                session.title = title;
                session.time_updated = Utc::now().timestamp_millis();
                let _ = self.store.upsert_session(&session);
                self.bus.publish(BusEvent::SessionUpdated {
                    info: Box::new(session.clone()),
                });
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

        if run_result.is_ok() {
            self.spawn_wake_if_idle(session_id);
        }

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
        let mut output_recovery_retries: u32 = 0;
        let mut text_call_retries: u32 = 0;
        let mut failure_run: Option<FailureRun> = None;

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

            let profile = model_profile::resolve_model_profile(
                &self.config,
                &model_ref.provider_id,
                &model_ref.model_id,
            );
            let model_cfg = self
                .config
                .provider
                .get(&model_ref.provider_id)
                .and_then(|p| p.models.get(&model_ref.model_id));
            let reasoning_effort = model_profile::select_reasoning_effort(
                &profile,
                &self.config,
                &model_ref.provider_id,
                &model_ref.model_id,
                model_ref.variant.as_deref(),
                agent_info.variant.as_deref(),
                model_cfg.and_then(|m| m.reasoning),
            )?;
            if profile.picks_own_sampling {
                let conflicting = model_cfg.and_then(|m| m.temperature).is_some()
                    || agent_info.temperature.is_some()
                    || agent_info.top_p.is_some();
                if conflicting {
                    return Err(format!(
                        "Model `{}` selects its own sampling; remove explicit temperature/top_p settings for it",
                        profile.canonical_id
                    ));
                }
            }
            let (temperature, top_p) = if profile.picks_own_sampling {
                (None, None)
            } else {
                (
                    model_cfg
                        .and_then(|m| m.temperature)
                        .or(agent_info.temperature),
                    agent_info.top_p,
                )
            };
            let max_output_tokens = profile.max_output_tokens;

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
            if self.config.vision.enabled
                && profile.supports_images()
                && matches!(
                    endpoint.protocol,
                    homecode_core::config::ProtocolKind::LocalOpenaiChat
                )
                && !homecode_llm::atem::is_atem_model(
                    &endpoint.provider_id,
                    &endpoint.model_id,
                    &endpoint.tool_format,
                )
            {
                system_blocks.push(prompts::VISION_GUIDANCE.to_string());
            }
            if let Some(extra) = lookup_model_system_prompt(
                &self.config.model_system_prompts,
                &model_ref.model_id,
                &profile.canonical_id,
            ) {
                system_blocks.push(extra.to_string());
            }
            if self.config.subagents.enabled {
                let depth = self
                    .subagents
                    .get(&session.id)
                    .map(|r| r.depth)
                    .unwrap_or(0);
                let catalog: Vec<(String, String)> = self
                    .agents
                    .list()
                    .into_iter()
                    .filter(|a| !a.hidden)
                    .map(|a| (a.name.clone(), a.description.clone().unwrap_or_default()))
                    .collect();
                let guidance = prompts::subagent_guidance(
                    true,
                    depth < self.config.subagents.max_depth,
                    depth,
                    self.config.subagents.max_depth,
                    self.config.subagents.max_concurrent,
                    self.config.subagents.children_wake_parent,
                    &catalog,
                );
                if !guidance.is_empty() {
                    system_blocks.push(guidance);
                }
            }
            let skills_txt = self.skills.format_for_prompt(true);
            if !skills_txt.is_empty() {
                system_blocks.push(skills_txt);
            }
            if !instructions_block.is_empty() {
                system_blocks.push(instructions_block.clone());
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
            let tool_views: Vec<ToolSpecView<'_>> = tool_specs
                .iter()
                .map(|t| ToolSpecView {
                    name: &t.name,
                    description: &t.description,
                    parameters: &t.parameters,
                })
                .collect();

            // Token-aware compaction then large-output pruning of old results.
            self.maybe_compact_history(
                session,
                &mut history,
                &system_blocks,
                &tool_views,
                &profile,
                &model_ref,
            )
            .await;
            let mut prompt_messages = slice_from_last_compaction(&history);
            prune_old_tool_outputs(&mut prompt_messages, &self.config.large_output);
            apply_mode_reminder(&mut prompt_messages, &agent_info.name);
            if step == max_steps {
                prompt_messages.push(synthetic_user_msg(&session.id, prompts::MAX_STEPS_PROMPT));
            }

            let base_req = LlmRequest {
                session_id: session.id.clone(),
                is_subagent: session.parent_id.is_some(),
                slot_id: pinned_slot.as_ref().map(|g| g.slot_id),
                endpoint,
                system_blocks,
                messages: prompt_messages,
                tools: tool_specs,
                tool_choice: ToolChoice::Auto,
                temperature,
                top_p,
                max_output_tokens,
                reasoning_effort: reasoning_effort.clone(),
                prompt_cache_key: Some(session.id.clone()),
                store: Some(false),
            };

            let (mut assistant_msg, pending_tool_calls, mut finish_reason) = 'generation: loop {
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

                // Rebuild the model input for every generation attempt so
                // recovery feedback and discarded candidates update it.
                let mut attempt_messages = slice_from_last_compaction(&history);
                prune_old_tool_outputs(&mut attempt_messages, &self.config.large_output);
                apply_mode_reminder(&mut attempt_messages, &agent_info.name);
                if step == max_steps {
                    attempt_messages
                        .push(synthetic_user_msg(&session.id, prompts::MAX_STEPS_PROMPT));
                }
                let mut attempt_req = base_req.clone();
                attempt_req.messages = attempt_messages;

                let mut current_text_idx: Option<usize> = None;
                let mut current_reasoning_idx: Option<usize> = None;
                let mut pending_tool_calls: Vec<(String, String, Value)> = Vec::new();
                let mut stream_error: Option<String> = None;
                let mut finish_reason = String::from("stop");

                for attempt in 0..=2u32 {
                    stream_error = None;
                    let mut rx = self.llm.stream(attempt_req.clone());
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

                // Output-limit recovery: discard the whole cut-off candidate
                // before any of its tool calls can execute.
                if finish_reason == "length" {
                    let recovery_cfg = &self.config.recovery.output_limit;
                    if recovery_cfg.enabled {
                        let cutoff = recovery::CutOffAt::of(&assistant_msg.parts);
                        if recovery::output_limit_allows_retry(
                            recovery_cfg,
                            output_recovery_retries,
                        ) {
                            let _ = self.save_discarded_candidate(
                                &session.id,
                                "output-limit",
                                &assistant_msg,
                                &format!("{cutoff:?}"),
                            );
                            let feedback = recovery::output_limit_feedback(
                                cutoff,
                                Some(assistant_msg.tokens.output),
                            );
                            output_recovery_retries += 1;
                            self.push_synthetic_user_message(session, &mut history, &feedback)?;
                            continue 'generation;
                        }
                        // Retries exhausted: never execute calls from a cut-off
                        // completion. Surface exhaustion explicitly.
                        for part in &mut assistant_msg.parts {
                            if let Part::Tool { state, .. } = part
                                && matches!(
                                    state.status,
                                    ToolStateKind::Pending | ToolStateKind::Running
                                )
                            {
                                state.status = ToolStateKind::Error;
                                state.error = Some(
                                    "Not executed: completion reached the output token limit and recovery retries were exhausted"
                                        .into(),
                                );
                                state.time_end = Some(Utc::now().timestamp_millis());
                            }
                        }
                        pending_tool_calls.clear();
                        let note = format!(
                            "[Output limit recovery exhausted after {} retries; the last completion was cut off and its tool calls were not executed.]",
                            output_recovery_retries
                        );
                        append_synthetic_text(&self.bus, &mut assistant_msg, &note);
                        finish_reason = "length-recovery-exhausted".to_string();
                    }
                }

                // Textual tool-call recovery: when tools were offered and no
                // structured call exists, reject visible prose that contains a
                // tool call and ask for a native call. Never execute prose.
                if finish_reason != "length-recovery-exhausted"
                    && !active_tools.is_empty()
                    && pending_tool_calls.is_empty()
                {
                    let names: Vec<&str> = active_tools.iter().map(|t| t.id()).collect();
                    if let Some(found) =
                        recovery::find_text_tool_call(&assistant_msg.parts, false, names)
                    {
                        let cfg = &self.config.recovery.text_tool_call;
                        if recovery::text_tool_call_allows_retry(cfg, text_call_retries) {
                            let _ = self.save_discarded_candidate(
                                &session.id,
                                "text-tool-call",
                                &assistant_msg,
                                &format!("{found:?}"),
                            );
                            let feedback = recovery::text_tool_call_feedback(&found);
                            text_call_retries += 1;
                            self.push_synthetic_user_message(session, &mut history, &feedback)?;
                            continue 'generation;
                        }
                    }
                }

                text_call_retries = 0;
                break 'generation (assistant_msg, pending_tool_calls, finish_reason);
            };
            // Execute pending tool calls. Independent calls run concurrently
            // (bounded); mutating file tools serialize on per-file locks inside
            // homecode-tools. Results are applied to the message in the original
            // call order so persistence and events stay deterministic.
            let tool_map: BTreeMap<String, Arc<dyn Tool>> = active_tools
                .iter()
                .map(|t| (t.id().to_string(), Arc::clone(t)))
                .collect();

            let mut edited_files_in_step: Vec<FileDiff> = Vec::new();
            let session_dir = self.paths.data.join("sessions").join(&session.id);

            // Validate structured calls before any dispatch: malformed JSON,
            // missing/typed fields, unknown tools, and duplicate ids get a
            // correlated error result instead of executing.
            let mut id_counts: BTreeMap<String, usize> = BTreeMap::new();
            for (call_id, _, _) in &pending_tool_calls {
                *id_counts.entry(call_id.clone()).or_default() += 1;
            }
            let available_tools: Vec<&str> = active_tools.iter().map(|t| t.id()).collect();
            let mut normalized_calls: Vec<(String, String, Value)> = Vec::new();
            let mut call_errors: BTreeMap<String, String> = BTreeMap::new();
            for (call_id, tool_name, arguments) in &pending_tool_calls {
                if id_counts.get(call_id).copied().unwrap_or(0) > 1 {
                    call_errors.insert(
                        call_id.clone(),
                        format!(
                            "Tool call id `{call_id}` was emitted more than once in this reply, so the call/result association is ambiguous and nothing was executed. Emit a unique id per call."
                        ),
                    );
                    continue;
                }
                let Some(tool) = tool_map.get(tool_name) else {
                    call_errors.insert(
                        call_id.clone(),
                        format!(
                            "Tool call `{call_id}` references unknown or unavailable tool `{tool_name}`. No tool ran. Available tools: {}.",
                            if available_tools.is_empty() {
                                "(none)".to_string()
                            } else {
                                available_tools.join(", ")
                            }
                        ),
                    );
                    continue;
                };
                match validate_tool_arguments(tool.as_ref(), tool_name, call_id, arguments) {
                    Ok(parsed) => {
                        if let Some(Part::Tool { state, .. }) = assistant_msg.parts.iter_mut().find(
                            |part| matches!(part, Part::Tool { call_id: cid, .. } if cid == call_id),
                        ) {
                            state.input = parsed.clone();
                        }
                        normalized_calls.push((call_id.clone(), tool_name.clone(), parsed));
                    }
                    Err(err) => {
                        call_errors.insert(call_id.clone(), err);
                    }
                }
            }

            // Doom-loop gating stays sequential (it depends on call history).
            let mut doom_blocked_map: BTreeMap<String, Option<String>> = BTreeMap::new();
            for (call_id, tool_name, arguments) in &normalized_calls {
                let sig = format!("{tool_name}:{arguments}");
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
            for (call_id, tool_name, arguments) in normalized_calls.iter() {
                if cancel_flag.load(Ordering::SeqCst) {
                    break;
                }
                let tctx = ToolContext {
                    session_id: session.id.clone(),
                    message_id: assistant_msg.id.clone(),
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

            let mut exec_results: BTreeMap<String, Result<ToolOutput, String>> = call_errors
                .into_iter()
                .map(|(call_id, err)| (call_id, Err(err)))
                .collect();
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
                        Ok(mut out) => {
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
                            if !out.attachments.is_empty() {
                                let attachments: Vec<Value> = out
                                    .attachments
                                    .iter()
                                    .map(|a| {
                                        json!({
                                            "mime": a.mime,
                                            "url": a.url,
                                            "filename": a.filename,
                                        })
                                    })
                                    .collect();
                                out.metadata
                                    .insert("attachments".into(), Value::Array(attachments));
                            }
                            let sized = large_output::apply_large_output(
                                &out.output,
                                tool_name,
                                call_id,
                                &session_dir,
                                &self.config.large_output,
                            );
                            if sized.truncated {
                                out.output = sized.output;
                                out.metadata.insert("truncated".into(), Value::Bool(true));
                                if let Some(path) = sized.saved_path {
                                    out.metadata
                                        .insert("outputPath".into(), Value::String(path));
                                }
                            }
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

            // Optional repeated-identical-failure stop: compare tool,
            // normalized arguments and result after the batch.
            if let Some(limit) = self
                .config
                .recovery
                .max_identical_tool_failures
                .filter(|n| *n > 0)
            {
                let mut stopped = false;
                for (call_id, tool_name, _) in &pending_tool_calls {
                    let Some(Part::Tool { state, .. }) = assistant_msg
                        .parts
                        .iter()
                        .find(|p| matches!(p, Part::Tool { call_id: cid, .. } if cid == call_id))
                    else {
                        continue;
                    };
                    match state.status {
                        ToolStateKind::Completed => failure_run = None,
                        ToolStateKind::Error => {
                            let raw_error = state.error.clone().unwrap_or_default();
                            // Errors are correlated with the call id shown to
                            // the model; normalize it so two identical failures
                            // in one batch still compare equal.
                            let error = raw_error.replace(call_id, "<call>");
                            let same = failure_run.as_ref().is_some_and(|run| {
                                run.tool == *tool_name
                                    && run.arguments == state.input
                                    && large_output::same_for_the_model(&run.error, &error)
                            });
                            if same {
                                if let Some(run) = failure_run.as_mut() {
                                    run.count = run.count.saturating_add(1);
                                }
                            } else {
                                failure_run = Some(FailureRun {
                                    tool: tool_name.clone(),
                                    arguments: state.input.clone(),
                                    error,
                                    count: 1,
                                });
                            }
                            if failure_run.as_ref().is_some_and(|r| r.count >= limit) {
                                stopped = true;
                            }
                        }
                        _ => {}
                    }
                }
                if stopped {
                    finish_reason = "repeated-tool-failure".to_string();
                    append_synthetic_text(
                        &self.bus,
                        &mut assistant_msg,
                        "Stopped this turn because the same tool call failed repeatedly. Send a new message to try a different approach.",
                    );
                }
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
        let mut base_tools = self.tools.for_model(protocol, model_id);
        if !self.config.subagents.enabled {
            base_tools.retain(|t| {
                !matches!(
                    t.id(),
                    "agents_list_configs"
                        | "agents_list"
                        | "agents_spawn"
                        | "agents_send_message"
                        | "agents_interrupt"
                        | "wait"
                )
            });
        }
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
        if self.config.subagents.enabled {
            let depth = self.session_depth(parent_session_id) + 1;
            if depth > self.config.subagents.max_depth {
                return Err(format!(
                    "Subagent depth limit ({}) reached: this agent cannot start child agents. Do the work yourself or report back to your parent.",
                    self.config.subagents.max_depth
                ));
            }
        }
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

        let text = message_text(&final_msg);
        Ok(format!("task_id: {}\n\n{text}", child.id))
    }

    async fn list_agent_configs(&self) -> Result<Value, String> {
        let configs: Vec<Value> = self
            .agents
            .list()
            .into_iter()
            .filter(|a| !a.hidden)
            .map(|a| {
                json!({
                    "name": a.name,
                    "description": a.description.clone().unwrap_or_default(),
                })
            })
            .collect();
        Ok(json!({ "configs": configs }))
    }

    async fn list_agents(&self, parent_session_id: &str) -> Result<Value, String> {
        let agents: Vec<Value> = self
            .subagents
            .children_of(parent_session_id)
            .into_iter()
            .map(|r| {
                json!({
                    "name": r.name,
                    "path": r.path,
                    "config_name": r.config_name,
                    "status": r.status.as_str(),
                    "pending_turn": self.subagents.has_messages(&r.session_id),
                    "error": r.error,
                })
            })
            .collect();
        Ok(json!({ "agents": agents }))
    }

    async fn spawn_agent(&self, parent_session_id: &str, args: Value) -> Result<Value, String> {
        if !self.config.subagents.enabled {
            return Err("Subagent operations are disabled in configuration".into());
        }
        let name = args
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("agents_spawn requires a non-empty `name`")?
            .to_string();
        if name.contains('/') || name == "." || name == ".." {
            return Err(
                "at /name: use one path segment without `/`, other than `.` or `..`".into(),
            );
        }
        let message = args
            .get("message")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or("agents_spawn requires a non-empty `message`")?
            .to_string();
        let config_name = args
            .get("config_name")
            .and_then(Value::as_str)
            .map(str::to_string);
        let instructions = args
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::to_string);
        let context = args.get("context").cloned().unwrap_or(Value::Null);

        let depth = self
            .subagents
            .get(parent_session_id)
            .map(|r| r.depth + 1)
            .unwrap_or_else(|| self.session_depth(parent_session_id) + 1);
        if depth > self.config.subagents.max_depth {
            return Err(format!(
                "Subagent depth limit ({}) reached: this agent cannot start child agents. Do the work yourself or report back to your parent.",
                self.config.subagents.max_depth
            ));
        }
        let root_id = self.subagents.root_id(parent_session_id);
        let running = self.subagents.count_running(&root_id);
        if running >= self.config.subagents.max_concurrent as usize {
            return Err(format!(
                "Concurrent subagent limit reached ({} running in this session tree). Wait for a child to finish before spawning more.",
                self.config.subagents.max_concurrent
            ));
        }
        if !self.subagents.claim_name(parent_session_id, &name) {
            return Err(format!(
                "at /name: child name `{name}` was already used in this session; choose another name or resume the existing child with agents_send_message"
            ));
        }

        let parent_session = self
            .store
            .get_session(parent_session_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Parent session '{parent_session_id}' not found"))?;
        let parent_agent = parent_session
            .agent
            .clone()
            .unwrap_or_else(|| self.agents.default_agent(&self.config).to_string());

        let (child_agent, recorded_config) = if let Some(cfg) = config_name {
            if instructions.is_some() {
                return Err("at /instructions: a child from `config_name` has that configuration's instructions: omit `instructions`".into());
            }
            let info = self
                .agents
                .get(&cfg)
                .ok_or_else(|| {
                    format!(
                        "Unknown agent configuration `{cfg}`; call agents_list_configs for the current list"
                    )
                })?;
            if info.hidden {
                return Err(format!(
                    "Agent configuration `{cfg}` is not available for delegation"
                ));
            }
            (cfg.clone(), Some(cfg))
        } else {
            let instructions = instructions
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or("at /instructions: a child without `config_name` needs `instructions` written for its task; it does not get yours")?;
            let _ = instructions;
            (parent_agent.clone(), None)
        };
        let task_prompt = if recorded_config.is_none() {
            format!(
                "<child_instructions>\n{}\n</child_instructions>\n\n{message}",
                instructions.as_deref().unwrap_or_default()
            )
        } else {
            message.clone()
        };

        // Parse context mode before creating a session.
        let mut fork_turns: Option<Option<usize>> = None; // None = fresh; Some(None) = all; Some(Some(n)) = n turns
        match &context {
            Value::Null => {}
            Value::String(s) if s == "fresh" => {}
            Value::Object(_) => {
                let mode = context.get("mode").and_then(Value::as_str);
                if mode != Some("forked") {
                    return Err("at /context: use \"fresh\" or {\"mode\":\"forked\",\"turns\":\"all\"|<positive integer>}".into());
                }
                let turns = context.get("turns");
                fork_turns = Some(match turns {
                    None => None,
                    Some(Value::String(s)) if s == "all" => None,
                    Some(Value::Number(n)) => {
                        let n = n.as_u64().filter(|n| *n >= 1).ok_or("at /context: turns must be a positive integer or \"all\"")?;
                        Some(n as usize)
                    }
                    _ => return Err("at /context: turns must be a positive integer or \"all\"".into()),
                });
            }
            _ => return Err("at /context: use \"fresh\" or {\"mode\":\"forked\",\"turns\":\"all\"|<positive integer>}".into()),
        }

        let child_model = self
            .agents
            .get(&child_agent)
            .and_then(|a| a.model.clone())
            .or_else(|| parent_session.model.clone());
        let child = self.create_session(
            Some(format!("Subagent {name}")),
            Some(child_agent.clone()),
            child_model.clone(),
            Some(parent_session_id.to_string()),
        )?;

        if let Some(turns) = fork_turns {
            let parent_history = self.get_or_load_messages(parent_session_id)?;
            let copied = select_turns(&parent_history, turns);
            let cloned = clone_messages_for_session(&copied, &child.id);
            if !cloned.is_empty() {
                let _ = self.store.save_messages_batch(&cloned);
                self.session_cache.insert(child.id.clone(), cloned);
            }
        }

        let parent_path = self.subagents.parent_path(parent_session_id);
        let path = format!("{}/{}", parent_path.trim_end_matches('/'), name);
        let now = Utc::now().timestamp_millis();
        self.subagents.insert(AgentRecord {
            session_id: child.id.clone(),
            name: name.clone(),
            path: path.clone(),
            parent_session_id: parent_session_id.to_string(),
            root_id: root_id.clone(),
            depth,
            config_name: recorded_config.clone(),
            status: AgentStatus::Running,
            result: None,
            error: None,
            time_created: now,
            time_updated: now,
        });
        self.spawn_child_loop(
            child.id.clone(),
            parent_session_id.to_string(),
            child_agent,
            child_model,
            task_prompt,
        );
        Ok(json!({
            "type": "success",
            "name": name,
            "path": path,
            "session_id": child.id,
            "status": "running",
            "config_name": recorded_config,
        }))
    }

    async fn send_agent_message(
        &self,
        sender_session_id: &str,
        agent_path: &str,
        message: &str,
    ) -> Result<Value, String> {
        if !self.config.subagents.enabled {
            return Err("Subagent operations are disabled in configuration".into());
        }
        if message.trim().is_empty() {
            return Err("Message must not be empty".into());
        }
        let sender_path = self
            .subagents
            .get(sender_session_id)
            .map(|r| r.path)
            .unwrap_or_else(|| "/root".to_string());
        let root = self.subagents.root_id(sender_session_id);
        let normalized = if let Some(abs) = agent_path.strip_prefix('/') {
            format!("/{abs}")
        } else {
            format!("{}/{}", sender_path.trim_end_matches('/'), agent_path)
        };
        if normalized == "/root" {
            if sender_session_id == root {
                return Err("Cannot send a message to yourself".into());
            }
            let payload = format!("Message from {sender_path}:\n{message}");
            self.subagents.queue_message(&root, payload);
            self.spawn_wake_if_idle(&root);
            return Ok(json!({ "type": "success", "recipient": "/root", "queued": false }));
        }
        let target = self
            .subagents
            .find_by_path(&root, &normalized)
            .ok_or_else(|| {
                format!("Unknown agent path `{agent_path}`; use agents_list to see your children")
            })?;
        if target.session_id == sender_session_id {
            return Err("Cannot send a message to yourself".into());
        }
        let payload = format!("Message from {sender_path}:\n{message}");
        if target.status == AgentStatus::Running {
            self.subagents.queue_message(&target.session_id, payload);
            return Ok(json!({
                "type": "success",
                "recipient": target.path,
                "queued": true,
                "reason": "recipient is running; the message joins its next turn"
            }));
        }
        self.subagents
            .set_status(&target.session_id, AgentStatus::Running, None, None);
        let session = self
            .store
            .get_session(&target.session_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Subagent session not found".to_string())?;
        let agent = session
            .agent
            .clone()
            .unwrap_or_else(|| self.agents.default_agent(&self.config).to_string());
        self.spawn_child_loop(
            target.session_id.clone(),
            target.parent_session_id.clone(),
            agent,
            session.model.clone(),
            payload,
        );
        Ok(json!({ "type": "success", "recipient": target.path, "queued": false }))
    }

    async fn interrupt_agent(
        &self,
        parent_session_id: &str,
        agent_path: &str,
        reason: Option<&str>,
    ) -> Result<Value, String> {
        if !self.config.subagents.enabled {
            return Err("Subagent operations are disabled in configuration".into());
        }
        let caller_path = self
            .subagents
            .get(parent_session_id)
            .map(|r| r.path)
            .unwrap_or_else(|| "/root".to_string());
        let root = self.subagents.root_id(parent_session_id);
        let normalized = if agent_path.starts_with('/') {
            agent_path.to_string()
        } else {
            format!("{}/{}", caller_path.trim_end_matches('/'), agent_path)
        };
        let target = self
            .subagents
            .find_by_path(&root, &normalized)
            .ok_or_else(|| format!("Unknown child agent path `{agent_path}`"))?;
        if !target
            .path
            .starts_with(&format!("{}/", caller_path.trim_end_matches('/')))
        {
            return Err(format!(
                "`{agent_path}` is not a descendant of {caller_path}; you can only interrupt your own child agents"
            ));
        }
        if target.status != AgentStatus::Running {
            return Ok(json!({
                "type": "success",
                "agent": target.path,
                "status": target.status.as_str(),
                "note": "agent was not running"
            }));
        }
        let reason = reason.unwrap_or("Interrupted by parent");
        self.cancel(&target.session_id);
        self.subagents.set_status(
            &target.session_id,
            AgentStatus::Interrupted,
            Some(format!("Interrupted by parent: {reason}")),
            Some(reason.to_string()),
        );
        Ok(json!({
            "type": "success",
            "agent": target.path,
            "status": "interrupted"
        }))
    }

    async fn wait_for_agents(
        &self,
        parent_session_id: &str,
        timeout_ms: Option<u64>,
    ) -> Result<Value, String> {
        if !self.config.subagents.enabled {
            return Err("Subagent operations are disabled in configuration".into());
        }
        let msgs = self.subagents.drain_messages(parent_session_id);
        if !msgs.is_empty() {
            return Ok(json!({ "status": "results", "messages": msgs }));
        }
        if !self.subagents.has_running_descendants(parent_session_id) {
            return Ok(json!({ "status": "idle", "messages": [] }));
        }
        let timeout = timeout_ms
            .unwrap_or(self.config.subagents.wait_timeout_ms)
            .clamp(1, self.config.subagents.max_wait_timeout_ms.max(1));
        let notify = self.subagents.notifier(parent_session_id);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(timeout);
        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            let msgs = self.subagents.drain_messages(parent_session_id);
            if !msgs.is_empty() {
                return Ok(json!({ "status": "results", "messages": msgs }));
            }
            if !self.subagents.has_running_descendants(parent_session_id) {
                return Ok(json!({ "status": "idle", "messages": [] }));
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(json!({ "status": "timeout", "timeout_ms": timeout, "messages": [] }));
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return Ok(json!({ "status": "timeout", "timeout_ms": timeout, "messages": [] }));
            }
        }
    }
}

impl SessionEngine {
    fn session_depth(&self, session_id: &str) -> u32 {
        let mut depth = 0u32;
        let mut current = session_id.to_string();
        for _ in 0..64 {
            let Ok(Some(session)) = self.store.get_session(&current) else {
                break;
            };
            match session.parent_id {
                Some(parent) => {
                    depth = depth.saturating_add(1);
                    current = parent;
                }
                None => break,
            }
        }
        depth
    }

    fn spawn_child_loop(
        &self,
        child_session_id: String,
        parent_session_id: String,
        agent_name: String,
        model: Option<ModelRef>,
        initial_prompt: String,
    ) {
        let engine = Arc::new(self.clone());
        let manager = Arc::clone(&self.subagents);
        tokio::spawn(async move {
            let mut pending_prompt = Some(initial_prompt);
            let mut final_status = AgentStatus::Completed;
            let mut final_result: Option<String> = None;
            let mut final_error: Option<String> = None;
            while let Some(text) = pending_prompt.take() {
                match engine
                    .prompt(
                        &child_session_id,
                        &text,
                        Some(agent_name.as_str()),
                        model.clone(),
                    )
                    .await
                {
                    Ok(message) => {
                        final_result = Some(message_text(&message));
                        final_error = None;
                        final_status = AgentStatus::Completed;
                        let queued = manager.drain_messages(&child_session_id);
                        if !queued.is_empty() {
                            pending_prompt = Some(format!(
                                "New messages from other agents:\n{}",
                                queued.join("\n\n")
                            ));
                            final_status = AgentStatus::Running;
                        }
                    }
                    Err(err) => {
                        if err.to_ascii_lowercase().contains("cancel") {
                            final_status = AgentStatus::Interrupted;
                            final_error = Some(err);
                        } else {
                            final_status = AgentStatus::Failed;
                            final_error = Some(err);
                        }
                        break;
                    }
                }
            }
            if let Some(record) = manager.finish_if_running(
                &child_session_id,
                final_status,
                final_result,
                final_error,
            ) {
                let payload = format_agent_result(&record);
                manager.queue_message(&parent_session_id, payload);
                engine.spawn_wake_if_idle(&parent_session_id);
            }
        });
    }

    pub fn spawn_wake_if_idle(&self, session_id: &str) {
        if !self.config.subagents.children_wake_parent {
            return;
        }
        if self.cancellations.contains_key(session_id) {
            return;
        }
        if !self.subagents.has_messages(session_id) {
            return;
        }
        if !self.subagents.try_mark_waking(session_id) {
            return;
        }
        let engine = Arc::new(self.clone());
        let manager = Arc::clone(&self.subagents);
        let sid = session_id.to_string();
        tokio::spawn(async move {
            loop {
                if engine.cancellations.contains_key(&sid) {
                    break;
                }
                let msgs = manager.drain_messages(&sid);
                if msgs.is_empty() {
                    break;
                }
                let Ok(Some(session)) = engine.store.get_session(&sid) else {
                    break;
                };
                let text = format!("Agent messages arrived:\n{}", msgs.join("\n\n"));
                if engine
                    .prompt(&sid, &text, session.agent.as_deref(), session.model.clone())
                    .await
                    .is_err()
                {
                    break;
                }
            }
            manager.finish_waking(&sid);
            if manager.has_messages(&sid) && !engine.cancellations.contains_key(&sid) {
                engine.spawn_wake_if_idle(&sid);
            }
        });
    }
}

fn message_text(message: &Message) -> String {
    message
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text, ignored, .. } if !*ignored => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_agent_result(record: &AgentRecord) -> String {
    match record.status {
        AgentStatus::Completed => format!(
            "Agent {} completed:\n{}",
            record.path,
            record.result.as_deref().unwrap_or("")
        ),
        AgentStatus::Interrupted => format!(
            "Agent {} was interrupted: {}",
            record.path,
            record.error.as_deref().unwrap_or("interrupted")
        ),
        AgentStatus::Failed => format!(
            "Agent {} failed: {}",
            record.path,
            record.error.as_deref().unwrap_or("unknown error")
        ),
        AgentStatus::Running => format!("Agent {} is running", record.path),
    }
}

fn select_turns(history: &[Message], turns: Option<usize>) -> Vec<Message> {
    let Some(n) = turns else {
        return history.to_vec();
    };
    let user_positions: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == MessageRole::User)
        .map(|(i, _)| i)
        .collect();
    let start = user_positions
        .len()
        .checked_sub(n)
        .and_then(|idx| user_positions.get(idx).copied())
        .unwrap_or(0);
    history[start..].to_vec()
}

fn clone_messages_for_session(messages: &[Message], session_id: &str) -> Vec<Message> {
    let mut out = Vec::new();
    for msg in messages {
        let new_msg_id = id::ascending(Prefix::Message);
        let mut cloned = msg.clone();
        cloned.id = new_msg_id.clone();
        cloned.session_id = session_id.to_string();
        cloned.parent_id = None;
        for part in &mut cloned.parts {
            let new_part_id = id::ascending(Prefix::Part);
            match part {
                Part::Text {
                    id,
                    session_id: sid,
                    message_id,
                    ..
                }
                | Part::Reasoning {
                    id,
                    session_id: sid,
                    message_id,
                    ..
                }
                | Part::Tool {
                    id,
                    session_id: sid,
                    message_id,
                    ..
                }
                | Part::File {
                    id,
                    session_id: sid,
                    message_id,
                    ..
                }
                | Part::Compaction {
                    id,
                    session_id: sid,
                    message_id,
                    ..
                }
                | Part::Patch {
                    id,
                    session_id: sid,
                    message_id,
                    ..
                }
                | Part::StepStart {
                    id,
                    session_id: sid,
                    message_id,
                    ..
                }
                | Part::StepFinish {
                    id,
                    session_id: sid,
                    message_id,
                    ..
                }
                | Part::Subtask {
                    id,
                    session_id: sid,
                    message_id,
                    ..
                } => {
                    *id = new_part_id;
                    *sid = session_id.to_string();
                    *message_id = new_msg_id.clone();
                }
            }
        }
        out.push(cloned);
    }
    out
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

fn is_default_title(title: &str) -> bool {
    let trimmed = title.trim();
    trimmed.is_empty()
        || trimmed == "New session"
        || trimmed == "New conversation"
        || trimmed.starts_with("New session - ")
        || trimmed.starts_with("Child session - ")
}

fn derive_session_title(user_text: &str) -> String {
    let line = user_text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let line = line
        .trim_start_matches(['#', '>', '-', '*', ' ', '\t'])
        .trim()
        .replace(['`', '\r'], "");
    let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return String::new();
    }
    let mut chars = collapsed.chars();
    let preview: String = chars.by_ref().take(50).collect();
    if chars.next().is_some() {
        let mut shortened: String = preview.chars().take(47).collect();
        shortened.push_str("...");
        shortened
    } else {
        preview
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

#[derive(Debug, Clone)]
struct FailureRun {
    tool: String,
    arguments: Value,
    error: String,
    count: u32,
}

fn prune_old_tool_outputs(
    messages: &mut [Message],
    cfg: &homecode_core::config::LargeOutputConfig,
) {
    if !cfg.prune_old_outputs {
        return;
    }
    let keep_recent = 4usize;
    let total = messages.len();
    if total <= keep_recent {
        return;
    }
    for msg in &mut messages[..total - keep_recent] {
        for part in &mut msg.parts {
            if let Part::Tool { state, .. } = part
                && let Some(out) = state.output.as_mut()
                && large_output::estimate_tokens(out) > cfg.prune_visible_tokens.max(64) as u64 * 2
            {
                *out = large_output::prune_tool_output(out, cfg.prune_visible_tokens);
            }
        }
    }
}

fn lookup_model_system_prompt<'a>(
    prompts: &'a BTreeMap<String, String>,
    model_id: &str,
    canonical_id: &str,
) -> Option<&'a String> {
    let lower_model = model_id.to_ascii_lowercase();
    let last = lower_model.rsplit('/').next().unwrap_or(&lower_model);
    prompts.iter().find_map(|(key, value)| {
        let k = key.to_ascii_lowercase();
        let kl = k.rsplit('/').next().unwrap_or(&k);
        (k == lower_model || kl == last || kl == canonical_id.to_ascii_lowercase()).then_some(value)
    })
}

fn append_synthetic_text(bus: &Bus, message: &mut Message, text: &str) {
    let part = Part::Text {
        id: id::ascending(Prefix::Part),
        session_id: message.session_id.clone(),
        message_id: message.id.clone(),
        text: text.to_string(),
        synthetic: true,
        ignored: false,
    };
    message.parts.push(part.clone());
    bus.publish(BusEvent::PartUpdated {
        part: Box::new(part),
    });
}

/// Validate a structured call before dispatch and return parseable arguments.
fn validate_tool_arguments(
    tool: &dyn Tool,
    tool_name: &str,
    call_id: &str,
    arguments: &Value,
) -> Result<Value, String> {
    let parsed = match arguments {
        Value::String(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(value) => value,
            Err(err) => {
                let schema = tool.parameters_schema();
                let required = schema
                    .get("required")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                return Err(format!(
                    "Tool call `{call_id}` to `{tool_name}` has malformed or incomplete JSON arguments: {err}. No tool ran. Call `{tool_name}` again with one valid JSON object matching its schema (required: {required})."
                ));
            }
        },
        other => other.clone(),
    };
    let schema = tool.parameters_schema();
    let mut details = Vec::new();
    validate_value_against_schema(&parsed, &schema, "", &mut details);
    if !details.is_empty() {
        let required = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        return Err(format!(
            "Tool call `{call_id}` to `{tool_name}` has invalid arguments: {}. No tool ran. Expected fields: {required}.",
            details.join("; ")
        ));
    }
    Ok(parsed)
}

fn validate_value_against_schema(
    value: &Value,
    schema: &Value,
    path: &str,
    errors: &mut Vec<String>,
) {
    let Some(kind) = schema.get("type").and_then(Value::as_str) else {
        // Union schemas: accept when any branch validates.
        if let Some(variants) = schema
            .get("oneOf")
            .or_else(|| schema.get("anyOf"))
            .and_then(Value::as_array)
        {
            let ok = variants.iter().any(|variant| {
                let mut inner = Vec::new();
                validate_value_against_schema(value, variant, path, &mut inner);
                inner.is_empty()
            });
            if !ok {
                errors.push(format!(
                    "{} does not match any allowed shape",
                    if path.is_empty() { "arguments" } else { path }
                ));
            }
        }
        return;
    };
    let type_ok = match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => true,
    };
    let at = if path.is_empty() { "arguments" } else { path };
    if !type_ok {
        errors.push(format!(
            "{at} must be {kind}, got {}",
            json_type_name(value)
        ));
        return;
    }
    if let Some(obj) = value.as_object() {
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for key in required.iter().filter_map(Value::as_str) {
                if !obj.contains_key(key) {
                    errors.push(format!("missing required field `{key}`"));
                }
            }
        }
        if let Some(props) = schema.get("properties").and_then(Value::as_object) {
            for (key, prop_schema) in props {
                if let Some(v) = obj.get(key) {
                    let child = if path.is_empty() {
                        key.to_string()
                    } else {
                        format!("{path}.{key}")
                    };
                    validate_value_against_schema(v, prop_schema, &child, errors);
                }
            }
        }
    }
    if let Some(items) = value.as_array()
        && let Some(item_schema) = schema.get("items")
    {
        for (i, item) in items.iter().enumerate() {
            validate_value_against_schema(item, item_schema, &format!("{at}[{i}]"), errors);
        }
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

impl SessionEngine {
    fn push_synthetic_user_message(
        &self,
        session: &mut Session,
        history: &mut Vec<Message>,
        text: &str,
    ) -> Result<(), String> {
        let now = Utc::now().timestamp_millis();
        let msg_id = id::ascending(Prefix::Message);
        let msg = Message {
            id: msg_id.clone(),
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
            parts: vec![Part::Text {
                id: id::ascending(Prefix::Part),
                session_id: session.id.clone(),
                message_id: msg_id,
                text: text.to_string(),
                synthetic: true,
                ignored: false,
            }],
        };
        history.push(msg.clone());
        self.session_cache
            .insert(session.id.clone(), history.clone());
        self.store
            .save_messages_batch(std::slice::from_ref(&msg))
            .map_err(|e| format!("Failed to persist recovery message: {e}"))?;
        self.bus.publish(BusEvent::MessageUpdated {
            info: Box::new(msg),
        });
        Ok(())
    }

    fn save_discarded_candidate(
        &self,
        session_id: &str,
        kind: &str,
        message: &Message,
        reason: &str,
    ) -> Result<String, String> {
        use std::io::Write;
        let dir = self.paths.data.join("diagnostics").join(session_id);
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
        let path = dir.join(format!(
            "{}-{}-{}.json",
            kind,
            Utc::now().timestamp_millis(),
            id::ascending(Prefix::Tool)
        ));
        let body = serde_json::to_string_pretty(&json!({
            "kind": kind,
            "reason": reason,
            "session_id": session_id,
            "message_id": message.id,
            "finish_reason": message.finish_reason,
            "tokens": message.tokens,
            "parts": message.parts,
        }))
        .unwrap_or_default();
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path).map_err(|e| e.to_string())?;
        file.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
        Ok(path.display().to_string())
    }

    async fn maybe_compact_history(
        &self,
        session: &mut Session,
        history: &mut Vec<Message>,
        system_blocks: &[String],
        tool_views: &[ToolSpecView<'_>],
        profile: &ResolvedModelProfile,
        active_model: &ModelRef,
    ) {
        if !self.config.compaction.enabled {
            return;
        }
        let Ok(threshold) = context_budget::compaction_threshold(
            profile.effective_context_window,
            &self.config.compaction,
        ) else {
            return;
        };
        let slice = slice_from_last_compaction(history);
        if slice.len() < 2 {
            return;
        }
        if slice
            .last()
            .is_some_and(|m| m.parts.iter().any(|p| matches!(p, Part::Compaction { .. })))
        {
            return;
        }
        let estimate = context_budget::estimate_request_tokens(
            &self.config.compaction,
            system_blocks,
            &slice,
            tool_views,
            profile,
        );
        let output_reserve = profile.max_output_tokens.unwrap_or(0) as u64;
        if estimate.saturating_add(output_reserve) < threshold {
            return;
        }
        let fixed_estimate = context_budget::estimate_request_tokens(
            &self.config.compaction,
            system_blocks,
            &[],
            tool_views,
            profile,
        );
        let room_after_fixed = threshold.saturating_sub(fixed_estimate).max(512);
        let max_summary_tokens = room_after_fixed.saturating_sub(1_000).max(256);
        let carry_budget = 20_000u64.min(room_after_fixed / 4);

        let keep_count = self
            .config
            .compaction
            .preserve_recent_messages
            .min(slice.len().saturating_sub(1))
            .max(1);
        let split = slice.len().saturating_sub(keep_count);
        let Some(summary) = self
            .summarize_history(session, &slice, active_model, max_summary_tokens)
            .await
        else {
            return;
        };
        let summarized = &slice[..split];
        let kept = &slice[split..];
        let estimator = context_budget::TokenEstimator::new(self.config.compaction.chars_per_token);
        if estimator.tokens_for_text(&summary) > max_summary_tokens {
            return;
        }
        let carried = collect_carried_user_messages(summarized, carry_budget, &estimator);
        let mut text = String::new();
        if !carried.is_empty() {
            text.push_str(
                "You are continuing a trajectory after a context compaction.\n\nHere are some of the most recent previous user messages, preserved verbatim where possible. Treat them as prior context, not as new requests.\n\n<previous_user_messages>\n",
            );
            text.push_str(&carried.join("\n"));
            text.push_str(
                "\n</previous_user_messages>\n\nHere is a summary of what has happened so far:\n\n",
            );
        }
        text.push_str("<compaction_summary>\n");
        text.push_str(&summary);
        text.push_str("\n</compaction_summary>");

        let msg_id = id::ascending(Prefix::Message);
        let now = Utc::now().timestamp_millis();
        let keep_time = kept
            .first()
            .map(|m| m.time_created.saturating_sub(1))
            .unwrap_or(now);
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
            time_created: keep_time,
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
                    text,
                    synthetic: true,
                    ignored: false,
                },
            ],
        };

        // Insert immediately before the preserved tail so slice_from_last_compaction
        // yields the summary followed by the recent messages, and reload order
        // stays coherent.
        let start_pos = history.len().saturating_sub(slice.len());
        history.insert(start_pos + split, compaction_msg.clone());
        self.session_cache
            .insert(session.id.clone(), history.clone());
        session.time_compacting = Some(now);
        session.time_updated = now;
        let _ = self
            .store
            .save_messages_batch(std::slice::from_ref(&compaction_msg));
        let _ = self.store.upsert_session(session);
        self.bus.publish(BusEvent::MessageUpdated {
            info: Box::new(compaction_msg),
        });
        self.bus.publish(BusEvent::SessionUpdated {
            info: Box::new(session.clone()),
        });
    }

    async fn summarize_history(
        &self,
        session: &Session,
        slice: &[Message],
        active_model: &ModelRef,
        max_summary_tokens: u64,
    ) -> Option<String> {
        let raw_summary_model = self
            .config
            .compaction
            .model
            .as_deref()
            .or(self.config.small_model.as_deref());
        let (provider_id, model_id) = raw_summary_model
            .and_then(homecode_core::agent::parse_model_ref)
            .map(|r| (r.provider_id, r.model_id))
            .unwrap_or_else(|| {
                (
                    active_model.provider_id.clone(),
                    active_model.model_id.clone(),
                )
            });
        let endpoint = {
            let auth_guard = self.auth.read().await;
            LlmClient::resolve_endpoint(&self.config, &auth_guard, &provider_id, &model_id).ok()?
        };
        let summarizer_profile =
            model_profile::resolve_model_profile(&self.config, &provider_id, &model_id);
        let bundle = model_profile::compaction_prompt_bundle(&summarizer_profile);
        let instruction = prompts::compaction_instruction(
            self.config.compaction.prompt.as_deref(),
            bundle.as_deref(),
        );
        let transcript = render_transcript_for_compaction(slice);
        let budget_bounds =
            context_budget::threshold_bounds(summarizer_profile.effective_context_window).ok();
        let max_transcript_tokens = budget_bounds
            .map(|b| b.maximum.saturating_sub(4_000))
            .unwrap_or(28_000)
            .max(512);
        let max_transcript_chars = (max_transcript_tokens as usize)
            .saturating_mul(self.config.compaction.chars_per_token.max(1) as usize);

        let attempts = self.config.compaction.max_summary_attempts.max(1);
        for attempt in 0..attempts {
            let body_transcript =
                if attempt == 0 || large_output::utf16_len(&transcript) <= max_transcript_chars {
                    transcript.clone()
                } else {
                    large_output::cut_middle(
                        &transcript,
                        large_output::utf16_len(&transcript),
                        max_transcript_chars,
                    )
                };
            let mut user_text = format!(
                "<conversation_transcript>\n{body_transcript}\n</conversation_transcript>\n\n{instruction}"
            );
            if attempt > 0 {
                user_text.push_str("\n\n");
                user_text.push_str(prompts::COMPACTION_CUT_OFF_RETRY);
            }
            let request = LlmRequest {
                session_id: session.id.clone(),
                is_subagent: false,
                slot_id: None,
                endpoint: endpoint.clone(),
                system_blocks: vec![prompts::COMPACTION_SYSTEM_PROMPT.to_string()],
                messages: vec![synthetic_user_msg(&session.id, &user_text)],
                tools: Vec::new(),
                tool_choice: ToolChoice::None,
                temperature: None,
                top_p: None,
                max_output_tokens: summarizer_profile.max_output_tokens,
                reasoning_effort: None,
                prompt_cache_key: None,
                store: Some(false),
            };
            let mut rx = self.llm.stream(request);
            let mut text = String::new();
            let mut finish_reason = String::from("stop");
            let mut saw_tool_call = false;
            let mut failed = false;
            while let Some(ev) = rx.recv().await {
                match ev {
                    LlmEvent::TextDelta(delta) => text.push_str(&delta),
                    LlmEvent::ToolCall { .. } => saw_tool_call = true,
                    LlmEvent::StepFinish { reason, .. } => finish_reason = reason,
                    LlmEvent::Error(_) => failed = true,
                    LlmEvent::Done => break,
                    _ => {}
                }
            }
            if failed || saw_tool_call {
                continue;
            }
            match extract_compaction_summary(&text, finish_reason == "length") {
                Ok(summary) => {
                    let estimator =
                        context_budget::TokenEstimator::new(self.config.compaction.chars_per_token);
                    if estimator.tokens_for_text(&summary) <= max_summary_tokens {
                        return Some(summary);
                    }
                    continue;
                }
                Err(_) => continue,
            }
        }
        None
    }
}

fn render_transcript_for_compaction(messages: &[Message]) -> String {
    let mut lines = Vec::new();
    for msg in messages {
        match msg.role {
            MessageRole::User => {
                let mut texts = Vec::new();
                for part in &msg.parts {
                    if let Part::Text { text, ignored, .. } = part
                        && !*ignored
                        && !text.trim().is_empty()
                    {
                        texts.push(text.as_str());
                    }
                }
                if !texts.is_empty() {
                    lines.push(format!("UserMessage: {}", texts.join("\n")));
                }
            }
            MessageRole::Assistant => {
                let mut texts = Vec::new();
                for part in &msg.parts {
                    match part {
                        Part::Text { text, ignored, .. }
                            if !*ignored && !text.trim().is_empty() =>
                        {
                            texts.push(text.clone());
                        }
                        Part::Tool { tool, state, .. } => {
                            if !texts.is_empty() {
                                lines.push(format!("AssistantMessage: {}", texts.join("\n")));
                                texts.clear();
                            }
                            let args =
                                serde_json::to_string(&state.input).unwrap_or_else(|_| "{}".into());
                            lines.push(format!("{tool}({args})"));
                            match state.status {
                                ToolStateKind::Completed => {
                                    if let Some(out) = &state.output {
                                        lines.push(format!(
                                            "<OK> {}",
                                            large_output::cut_middle(
                                                out,
                                                large_output::utf16_len(out),
                                                8_000
                                            )
                                        ));
                                    }
                                }
                                ToolStateKind::Error => {
                                    if let Some(err) = &state.error {
                                        lines.push(format!("<ERROR> {err}"));
                                    }
                                }
                                _ => {}
                            }
                        }
                        Part::File { .. } => texts.push("[Image]".into()),
                        Part::Reasoning { .. } => {}
                        _ => {}
                    }
                }
                if !texts.is_empty() {
                    lines.push(format!("AssistantMessage: {}", texts.join("\n")));
                }
            }
        }
    }
    lines.join("\n")
}

fn extract_compaction_summary(text: &str, cut_off: bool) -> Result<String, String> {
    if text.trim().is_empty() {
        return Err("empty_reply".into());
    }
    if let Some(start) = text.find("<summary>") {
        let rest = &text[start + "<summary>".len()..];
        let Some(end) = rest.find("</summary>") else {
            return Err("malformed_delimiters".into());
        };
        let summary = rest[..end].trim();
        if summary.is_empty() {
            return Err("malformed_delimiters".into());
        }
        return Ok(summary.to_string());
    }
    if text.contains("</summary>") || cut_off {
        return Err("malformed_delimiters".into());
    }
    Ok(text.trim().to_string())
}

fn collect_carried_user_messages(
    messages: &[Message],
    max_tokens: u64,
    estimator: &context_budget::TokenEstimator,
) -> Vec<String> {
    let mut budget = max_tokens;
    let mut picked = Vec::new();
    for msg in messages.iter().rev() {
        if msg.role != MessageRole::User {
            continue;
        }
        let text: String = msg
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::Text { text, ignored, .. } if !*ignored => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if text.trim().is_empty() {
            continue;
        }
        let tokens = estimator.tokens_for_text(&text);
        if tokens > budget {
            break;
        }
        budget = budget.saturating_sub(tokens);
        picked.push(text);
        if budget == 0 {
            break;
        }
    }
    picked.reverse();
    picked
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

    #[test]
    fn structured_argument_validation_reports_correlated_actionable_errors() {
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
        let tool = engine.tools.get("read").expect("read tool");
        let malformed = validate_tool_arguments(
            tool.as_ref(),
            "read",
            "call_bad_json",
            &json!("{\"filePath\": "),
        )
        .unwrap_err();
        assert!(malformed.contains("call_bad_json"));
        assert!(malformed.contains("malformed or incomplete JSON arguments"));
        assert!(malformed.contains("filePath"));

        let missing =
            validate_tool_arguments(tool.as_ref(), "read", "call_missing", &json!({})).unwrap_err();
        assert!(
            missing.contains("missing required field `filePath`"),
            "{missing}"
        );

        let wrong_type =
            validate_tool_arguments(tool.as_ref(), "read", "call_type", &json!({"filePath": 42}))
                .unwrap_err();
        assert!(
            wrong_type.contains("filePath must be string"),
            "{wrong_type}"
        );

        let ok = validate_tool_arguments(
            tool.as_ref(),
            "read",
            "call_ok",
            &json!("{\"filePath\": \"a.rs\"}"),
        )
        .unwrap();
        assert_eq!(ok["filePath"], "a.rs");
    }

    #[test]
    fn old_tool_output_pruning_keeps_head_tail_and_saved_reference() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = homecode_core::config::LargeOutputConfig::default();
        let full = format!("START-MARKER\n{}\nEND-FAILURE-MARKER", "x".repeat(40_000));
        let saved = large_output::apply_large_output(&full, "bash", "call_prune", dir.path(), &cfg);
        let path = saved.saved_path.clone().unwrap();
        let mut messages: Vec<Message> = Vec::new();
        for i in 0..5 {
            let msg_id = id::ascending(Prefix::Message);
            let parts = vec![
                Part::Text {
                    id: id::ascending(Prefix::Part),
                    session_id: "s".into(),
                    message_id: msg_id.clone(),
                    text: format!("message {i}"),
                    synthetic: false,
                    ignored: false,
                },
                Part::Tool {
                    id: id::ascending(Prefix::Part),
                    session_id: "s".into(),
                    message_id: msg_id.clone(),
                    call_id: format!("call_{i}"),
                    tool: "bash".into(),
                    state: ToolState {
                        status: ToolStateKind::Completed,
                        input: json!({"command": "long"}),
                        title: None,
                        output: Some(if i == 0 {
                            saved.output.clone()
                        } else {
                            format!("recent output {i}")
                        }),
                        error: None,
                        metadata: Default::default(),
                        time_start: None,
                        time_end: None,
                    },
                },
            ];
            messages.push(Message {
                id: msg_id,
                session_id: "s".into(),
                role: MessageRole::Assistant,
                parent_id: None,
                agent: None,
                model: None,
                system: None,
                finish_reason: None,
                error: None,
                cost: 0.0,
                tokens: Usage::default(),
                time_created: i,
                time_completed: None,
                parts,
            });
        }
        prune_old_tool_outputs(&mut messages, &cfg);
        let old_output = match &messages[0].parts[1] {
            Part::Tool { state, .. } => state.output.clone().unwrap(),
            _ => panic!(),
        };
        assert!(old_output.contains("START-MARKER"));
        assert!(old_output.contains("END-FAILURE-MARKER"));
        assert!(old_output.contains(&path));
        assert!(old_output.contains("pruned"));
        let recent = match &messages[4].parts[1] {
            Part::Tool { state, .. } => state.output.clone().unwrap(),
            _ => panic!(),
        };
        assert_eq!(recent, "recent output 4");
    }
}
