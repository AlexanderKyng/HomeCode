use std::collections::BTreeMap;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::codec::{DecodedPart, decode_message_row, decode_part_row, decode_usage};
use crate::schema::{
    CURRENT_SCHEMA_VERSION, SCHEMA_SQL, table_columns, table_exists, user_version,
    validate_existing_schema,
};
use crate::store::{StorageError, Store, map_session_row};

const MIGRATION_NAME: &str = "homecode_rust_compat_v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    pub schema_version: u32,
    pub already_migrated: bool,
    pub tables_present: Vec<String>,
    pub projects_count: usize,
    pub sessions_count: usize,
    pub messages_count: usize,
    pub parts_count: usize,
    pub todos_count: usize,
    pub permissions_count: usize,
    pub session_messages_count: usize,
    pub backfilled_session_usage: usize,
    pub normalized_workspace_table: bool,
    pub untranslated_part_types: BTreeMap<String, usize>,
    pub session_message_types: BTreeMap<String, usize>,
    pub warnings: Vec<String>,
}

impl Store {
    /// Non-destructive, read-only compatibility & structural integrity audit of the SQLite database.
    pub fn inspect_compatibility(&self) -> Result<MigrationReport, StorageError> {
        self.with_conn(|conn| inspect_conn(conn))
    }

    /// Explicit, atomic, idempotent migration to `CURRENT_SCHEMA_VERSION` (v1).
    /// Refuses corrupt, ambiguous, or future-version databases before modifying any row.
    pub fn migrate_to_v1(&self) -> Result<MigrationReport, StorageError> {
        self.with_conn(|conn| {
            validate_existing_schema(conn).map_err(StorageError::IncompatibleSchema)?;
            let pre_report = inspect_conn(conn)?;
            if !pre_report.warnings.is_empty() {
                return Err(StorageError::IncompatibleSchema(format!(
                    "refusing ambiguous/corrupt database migration: {}",
                    pre_report.warnings.join("; ")
                )));
            }

            let cur_ver = user_version(conn)?;
            let marker_done = table_exists(conn, "data_migration")?
                && conn
                    .query_row(
                        "SELECT time_completed FROM data_migration WHERE name = ?1 LIMIT 1",
                        params![MIGRATION_NAME],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?
                    .is_some();

            let workspace_needs_fix = needs_workspace_normalization(conn)?;
            if marker_done && cur_ver == CURRENT_SCHEMA_VERSION && !workspace_needs_fix {
                let mut report = pre_report;
                report.already_migrated = true;
                return Ok(report);
            }

            let tx = conn.transaction()?;
            tx.execute_batch(SCHEMA_SQL)?;

            let normalized_workspace = if workspace_needs_fix {
                normalize_workspace_table(&tx)?;
                true
            } else {
                false
            };

            let backfilled = backfill_zero_session_usage(&tx)?;
            let now = Utc::now().timestamp_millis();
            tx.execute(
                "INSERT INTO data_migration (name, time_completed) VALUES (?1, ?2)
                 ON CONFLICT(name) DO NOTHING",
                params![MIGRATION_NAME, now],
            )?;
            tx.execute_batch(&format!("PRAGMA user_version = {CURRENT_SCHEMA_VERSION};"))?;
            tx.commit()?;

            let mut report = inspect_conn(conn)?;
            report.already_migrated = false;
            report.backfilled_session_usage = backfilled;
            report.normalized_workspace_table = normalized_workspace;
            Ok(report)
        })
    }
}

fn inspect_conn(conn: &Connection) -> Result<MigrationReport, StorageError> {
    validate_existing_schema(conn).map_err(StorageError::IncompatibleSchema)?;
    let schema_ver = user_version(conn)?;

    let mut tables_present = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for r in rows {
            tables_present.push(r?);
        }
    }

    let mut warnings = Vec::new();
    let projects_count = count_table_rows(conn, "project")?;
    let sessions_count = count_table_rows(conn, "session")?;
    let messages_count = count_table_rows(conn, "message")?;
    let parts_count = count_table_rows(conn, "part")?;
    let todos_count = count_table_rows(conn, "todo")?;
    let permissions_count = count_table_rows(conn, "permission")?;
    let session_messages_count = if table_exists(conn, "session_message")? {
        count_table_rows(conn, "session_message")?
    } else {
        0
    };

    // Validate relational integrity without silently dropping broken links.
    if sessions_count > 0 {
        let broken_parents: usize = conn.query_row(
            "SELECT COUNT(*) FROM session WHERE parent_id IS NOT NULL AND parent_id NOT IN (SELECT id FROM session)",
            [],
            |r| r.get::<_, i64>(0),
        )? as usize;
        if broken_parents > 0 {
            warnings.push(format!(
                "{broken_parents} session(s) reference missing parent_id"
            ));
        }

        let mut s_stmt = conn.prepare(
            "SELECT id, project_id, workspace_id, parent_id, slug, directory, path, title, version,
                    summary_additions, summary_deletions, summary_files, summary_diffs,
                    cost, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write,
                    revert, agent, model, time_created, time_updated, time_compacting, time_archived
             FROM session",
        )?;
        let s_rows = s_stmt.query_map([], map_session_row)?;
        for s_res in s_rows {
            s_res?;
        }
    }

    if messages_count > 0 {
        let orphaned_msgs: usize = conn.query_row(
            "SELECT COUNT(*) FROM message WHERE session_id NOT IN (SELECT id FROM session)",
            [],
            |r| r.get::<_, i64>(0),
        )? as usize;
        if orphaned_msgs > 0 {
            warnings.push(format!(
                "{orphaned_msgs} orphaned message(s) without session"
            ));
        }

        let mut m_stmt = conn.prepare("SELECT id, session_id, time_created, data FROM message")?;
        let m_rows = m_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for r in m_rows {
            let (id, sid, tc, raw) = r?;
            decode_message_row(id, sid, tc, &raw)?;
        }
    }

