//! In-memory lifecycle state for spawned subagent sessions.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Running,
    Completed,
    Interrupted,
    Failed,
}

impl AgentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRecord {
    pub session_id: String,
    pub name: String,
    pub path: String,
    pub parent_session_id: String,
    pub root_id: String,
    pub depth: u32,
    pub config_name: Option<String>,
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub time_created: i64,
    pub time_updated: i64,
}

#[derive(Default)]
pub struct SubagentManager {
    records: DashMap<String, AgentRecord>,
    pending: Mutex<HashMap<String, Vec<String>>>,
    waiting: DashMap<String, std::sync::Arc<Notify>>,
    waking: Mutex<HashSet<String>>,
}

impl SubagentManager {
    pub fn insert(&self, record: AgentRecord) {
        self.records.insert(record.session_id.clone(), record);
    }

    pub fn get(&self, session_id: &str) -> Option<AgentRecord> {
        self.records.get(session_id).map(|r| r.clone())
    }

    pub fn children_of(&self, parent_session_id: &str) -> Vec<AgentRecord> {
        let mut out: Vec<AgentRecord> = self
            .records
            .iter()
            .filter(|r| r.parent_session_id == parent_session_id)
            .map(|r| r.value().clone())
            .collect();
        out.sort_by(|a, b| {
            a.time_created
                .cmp(&b.time_created)
                .then(a.path.cmp(&b.path))
        });
        out
    }

    pub fn descendants_of(&self, parent_session_id: &str) -> Vec<AgentRecord> {
        let mut out = Vec::new();
        let mut stack = vec![parent_session_id.to_string()];
        while let Some(parent) = stack.pop() {
            for child in self.children_of(&parent) {
                stack.push(child.session_id.clone());
                out.push(child);
            }
        }
        out
    }

    pub fn find_by_path(&self, root_id: &str, path: &str) -> Option<AgentRecord> {
        self.records
            .iter()
            .find(|r| r.root_id == root_id && r.path == path)
            .map(|r| r.value().clone())
    }

    pub fn child_depth(&self, parent_session_id: &str) -> u32 {
        self.get(parent_session_id)
            .map(|r| r.depth + 1)
            .unwrap_or(1)
    }

    pub fn root_id(&self, session_id: &str) -> String {
        self.get(session_id)
            .map(|r| r.root_id)
            .unwrap_or_else(|| session_id.to_string())
    }

    pub fn parent_path(&self, parent_session_id: &str) -> String {
        self.get(parent_session_id)
            .map(|r| r.path)
            .unwrap_or_else(|| "/root".to_string())
    }

    pub fn count_running(&self, root_id: &str) -> usize {
        self.records
            .iter()
            .filter(|r| r.root_id == root_id && r.status == AgentStatus::Running)
            .count()
    }

    pub fn claim_name(&self, parent_session_id: &str, name: &str) -> bool {
        !self
            .children_of(parent_session_id)
            .iter()
            .any(|r| r.name == name)
    }

    pub fn set_status(
        &self,
        session_id: &str,
        status: AgentStatus,
        result: Option<String>,
        error: Option<String>,
    ) -> Option<AgentRecord> {
        let mut entry = self.records.get_mut(session_id)?;
        entry.status = status;
        if result.is_some() {
            entry.result = result;
        }
        if error.is_some() {
            entry.error = error;
        }
        entry.time_updated = chrono::Utc::now().timestamp_millis();
        Some(entry.clone())
    }

    /// Update a running agent only, so a late completion cannot overwrite an
    /// interrupt that the parent already recorded.
    pub fn finish_if_running(
        &self,
        session_id: &str,
        status: AgentStatus,
        result: Option<String>,
        error: Option<String>,
    ) -> Option<AgentRecord> {
        let mut entry = self.records.get_mut(session_id)?;
        if entry.status != AgentStatus::Running {
            return None;
        }
        entry.status = status;
        if result.is_some() {
            entry.result = result;
        }
        if error.is_some() {
            entry.error = error;
        }
        entry.time_updated = chrono::Utc::now().timestamp_millis();
        Some(entry.clone())
    }

    fn notify(&self, session_id: &str) {
        let notify = self
            .waiting
            .entry(session_id.to_string())
            .or_insert_with(|| std::sync::Arc::new(Notify::new()))
            .clone();
        notify.notify_one();
    }

    pub fn queue_message(&self, recipient_session_id: &str, message: String) {
        if let Ok(mut pending) = self.pending.lock() {
            pending
                .entry(recipient_session_id.to_string())
                .or_default()
                .push(message);
        }
        self.notify(recipient_session_id);
    }

    pub fn drain_messages(&self, session_id: &str) -> Vec<String> {
        self.pending
            .lock()
            .ok()
            .and_then(|mut map| map.remove(session_id))
            .unwrap_or_default()
    }

    pub fn has_messages(&self, session_id: &str) -> bool {
        self.pending
            .lock()
            .ok()
            .and_then(|map| map.get(session_id).map(|v| !v.is_empty()))
            .unwrap_or(false)
    }

    pub fn has_running_descendants(&self, session_id: &str) -> bool {
        self.descendants_of(session_id)
            .iter()
            .any(|r| r.status == AgentStatus::Running)
    }

    pub fn notifier(&self, session_id: &str) -> std::sync::Arc<Notify> {
        self.waiting
            .entry(session_id.to_string())
            .or_insert_with(|| std::sync::Arc::new(Notify::new()))
            .clone()
    }

    pub fn try_mark_waking(&self, session_id: &str) -> bool {
        self.waking
            .lock()
            .map(|mut set| set.insert(session_id.to_string()))
            .unwrap_or(false)
    }

    pub fn finish_waking(&self, session_id: &str) {
        if let Ok(mut set) = self.waking.lock() {
            set.remove(session_id);
        }
    }
}
