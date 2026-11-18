use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use homecode_core::ir::{
    CacheUsage, FileDiff, Message, ModelRef, Project, Session, SessionRevert, SessionSummary,
    TodoItem, TodoPriority, TodoStatus, Usage,
};
use homecode_core::permission::Ruleset;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::Value;
use thiserror::Error;

use crate::codec::{
    DecodedPart, decode_message_row, decode_part_row, decode_session_model, encode_message_payload,
    encode_part_payload, encode_session_model,
};
use crate::schema::{apply_pragmas_and_schema, apply_readonly_pragmas, validate_existing_schema};

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("incompatible storage schema: {0}")]
    IncompatibleSchema(String),
    #[error("invalid stored record: {0}")]
    InvalidData(String),
    #[error("database lock poisoned")]
    LockPoisoned,
}

#[derive(Debug, Clone)]
pub struct PreservedPart {
    pub id: String,
    pub session_id: String,
    pub message_id: String,
    pub kind: String,
    pub raw: Value,
}

#[derive(Debug, Clone)]
pub struct SessionMessageRecord {
    pub id: String,
    pub session_id: String,
    pub kind: String,
    pub time_created: i64,
    pub time_updated: i64,
    pub data: Value,
}

#[derive(Debug, Clone)]
pub struct LoadedMessages {
    pub messages: Vec<Message>,
    pub preserved_unsupported_parts: Vec<PreservedPart>,
    pub session_messages: Vec<SessionMessageRecord>,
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
        validate_existing_schema(&conn).map_err(StorageError::IncompatibleSchema)?;
        apply_pragmas_and_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Opens an existing SQLite database strictly read-only without executing any DDL or journal writes.
    pub fn open_readonly(path: &Path) -> Result<Self, StorageError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        apply_readonly_pragmas(&conn)?;
        validate_existing_schema(&conn).map_err(StorageError::IncompatibleSchema)?;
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

