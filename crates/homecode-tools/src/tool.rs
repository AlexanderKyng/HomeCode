use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use homecode_core::agent::AgentRegistry;
use homecode_core::bus::{Bus, BusEvent};
use homecode_core::cancel::CancelHandle;
use homecode_core::config::Config;
use homecode_core::id::{self, Prefix};
use homecode_core::paths::AppPaths;
use homecode_core::permission::{AskDecision, AskRequest, PermissionBroker, Ruleset};
use homecode_core::skill::SkillRegistry;
use homecode_storage::Store;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::companion::Companions;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolAttachment {
    pub mime: String,
    pub url: String,
    pub filename: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ToolOutput {
    pub title: String,
    pub output: String,
    pub metadata: BTreeMap<String, Value>,
    pub attachments: Vec<ToolAttachment>,
}

#[async_trait]
pub trait TaskRunner: Send + Sync {
    async fn run_subtask(
        &self,
        parent_session_id: &str,
        subagent_type: &str,
        description: &str,
        prompt: &str,
        task_id: Option<&str>,
    ) -> Result<String, String>;
}

type PendingQuestions = Arc<Mutex<HashMap<String, (String, oneshot::Sender<Value>)>>>;

#[derive(Clone)]
pub struct QuestionBroker {
    bus: Bus,
    pending: PendingQuestions,
}

impl QuestionBroker {
    pub fn new(bus: Bus) -> Self {
        Self {
            bus,
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn ask(&self, session_id: &str, questions: Value) -> Result<Value, String> {
        let id = id::ascending(Prefix::Question);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut map) = self.pending.lock() {
            map.insert(id.clone(), (session_id.to_string(), tx));
        }
        self.bus.publish(BusEvent::QuestionAsked {
            id: id.clone(),
            session_id: session_id.to_string(),
            questions,
        });
        let answers = rx
            .await
            .map_err(|_| "Question was cancelled or rejected".to_string())?;
        self.bus.publish(BusEvent::QuestionReplied {
            session_id: session_id.to_string(),
            request_id: id,
            answers: answers.clone(),
        });
        Ok(answers)
    }

    pub fn resolve(&self, request_id: &str, answers: Value) -> bool {
        let sender = self
            .pending
            .lock()
            .ok()
            .and_then(|mut map| map.remove(request_id));
        if let Some((_, tx)) = sender {
            let _ = tx.send(answers);
            true
        } else {
            false
        }
    }

    pub fn cancel_session(&self, session_id: &str) -> usize {
        let Ok(mut map) = self.pending.lock() else {
            return 0;
        };
        let ids: Vec<String> = map
            .iter()
            .filter(|(_, (sid, _))| sid == session_id)
            .map(|(id, _)| id.clone())
            .collect();
        let count = ids.len();
        for id in ids {
            map.remove(&id);
        }
        count
    }
}

#[derive(Clone)]
pub struct ToolContext {
    pub session_id: String,
    pub message_id: String,
    pub call_id: String,
    pub agent: String,
    pub workspace_dir: PathBuf,
    pub worktree: PathBuf,
    pub paths: AppPaths,
    pub config: Arc<Config>,
    pub agents: Arc<AgentRegistry>,
    pub skills: Arc<SkillRegistry>,
    pub ruleset: Ruleset,
    pub permissions: PermissionBroker,
    pub questions: QuestionBroker,
    pub bus: Bus,
    pub store: Store,
    pub companions: Companions,
    pub task_runner: Option<Arc<dyn TaskRunner>>,
    /// Cooperative cancellation for long-running tools (bash, Code Mode).
    /// `None` means "no cancellation wired" (tests, one-shot contexts).
    pub cancel: Option<CancelHandle>,
}

impl ToolContext {
    /// True when the owning session was cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| c.is_cancelled())
    }

    /// Future that resolves when the owning session is cancelled.
    pub async fn cancelled(&self) {
        if let Some(c) = &self.cancel {
            c.cancelled().await;
        } else {
            std::future::pending::<()>().await;
        }
    }
}

impl ToolContext {
    pub async fn ask_permission(
        &self,
        permission: &str,
        patterns: Vec<String>,
        always: Vec<String>,
        metadata: Value,
    ) -> Result<AskDecision, String> {
        self.permissions
            .ask(AskRequest {
                session_id: self.session_id.clone(),
                permission: permission.to_string(),
                patterns,
                always,
                metadata,
                ruleset: self.ruleset.clone(),
            })
            .await
    }

    pub fn resolve_path(&self, raw: &str) -> PathBuf {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            p
        } else {
            self.workspace_dir.join(p)
        }
    }

    pub fn assert_yolo_path_allowed(&self, target: &Path) -> Result<(), String> {
        if !self.permissions.is_yolo() {
            return Ok(());
        }
        let canonical = std::fs::canonicalize(target).unwrap_or_else(|_| {
            target
                .parent()
                .and_then(|parent| std::fs::canonicalize(parent).ok())
                .and_then(|parent| target.file_name().map(|name| parent.join(name)))
                .unwrap_or_else(|| target.to_path_buf())
        });
        if homecode_core::permission::is_sensitive_path(&target.to_string_lossy())
            || homecode_core::permission::is_sensitive_path(&canonical.to_string_lossy())
        {
            return Err(format!(
                "YOLO mode does not permit access to sensitive file '{}'",
                target.display()
            ));
        }
        Ok(())
    }

    pub fn assert_in_workspace(&self, target: &PathBuf) -> Result<(), String> {
        let canon_root =
            std::fs::canonicalize(&self.worktree).unwrap_or_else(|_| self.worktree.clone());
        let canon_target = std::fs::canonicalize(target).unwrap_or_else(|_| target.clone());
        if !canon_target.starts_with(&canon_root) {
            return Err(format!(
                "Path '{}' escapes workspace '{}'",
                target.display(),
                self.worktree.display()
            ));
        }
        Ok(())
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn id(&self) -> &'static str;
    fn description(&self) -> String;
    fn parameters_schema(&self) -> Value;
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String>;
}