    let mut untranslated_part_types = BTreeMap::new();
    if parts_count > 0 {
        let orphaned_parts: usize = conn.query_row(
            "SELECT COUNT(*) FROM part WHERE message_id NOT IN (SELECT id FROM message)",
            [],
            |r| r.get::<_, i64>(0),
        )? as usize;
        if orphaned_parts > 0 {
            warnings.push(format!("{orphaned_parts} orphaned part(s) without message"));
        }

        let mut p_stmt = conn.prepare("SELECT id, session_id, message_id, data FROM part")?;
        let p_rows = p_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for r in p_rows {
            let (id, sid, mid, raw) = r?;
            if let DecodedPart::PreservedUnsupported { kind, .. } =
                decode_part_row(id, sid, mid, &raw)?
            {
                *untranslated_part_types.entry(kind).or_insert(0) += 1;
            }
        }
    }

    let mut session_message_types = BTreeMap::new();
    if session_messages_count > 0 {
        let mut sm_stmt =
            conn.prepare("SELECT type, COUNT(*) FROM session_message GROUP BY type")?;
        let sm_rows = sm_stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
        })?;
        for r in sm_rows {
            let (kind, cnt) = r?;
            session_message_types.insert(kind, cnt);
        }
    }

    Ok(MigrationReport {
        schema_version: schema_ver,
        already_migrated: schema_ver == CURRENT_SCHEMA_VERSION,
        tables_present,
        projects_count,
        sessions_count,
        messages_count,
        parts_count,
        todos_count,
        permissions_count,
        session_messages_count,
        backfilled_session_usage: 0,
        normalized_workspace_table: false,
        untranslated_part_types,
        session_message_types,
        warnings,
    })
}

fn count_table_rows(conn: &Connection, table: &str) -> Result<usize, StorageError> {
    if !table_exists(conn, table)? {
        return Ok(0);
    }
    let cnt: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |r| {
        r.get(0)
    })?;
    Ok(cnt as usize)
}

fn needs_workspace_normalization(conn: &Connection) -> Result<bool, StorageError> {
    if !table_exists(conn, "workspace")? {
        return Ok(false);
    }
    let cols = table_columns(conn, "workspace")?;
    Ok(cols
        .iter()
        .any(|c| c == "time_created" || c == "time_updated")
        || !cols.iter().any(|c| c == "time_used"))
}

fn normalize_workspace_table(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        "
        CREATE TABLE workspace_compat_tmp (
            id TEXT PRIMARY KEY,
            type TEXT NOT NULL,
            name TEXT NOT NULL DEFAULT '',
            branch TEXT,
            directory TEXT,
            extra TEXT,
            project_id TEXT NOT NULL REFERENCES project(id) ON DELETE CASCADE,
            time_used INTEGER NOT NULL DEFAULT 0
        );
        INSERT INTO workspace_compat_tmp (id, type, name, branch, directory, extra, project_id, time_used)
        SELECT
            id,
            type,
            COALESCE(name, ''),
            branch,
            directory,
            extra,
            project_id,
            COALESCE(time_used, 0)
        FROM workspace;
        DROP TABLE workspace;
        ALTER TABLE workspace_compat_tmp RENAME TO workspace;
        ",
    )?;
    Ok(())
}

fn backfill_zero_session_usage(conn: &Connection) -> Result<usize, StorageError> {
    let mut candidates = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id FROM session
             WHERE cost = 0
               AND tokens_input = 0
               AND tokens_output = 0
               AND tokens_reasoning = 0
               AND tokens_cache_read = 0
               AND tokens_cache_write = 0",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for r in rows {
            candidates.push(r?);
        }
    }

    let mut updated = 0usize;
    let mut msg_stmt = conn.prepare("SELECT data FROM message WHERE session_id = ?1")?;
    let mut upd_stmt = conn.prepare(
        "UPDATE session SET
            cost = ?2,
            tokens_input = ?3,
            tokens_output = ?4,
            tokens_reasoning = ?5,
            tokens_cache_read = ?6,
            tokens_cache_write = ?7
         WHERE id = ?1",
    )?;

    for sid in candidates {
        let mut total_cost = 0.0f64;
        let mut t_in = 0u64;
        let mut t_out = 0u64;
        let mut t_reas = 0u64;
        let mut t_cr = 0u64;
        let mut t_cw = 0u64;

        let rows = msg_stmt.query_map(params![sid], |r| r.get::<_, String>(0))?;
        for r in rows {
            let raw = r?;
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw)
                && obj.get("role").and_then(Value::as_str) == Some("assistant")
            {
                total_cost += obj.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
                if let Some(toks) = obj.get("tokens") {
                    let u = decode_usage(toks)?;
                    t_in += u.input;
                    t_out += u.output;
                    t_reas += u.reasoning;
                    t_cr += u.cache.read;
                    t_cw += u.cache.write;
                }
            }
        }

        if total_cost > 0.0 || t_in > 0 || t_out > 0 || t_reas > 0 || t_cr > 0 || t_cw > 0 {
            upd_stmt.execute(params![
                sid,
                total_cost,
                t_in as i64,
                t_out as i64,
                t_reas as i64,
                t_cr as i64,
                t_cw as i64,
            ])?;
            updated += 1;
        }
    }

    Ok(updated)
}