    pub(crate) fn with_conn<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let mut guard = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        f(&mut guard)
    }

    pub fn find_project_by_worktree(
        &self,
        worktree: &str,
    ) -> Result<Option<Project>, StorageError> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, worktree, vcs, name, time_created, time_updated, sandboxes
                 FROM project WHERE worktree = ?1 ORDER BY time_created ASC LIMIT 1",
            )?;
            let row = stmt
                .query_row(params![worktree], map_project_row)
                .optional()?;
            row.transpose()
        })
    }

    pub fn get_project(&self, project_id: &str) -> Result<Option<Project>, StorageError> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, worktree, vcs, name, time_created, time_updated, sandboxes
                 FROM project WHERE id = ?1",
            )?;
            let row = stmt
                .query_row(params![project_id], map_project_row)
                .optional()?;
            row.transpose()
        })
    }

    pub fn list_projects(&self) -> Result<Vec<Project>, StorageError> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, worktree, vcs, name, time_created, time_updated, sandboxes
                 FROM project ORDER BY time_updated DESC",
            )?;
            let rows = stmt.query_map([], map_project_row)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r??);
            }
            Ok(out)
        })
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
                   name = COALESCE(excluded.name, project.name),
                   time_updated = excluded.time_updated,
                   sandboxes = CASE
                     WHEN excluded.sandboxes = '[]' THEN project.sandboxes
                     ELSE excluded.sandboxes
                   END",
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
            .map(encode_session_model)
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
                    summary_diffs = COALESCE(excluded.summary_diffs, session.summary_diffs),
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
        self.list_sessions_filtered(project_id, false, limit)
    }

    pub fn list_all_sessions(
        &self,
        project_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Session>, StorageError> {
        self.list_sessions_filtered(project_id, true, limit)
    }

    fn list_sessions_filtered(
        &self,
        project_id: Option<&str>,
        include_archived: bool,
        limit: usize,
    ) -> Result<Vec<Session>, StorageError> {
        self.with_conn(|conn| {
            let sql = match (project_id.is_some(), include_archived) {
                (true, false) => {
                    "SELECT id, project_id, workspace_id, parent_id, slug, directory, path, title, version,
                            summary_additions, summary_deletions, summary_files, summary_diffs,
                            cost, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write,
                            revert, agent, model, time_created, time_updated, time_compacting, time_archived
                     FROM session WHERE project_id = ?1 AND time_archived IS NULL
                     ORDER BY time_updated DESC LIMIT ?2"
                }
                (true, true) => {
                    "SELECT id, project_id, workspace_id, parent_id, slug, directory, path, title, version,
                            summary_additions, summary_deletions, summary_files, summary_diffs,
                            cost, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write,
                            revert, agent, model, time_created, time_updated, time_compacting, time_archived
                     FROM session WHERE project_id = ?1
                     ORDER BY time_updated DESC LIMIT ?2"
                }
                (false, false) => {
                    "SELECT id, project_id, workspace_id, parent_id, slug, directory, path, title, version,
                            summary_additions, summary_deletions, summary_files, summary_diffs,
                            cost, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write,
                            revert, agent, model, time_created, time_updated, time_compacting, time_archived
                     FROM session WHERE time_archived IS NULL
                     ORDER BY time_updated DESC LIMIT ?1"
                }
                (false, true) => {
                    "SELECT id, project_id, workspace_id, parent_id, slug, directory, path, title, version,
                            summary_additions, summary_deletions, summary_files, summary_diffs,
                            cost, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write,
                            revert, agent, model, time_created, time_updated, time_compacting, time_archived
                     FROM session
                     ORDER BY time_updated DESC LIMIT ?1"
                }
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
    /// Uses TypeScript `MessageV2`-compatible JSON while merge-preserving any pre-existing TS-only keys.
    pub fn save_messages_batch(&self, messages: &[Message]) -> Result<(), StorageError> {
        if messages.is_empty() {
            return Ok(());
        }
        let now = Utc::now().timestamp_millis();
        self.with_conn(|conn| {
            let tx = conn.transaction()?;
            {
                let mut existing_msg_stmt =
                    tx.prepare_cached("SELECT data FROM message WHERE id = ?1")?;
                let mut existing_part_stmt =
                    tx.prepare_cached("SELECT data FROM part WHERE id = ?1")?;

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
                    let prev_msg_raw: Option<String> = existing_msg_stmt
                        .query_row(params![msg.id], |r| r.get(0))
                        .optional()?;
                    let msg_json = encode_message_payload(msg, prev_msg_raw.as_deref())?;
                    msg_stmt.execute(params![
                        msg.id,
                        msg.session_id,
                        msg.time_created,
                        now,
                        msg_json,
                    ])?;

                    for part in &msg.parts {
                        let pid = part.id();
                        let prev_part_raw: Option<String> = existing_part_stmt
                            .query_row(params![pid], |r| r.get(0))
                            .optional()?;
                        let part_json = encode_part_payload(part, prev_part_raw.as_deref())?;
                        part_stmt.execute(params![
                            pid,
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
        Ok(self.load_messages_with_report(session_id)?.messages)
    }

    /// Loads messages, decoded parts, preserved TS-only parts (e.g. `snapshot`, `agent`, `retry`),
    /// and any `session_message` event records for the given session without silent data loss.
    pub fn load_messages_with_report(
        &self,
        session_id: &str,
    ) -> Result<LoadedMessages, StorageError> {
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
                let msg = decode_message_row(id.clone(), sid, time_created, &data_raw)?;
                idx_by_id.insert(id, messages.len());
                messages.push(msg);
            }

            let mut preserved_unsupported_parts = Vec::new();
            let mut part_stmt = conn.prepare(
                "SELECT id, message_id, session_id, data
                 FROM part
                 WHERE session_id = ?1
                 ORDER BY time_created ASC, id ASC",
            )?;
            let part_rows = part_stmt.query_map(params![session_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?;
            for row in part_rows {
                let (pid, msg_id, sid, part_raw) = row?;
                let Some(&idx) = idx_by_id.get(&msg_id) else {
                    return Err(StorageError::InvalidData(format!(
                        "part '{pid}' references missing message '{msg_id}' in session '{session_id}'"
                    )));
                };
                match decode_part_row(pid, sid, msg_id, &part_raw)? {
                    DecodedPart::Known(part) => messages[idx].parts.push(part),
                    DecodedPart::PreservedUnsupported {
                        id,
                        session_id,
                        message_id,
                        kind,
                        raw,
                    } => {
                        preserved_unsupported_parts.push(PreservedPart {
                            id,
                            session_id,
                            message_id,
                            kind,
                            raw,
                        });
                    }
                }
            }

            let session_messages = read_session_messages(conn, session_id)?;

            Ok(LoadedMessages {
                messages,
                preserved_unsupported_parts,
                session_messages,
            })
        })
    }

    pub fn list_session_messages(
        &self,
        session_id: &str,
    ) -> Result<Vec<SessionMessageRecord>, StorageError> {
        self.with_conn(|conn| read_session_messages(conn, session_id))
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
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            let mut out = Vec::new();
            for r in rows {
                let (content, status_str, prio_str) = r?;
                let status = match status_str.as_str() {
                    "pending" => TodoStatus::Pending,
                    "in_progress" => TodoStatus::InProgress,
                    "completed" => TodoStatus::Completed,
                    "cancelled" => TodoStatus::Cancelled,
                    other => {
                        return Err(StorageError::InvalidData(format!(
                            "unknown todo status '{other}'"
                        )));
                    }
                };
                let priority = match prio_str.as_str() {
                    "low" => TodoPriority::Low,
                    "medium" => TodoPriority::Medium,
                    "high" => TodoPriority::High,
                    other => {
                        return Err(StorageError::InvalidData(format!(
                            "unknown todo priority '{other}'"
                        )));
                    }
                };
                out.push(TodoItem {
                    content,
                    status,
                    priority,
                });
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

fn read_session_messages(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<SessionMessageRecord>, StorageError> {
    if !crate::schema::table_exists(conn, "session_message")? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT id, session_id, type, time_created, time_updated, data
         FROM session_message
         WHERE session_id = ?1
         ORDER BY time_created ASC, id ASC",
    )?;
    let rows = stmt.query_map(params![session_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, String>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (id, sid, kind, time_created, time_updated, data_raw) = r?;
        let data: Value = serde_json::from_str(&data_raw)?;
        out.push(SessionMessageRecord {
            id,
            session_id: sid,
            kind,
            time_created,
            time_updated,
            data,
        });
    }
    Ok(out)
}

fn map_project_row(
    row: &rusqlite::Row<'_>,
) -> Result<Result<Project, StorageError>, rusqlite::Error> {
    let id: String = row.get(0)?;
    let worktree: String = row.get(1)?;
    let vcs: Option<String> = row.get(2)?;
    let name: Option<String> = row.get(3)?;
    let time_created: i64 = row.get(4)?;
    let time_updated: i64 = row.get(5)?;
    let sandboxes_raw: String = row.get(6)?;
    let sandboxes: Vec<String> = match serde_json::from_str(&sandboxes_raw) {
        Ok(v) => v,
        Err(e) => return Ok(Err(StorageError::Json(e))),
    };
    Ok(Ok(Project {
        id,
        worktree,
        vcs,
        name,
        time_created,
        time_updated,
        sandboxes,
    }))
}

pub(crate) fn map_session_row(row: &rusqlite::Row<'_>) -> Result<Session, rusqlite::Error> {
    let summary_additions: Option<i64> = row.get(9)?;
    let summary_deletions: Option<i64> = row.get(10)?;
    let summary_files: Option<i64> = row.get(11)?;
    let summary_diffs_raw: Option<String> = row.get(12)?;

    let diffs: Vec<FileDiff> = match summary_diffs_raw.as_deref() {
        Some(s) if !s.trim().is_empty() => serde_json::from_str(s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(12, rusqlite::types::Type::Text, Box::new(e))
        })?,
        _ => Vec::new(),
    };

    let summary = if summary_additions.is_some()
        || summary_deletions.is_some()
        || summary_files.is_some()
        || !diffs.is_empty()
    {
        Some(SessionSummary {
            additions: summary_additions.unwrap_or(0).max(0) as u64,
            deletions: summary_deletions.unwrap_or(0).max(0) as u64,
            files: summary_files.unwrap_or(0).max(0) as u64,
            diffs,
        })
    } else {
        None
    };

    let revert_raw: Option<String> = row.get(19)?;
    let revert: Option<SessionRevert> = match revert_raw.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(serde_json::from_str(s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(19, rusqlite::types::Type::Text, Box::new(e))
        })?),
        _ => None,
    };

    let model_raw: Option<String> = row.get(21)?;
    let model: Option<ModelRef> = match model_raw.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(decode_session_model(s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(21, rusqlite::types::Type::Text, Box::new(e))
        })?),
        _ => None,
    };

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
    use homecode_core::ir::{MessageRole, Part};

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
        let msg = Message {
            id: msg_id.clone(),
            session_id: session_id.clone(),
            role: MessageRole::User,
            parent_id: None,
            agent: Some("build".into()),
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
                session_id: session_id.clone(),
                message_id: msg_id,
                text: "Hello SQLite".into(),
                synthetic: false,
                ignored: false,
            }],
        };
        store.save_messages_batch(&[msg]).unwrap();

        let loaded = store.load_messages(&session_id).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].parts.len(), 1);

        let todos = vec![TodoItem {
            content: "Run tests".into(),
            status: TodoStatus::InProgress,
            priority: TodoPriority::High,
        }];
        store.replace_todos(&session_id, &todos).unwrap();
        let loaded_todos = store.list_todos(&session_id).unwrap();
        assert_eq!(loaded_todos, todos);
    }
}
