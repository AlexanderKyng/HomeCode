use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use homecode_core::ir::{
    CacheUsage, FileDiff, Message, ModelRef, Part, Project, Session, SessionRevert, SessionSummary,
    TodoItem, TodoPriority, TodoStatus, Usage,
};
use homecode_core::permission::Ruleset;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::schema::apply_pragmas_and_schema;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("database lock poisoned")]
    LockPoisoned,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageDataPayload {
    role: homecode_core::ir::MessageRole,
    #[serde(rename = "parentID", skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<ModelRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    finish_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default)]
    cost: f64,
    #[serde(default)]
    tokens: Usage,
    #[serde(skip_serializing_if = "Option::is_none")]
    time_completed: Option<i64>,
}

#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        apply_pragmas_and_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        apply_pragmas_and_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn with_conn<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let mut guard = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        f(&mut guard)
    }

    pub fn upsert_project(&self, project: &Project) -> Result<(), StorageError> {
        let sandboxes = serde_json::to_string(&project.sandboxes)?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO project (id, worktree, vcs, name, time_created, time_updated, sandboxes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                   worktree = excluded.worktree,
                   vcs = excluded.vcs,
                   name = excluded.name,
                   time_updated = excluded.time_updated,
                   sandboxes = excluded.sandboxes",
                params![
                    project.id,
                    project.worktree,
                    project.vcs,
                    project.name,
                    project.time_created,
                    project.time_updated,
                    sandboxes,
                ],
            )?;
            Ok(())
        })
    }

    pub fn upsert_session(&self, session: &Session) -> Result<(), StorageError> {
        let summary_diffs = session
            .summary
            .as_ref()
            .filter(|s| !s.diffs.is_empty())
            .map(|s| serde_json::to_string(&s.diffs))
            .transpose()?;
        let revert = session
            .revert
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let model = session
            .model
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;

        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO session (
                    id, project_id, workspace_id, parent_id, slug, directory, path, title, version,
                    summary_additions, summary_deletions, summary_files, summary_diffs,
                    cost, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write,
                    revert, agent, model, time_created, time_updated, time_compacting, time_archived
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,
                    ?10, ?11, ?12, ?13,
                    ?14, ?15, ?16, ?17, ?18, ?19,
                    ?20, ?21, ?22, ?23, ?24, ?25, ?26
                )
                ON CONFLICT(id) DO UPDATE SET
                    title = excluded.title,
                    summary_additions = excluded.summary_additions,
                    summary_deletions = excluded.summary_deletions,
                    summary_files = excluded.summary_files,
                    summary_diffs = excluded.summary_diffs,
                    cost = excluded.cost,
                    tokens_input = excluded.tokens_input,
                    tokens_output = excluded.tokens_output,
                    tokens_reasoning = excluded.tokens_reasoning,
                    tokens_cache_read = excluded.tokens_cache_read,
                    tokens_cache_write = excluded.tokens_cache_write,
                    revert = excluded.revert,
                    agent = excluded.agent,
                    model = excluded.model,
                    time_updated = excluded.time_updated,
                    time_compacting = excluded.time_compacting,
                    time_archived = excluded.time_archived",
                params![
                    session.id,
                    session.project_id,
                    session.workspace_id,
                    session.parent_id,
                    session.slug,
                    session.directory,
                    session.path,
                    session.title,
                    session.version,
                    session.summary.as_ref().map(|s| s.additions as i64),
                    session.summary.as_ref().map(|s| s.deletions as i64),
                    session.summary.as_ref().map(|s| s.files as i64),
                    summary_diffs,
                    session.cost,
                    session.tokens.input as i64,
                    session.tokens.output as i64,
                    session.tokens.reasoning as i64,
                    session.tokens.cache.read as i64,
                    session.tokens.cache.write as i64,
                    revert,
                    session.agent,
                    model,
                    session.time_created,
                    session.time_updated,
                    session.time_compacting,
                    session.time_archived,
                ],
            )?;
            Ok(())
        })
    }

    pub fn get_session(&self, session_id: &str) -> Result<Option<Session>, StorageError> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, project_id, workspace_id, parent_id, slug, directory, path, title, version,
                        summary_additions, summary_deletions, summary_files, summary_diffs,
                        cost, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write,
                        revert, agent, model, time_created, time_updated, time_compacting, time_archived
                 FROM session WHERE id = ?1",
            )?;
            stmt.query_row(params![session_id], map_session_row)
                .optional()
                .map_err(StorageError::from)
        })
    }

    pub fn list_sessions(
        &self,
        project_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Session>, StorageError> {
        self.with_conn(|conn| {
            let sql = if project_id.is_some() {
                "SELECT id, project_id, workspace_id, parent_id, slug, directory, path, title, version,
                        summary_additions, summary_deletions, summary_files, summary_diffs,
                        cost, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write,
                        revert, agent, model, time_created, time_updated, time_compacting, time_archived
                 FROM session WHERE project_id = ?1 AND time_archived IS NULL
                 ORDER BY time_updated DESC LIMIT ?2"
            } else {
                "SELECT id, project_id, workspace_id, parent_id, slug, directory, path, title, version,
                        summary_additions, summary_deletions, summary_files, summary_diffs,
                        cost, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write,
                        revert, agent, model, time_created, time_updated, time_compacting, time_archived
                 FROM session WHERE time_archived IS NULL
                 ORDER BY time_updated DESC LIMIT ?1"
            };
            let mut stmt = conn.prepare(sql)?;
            let rows = if let Some(pid) = project_id {
                stmt.query_map(params![pid, limit as i64], map_session_row)?
            } else {
                stmt.query_map(params![limit as i64], map_session_row)?
            };
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn delete_session(&self, session_id: &str) -> Result<bool, StorageError> {
        self.with_conn(|conn| {
            let changed = conn.execute("DELETE FROM session WHERE id = ?1", params![session_id])?;
            Ok(changed > 0)
        })
    }

    /// Persists one or more messages and all of their parts in a single atomic SQLite transaction.
    pub fn save_messages_batch(&self, messages: &[Message]) -> Result<(), StorageError> {
        if messages.is_empty() {
            return Ok(());
        }
        let now = Utc::now().timestamp_millis();
        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            {
                let mut msg_stmt = tx.prepare_cached(
                    "INSERT INTO message (id, session_id, time_created, time_updated, data)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(id) DO UPDATE SET
                       time_updated = excluded.time_updated,
                       data = excluded.data",
                )?;
                let mut part_stmt = tx.prepare_cached(
                    "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(id) DO UPDATE SET
                       time_updated = excluded.time_updated,
                       data = excluded.data",
                )?;

                for msg in messages {
                    let payload = MessageDataPayload {
                        role: msg.role.clone(),
                        parent_id: msg.parent_id.clone(),
                        agent: msg.agent.clone(),
                        model: msg.model.clone(),
                        system: msg.system.clone(),
                        finish_reason: msg.finish_reason.clone(),
                        error: msg.error.clone(),
                        cost: msg.cost,
                        tokens: msg.tokens.clone(),
                        time_completed: msg.time_completed,
                    };
                    let msg_json = serde_json::to_string(&payload)?;
                    msg_stmt.execute(params![
                        msg.id,
                        msg.session_id,
                        msg.time_created,
                        now,
                        msg_json,
                    ])?;

                    for part in &msg.parts {
                        let part_json = serde_json::to_string(part)?;
                        part_stmt.execute(params![
                            part.id(),
                            msg.id,
                            msg.session_id,
                            msg.time_created,
                            now,
                            part_json,
                        ])?;
                    }
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn load_messages(&self, session_id: &str) -> Result<Vec<Message>, StorageError> {
        self.with_conn(|conn| {
            let mut msg_stmt = conn.prepare(
                "SELECT id, session_id, time_created, data
                 FROM message
                 WHERE session_id = ?1
                 ORDER BY time_created ASC, id ASC",
            )?;
            let msg_rows = msg_stmt.query_map(params![session_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?;

            let mut messages = Vec::new();
            let mut idx_by_id: HashMap<String, usize> = HashMap::new();
            for row in msg_rows {
                let (id, sid, time_created, data_raw) = row?;
                let payload: MessageDataPayload = serde_json::from_str(&data_raw)?;
                idx_by_id.insert(id.clone(), messages.len());
                messages.push(Message {
                    id,
                    session_id: sid,
                    role: payload.role,
                    parent_id: payload.parent_id,
                    agent: payload.agent,
                    model: payload.model,
                    system: payload.system,
                    finish_reason: payload.finish_reason,
                    error: payload.error,
                    cost: payload.cost,
                    tokens: payload.tokens,
                    time_created,
                    time_completed: payload.time_completed,
                    parts: Vec::new(),
                });
            }

            let mut part_stmt = conn.prepare(
                "SELECT message_id, data
                 FROM part
                 WHERE session_id = ?1
                 ORDER BY time_created ASC, id ASC",
            )?;
            let part_rows = part_stmt.query_map(params![session_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in part_rows {
                let (msg_id, part_raw) = row?;
                if let Some(&idx) = idx_by_id.get(&msg_id) {
                    let part: Part = serde_json::from_str(&part_raw)?;
                    messages[idx].parts.push(part);
                }
            }

            Ok(messages)
        })
    }

    pub fn replace_todos(&self, session_id: &str, todos: &[TodoItem]) -> Result<(), StorageError> {
        let now = Utc::now().timestamp_millis();
        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            tx.execute("DELETE FROM todo WHERE session_id = ?1", params![session_id])?;
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO todo (session_id, content, status, priority, position, time_created, time_updated)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )?;
                for (pos, item) in todos.iter().enumerate() {
                    let status = match item.status {
                        TodoStatus::Pending => "pending",
                        TodoStatus::InProgress => "in_progress",
                        TodoStatus::Completed => "completed",
                        TodoStatus::Cancelled => "cancelled",
                    };
                    let priority = match item.priority {
                        TodoPriority::Low => "low",
                        TodoPriority::Medium => "medium",
                        TodoPriority::High => "high",
                    };
                    stmt.execute(params![
                        session_id,
                        item.content,
                        status,
                        priority,
                        pos as i64,
                        now,
                        now
                    ])?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn list_todos(&self, session_id: &str) -> Result<Vec<TodoItem>, StorageError> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT content, status, priority
                 FROM todo WHERE session_id = ?1 ORDER BY position ASC",
            )?;
            let rows = stmt.query_map(params![session_id], |row| {
                let content: String = row.get(0)?;
                let status_str: String = row.get(1)?;
                let prio_str: String = row.get(2)?;
                let status = match status_str.as_str() {
                    "in_progress" => TodoStatus::InProgress,
                    "completed" => TodoStatus::Completed,
                    "cancelled" => TodoStatus::Cancelled,
                    _ => TodoStatus::Pending,
                };
                let priority = match prio_str.as_str() {
                    "high" => TodoPriority::High,
                    "low" => TodoPriority::Low,
                    _ => TodoPriority::Medium,
                };
                Ok(TodoItem {
                    content,
                    status,
                    priority,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn save_permissions(&self, project_id: &str, rules: &Ruleset) -> Result<(), StorageError> {
        let now = Utc::now().timestamp_millis();
        let data = serde_json::to_string(rules)?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO permission (project_id, time_created, time_updated, data)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(project_id) DO UPDATE SET
                   time_updated = excluded.time_updated,
                   data = excluded.data",
                params![project_id, now, now, data],
            )?;
            Ok(())
        })
    }

    pub fn load_permissions(&self, project_id: &str) -> Result<Ruleset, StorageError> {
        self.with_conn(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT data FROM permission WHERE project_id = ?1",
                    params![project_id],
                    |row| row.get(0),
                )
                .optional()?;
            match raw {
                Some(s) => Ok(serde_json::from_str(&s)?),
                None => Ok(Vec::new()),
            }
        })
    }
}

fn map_session_row(row: &rusqlite::Row<'_>) -> Result<Session, rusqlite::Error> {
    let summary_additions: Option<i64> = row.get(9)?;
    let summary_deletions: Option<i64> = row.get(10)?;
    let summary_files: Option<i64> = row.get(11)?;
    let summary_diffs_raw: Option<String> = row.get(12)?;
    let summary = match (summary_additions, summary_deletions, summary_files) {
        (Some(a), Some(d), Some(f)) => {
            let diffs: Vec<FileDiff> = summary_diffs_raw
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            Some(SessionSummary {
                additions: a.max(0) as u64,
                deletions: d.max(0) as u64,
                files: f.max(0) as u64,
                diffs,
            })
        }
        _ => None,
    };

    let revert_raw: Option<String> = row.get(19)?;
    let revert: Option<SessionRevert> = revert_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    let model_raw: Option<String> = row.get(21)?;
    let model: Option<ModelRef> = model_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());

    Ok(Session {
        id: row.get(0)?,
        project_id: row.get(1)?,
        workspace_id: row.get(2)?,
        parent_id: row.get(3)?,
        slug: row.get(4)?,
        directory: row.get(5)?,
        path: row.get(6)?,
        title: row.get(7)?,
        version: row.get(8)?,
        summary,
        cost: row.get(13)?,
        tokens: Usage {
            input: row.get::<_, i64>(14)?.max(0) as u64,
            output: row.get::<_, i64>(15)?.max(0) as u64,
            reasoning: row.get::<_, i64>(16)?.max(0) as u64,
            cache: CacheUsage {
                read: row.get::<_, i64>(17)?.max(0) as u64,
                write: row.get::<_, i64>(18)?.max(0) as u64,
            },
        },
        revert,
        agent: row.get(20)?,
        model,
        time_created: row.get(22)?,
        time_updated: row.get(23)?,
        time_compacting: row.get(24)?,
        time_archived: row.get(25)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use homecode_core::id::{self, Prefix};
    use homecode_core::ir::MessageRole;

    #[test]
    fn roundtrip_project_session_messages_and_todos() {
        let store = Store::open_in_memory().unwrap();
        let now = Utc::now().timestamp_millis();
        let project = Project {
            id: "prj_test".into(),
            worktree: "/tmp/repo".into(),
            vcs: Some("git".into()),
            name: Some("repo".into()),
            time_created: now,
            time_updated: now,
            sandboxes: vec![],
        };
        store.upsert_project(&project).unwrap();

        let session_id = id::descending(Prefix::Session);
        let session = Session {
            id: session_id.clone(),
            project_id: project.id.clone(),
            workspace_id: None,
            parent_id: None,
            slug: "test-slug".into(),
            directory: "/tmp/repo".into(),
            path: None,
            title: "Test Session".into(),
            version: "0.1.0".into(),
            agent: Some("build".into()),
            model: Some(ModelRef {
                provider_id: "llama".into(),
                model_id: "glimmer".into(),
                variant: None,
            }),
            cost: 0.0,
            tokens: Usage::default(),
            summary: None,
            revert: None,
            time_created: now,
            time_updated: now,
            time_compacting: None,
            time_archived: None,
        };
        store.upsert_session(&session).unwrap();

        let msg_id = id::ascending(Prefix::Message);
        let part_id = id::ascending(Prefix::Part);
        let msg = Message {
            id: msg_id.clone(),
            session_id: session_id.clone(),
            role: MessageRole::User,
            parent_id: None,
            agent: Some("build".into()),
            model: None,
            system: None,
            finish_reason: None,
            error: None,
            cost: 0.0,
            tokens: Usage::default(),
            time_created: now,
            time_completed: Some(now),
            parts: vec![Part::Text {
                id: part_id,
                session_id: session_id.clone(),
                message_id: msg_id,
                text: "Hello Rust!".into(),
                synthetic: false,
                ignored: false,
            }],
        };
        store.save_messages_batch(&[msg]).unwrap();

        let loaded_session = store.get_session(&session_id).unwrap().unwrap();
        assert_eq!(loaded_session.title, "Test Session");

        let loaded_msgs = store.load_messages(&session_id).unwrap();
        assert_eq!(loaded_msgs.len(), 1);
        assert_eq!(loaded_msgs[0].parts.len(), 1);

        store
            .replace_todos(
                &session_id,
                &[TodoItem {
                    content: "Build Phase 1".into(),
                    status: TodoStatus::Completed,
                    priority: TodoPriority::High,
                }],
            )
            .unwrap();
        let todos = store.list_todos(&session_id).unwrap();
        assert_eq!(todos.len(), 1);
        assert_eq!(todos[0].content, "Build Phase 1");
    }
}
