use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::dto::{CoreEventEnvelope, InteractionRequestDto, PROTOCOL_VERSION, PairedDeviceDto};

const MAX_EVENTS: i64 = 20_000;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS devices (
    device_id TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    public_key_spki TEXT NOT NULL DEFAULT '',
    scopes TEXT NOT NULL DEFAULT '[]',
    created_at_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL DEFAULT 0,
    last_connection_ms INTEGER,
    last_connection_type TEXT,
    revoked INTEGER NOT NULL DEFAULT 0,
    revoked_at_ms INTEGER
);

CREATE TABLE IF NOT EXISTS pairing_challenges (
    challenge TEXT PRIMARY KEY,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    used_at_ms INTEGER,
    scopes TEXT NOT NULL DEFAULT '[]'
);

CREATE TABLE IF NOT EXISTS session_meta (
    session_id TEXT PRIMARY KEY,
    origin_device_id TEXT NOT NULL DEFAULT 'linux-desktop',
    origin_label TEXT NOT NULL DEFAULT 'Linux',
    pinned INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'IDLE',
    execution_id TEXT,
    execution_origin_device_id TEXT,
    execution_origin_client_type TEXT,
    execution_started_at_ms INTEGER,
    execution_completed_at_ms INTEGER,
    last_seq INTEGER NOT NULL DEFAULT 0,
    context_tokens INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS interactions (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    interaction_type TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending',
    resolved_by TEXT,
    submitted_summary TEXT,
    created_at_ms INTEGER NOT NULL,
    resolved_at_ms INTEGER
);

CREATE INDEX IF NOT EXISTS interactions_session_idx ON interactions(session_id);

CREATE TABLE IF NOT EXISTS events (
    row_id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE,
    project_id TEXT,
    session_id TEXT,
    session_seq INTEGER NOT NULL DEFAULT 0,
    origin_device_id TEXT,
    timestamp_ms INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS events_session_row_idx ON events(session_id, row_id);

CREATE TABLE IF NOT EXISTS idempotency (
    device_id TEXT NOT NULL,
    key TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    status INTEGER NOT NULL,
    response_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (device_id, key)
);

CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub device_id: String,
    pub label: String,
    pub token_hash: String,
    pub public_key_spki: String,
    pub scopes: Vec<String>,
    pub created_at_ms: i64,
    pub last_seen_ms: i64,
    pub last_connection_ms: Option<i64>,
    pub last_connection_type: Option<String>,
    pub revoked: bool,
    pub revoked_at_ms: Option<i64>,
}

impl DeviceRecord {
    pub fn to_dto(&self) -> PairedDeviceDto {
        PairedDeviceDto {
            device_id: self.device_id.clone(),
            label: self.label.clone(),
            scopes: self.scopes.clone(),
            last_seen_ms: self.last_seen_ms,
            revoked: self.revoked,
            connection_status: if self.revoked {
                "REVOKED".to_string()
            } else if self.last_seen_ms > 0
                && Utc::now().timestamp_millis() - self.last_seen_ms < 60_000
            {
                "CONNECTED".to_string()
            } else {
                "DISCONNECTED".to_string()
            },
            connection_type: self.last_connection_type.clone(),
            last_connection_ms: self.last_connection_ms,
            created_at_ms: self.created_at_ms,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionMeta {
    pub session_id: String,
    pub origin_device_id: String,
    pub origin_label: String,
    pub pinned: bool,
    pub status: String,
    pub execution_id: Option<String>,
    pub execution_origin_device_id: Option<String>,
    pub execution_origin_client_type: Option<String>,
    pub execution_started_at_ms: Option<i64>,
    pub execution_completed_at_ms: Option<i64>,
    pub last_seq: i64,
    pub context_tokens: u64,
}

impl SessionMeta {
    pub fn default_for(session_id: &str) -> Self {
        Self {
            session_id: session_id.to_string(),
            origin_device_id: "linux-desktop".to_string(),
            origin_label: "Linux".to_string(),
            pinned: false,
            status: "IDLE".to_string(),
            execution_id: None,
            execution_origin_device_id: None,
            execution_origin_client_type: None,
            execution_started_at_ms: None,
            execution_completed_at_ms: None,
            last_seq: 0,
            context_tokens: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct InteractionRecord {
    pub id: String,
    pub session_id: String,
    pub payload: InteractionRequestDto,
    pub state: String,
    pub resolved_by: Option<String>,
    pub submitted_summary: Option<String>,
    pub created_at_ms: i64,
    pub resolved_at_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct StoredEvent {
    pub row_id: i64,
    pub envelope: CoreEventEnvelope,
}

#[derive(Debug, Clone)]
pub struct IdempotentHit {
    pub request_hash: String,
    pub status: i64,
    pub response_json: String,
}

#[derive(Clone)]
pub struct MobileStore {
    conn: Arc<Mutex<Connection>>,
}

impl MobileStore {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create mobile db dir: {e}"))?;
        }
        let conn = Connection::open(path).map_err(|e| format!("open mobile db: {e}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(|e| format!("pragma mobile db: {e}"))?;
        conn.execute_batch(SCHEMA)
            .map_err(|e| format!("schema mobile db: {e}"))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        conn.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn with<T>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> Result<T, String> {
        let mut guard = self
            .conn
            .lock()
            .map_err(|_| "mobile db lock poisoned".to_string())?;
        f(&mut guard).map_err(|e| format!("mobile db error: {e}"))
    }

    // ---- devices -------------------------------------------------------

    pub fn create_device(&self, device: &DeviceRecord) -> Result<(), String> {
        let scopes = serde_json::to_string(&device.scopes).map_err(|e| e.to_string())?;
        self.with(|conn| {
            conn.execute(
                "INSERT INTO devices (device_id, label, token_hash, public_key_spki, scopes,
                    created_at_ms, last_seen_ms, last_connection_ms, last_connection_type,
                    revoked, revoked_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(device_id) DO UPDATE SET
                    label = excluded.label,
                    token_hash = excluded.token_hash,
                    public_key_spki = excluded.public_key_spki,
                    scopes = excluded.scopes,
                    last_seen_ms = excluded.last_seen_ms,
                    revoked = excluded.revoked,
                    revoked_at_ms = excluded.revoked_at_ms",
                params![
                    device.device_id,
                    device.label,
                    device.token_hash,
                    device.public_key_spki,
                    scopes,
                    device.created_at_ms,
                    device.last_seen_ms,
                    device.last_connection_ms,
                    device.last_connection_type,
                    device.revoked as i64,
                    device.revoked_at_ms,
                ],
            )?;
            Ok(())
        })
    }

    pub fn get_device(&self, device_id: &str) -> Result<Option<DeviceRecord>, String> {
        self.with(|conn| {
            let row = conn
                .query_row(
                    "SELECT device_id, label, token_hash, public_key_spki, scopes, created_at_ms,
                            last_seen_ms, last_connection_ms, last_connection_type, revoked, revoked_at_ms
                     FROM devices WHERE device_id = ?1",
                    params![device_id],
                    map_device_row,
                )
                .optional()?;
            match row {
                Some(Ok(d)) => Ok(Some(d)),
                Some(Err(e)) => Err(rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))),
                None => Ok(None),
            }
        })
    }

    pub fn get_device_by_token_hash(&self, hash: &str) -> Result<Option<DeviceRecord>, String> {
        self.with(|conn| {
            let row = conn
                .query_row(
                    "SELECT device_id, label, token_hash, public_key_spki, scopes, created_at_ms,
                            last_seen_ms, last_connection_ms, last_connection_type, revoked, revoked_at_ms
                     FROM devices WHERE token_hash = ?1",
                    params![hash],
                    map_device_row,
                )
                .optional()?;
            match row {
                Some(Ok(d)) => Ok(Some(d)),
                Some(Err(e)) => Err(rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))),
                None => Ok(None),
            }
        })
    }

    pub fn list_devices(&self) -> Result<Vec<DeviceRecord>, String> {
        self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT device_id, label, token_hash, public_key_spki, scopes, created_at_ms,
                        last_seen_ms, last_connection_ms, last_connection_type, revoked, revoked_at_ms
                 FROM devices ORDER BY created_at_ms ASC",
            )?;
            let rows = stmt.query_map([], map_device_row)?;
            let mut out = Vec::new();
            for row in rows {
                match row? {
                    Ok(d) => out.push(d),
                    Err(e) => return Err(rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))),
                }
            }
            Ok(out)
        })
    }

    pub fn revoke_device(&self, device_id: &str) -> Result<bool, String> {
        let now = Utc::now().timestamp_millis();
        self.with(|conn| {
            let changed = conn.execute(
                "UPDATE devices SET revoked = 1, revoked_at_ms = ?2 WHERE device_id = ?1 AND revoked = 0",
                params![device_id, now],
            )?;
            Ok(changed > 0)
        })
    }

    pub fn touch_device(
        &self,
        device_id: &str,
        connection_type: Option<&str>,
        update_connection: bool,
    ) -> Result<(), String> {
        let now = Utc::now().timestamp_millis();
        self.with(|conn| {
            conn.execute(
                "UPDATE devices SET last_seen_ms = ?2,
                    last_connection_ms = CASE WHEN ?3 = 1 THEN ?2 ELSE last_connection_ms END,
                    last_connection_type = CASE WHEN ?4 IS NOT NULL THEN ?4 ELSE last_connection_type END
                 WHERE device_id = ?1",
                params![device_id, now, update_connection as i64, connection_type],
            )?;
            Ok(())
        })
    }

    // ---- pairing -------------------------------------------------------

    pub fn insert_challenge(
        &self,
        challenge: &str,
        expires_at_ms: i64,
        scopes: &[String],
    ) -> Result<(), String> {
        let scopes = serde_json::to_string(scopes).map_err(|e| e.to_string())?;
        let now = Utc::now().timestamp_millis();
        self.with(|conn| {
            conn.execute(
                "INSERT INTO pairing_challenges (challenge, created_at_ms, expires_at_ms, scopes)
                 VALUES (?1, ?2, ?3, ?4)",
                params![challenge, now, expires_at_ms, scopes],
            )?;
            // Opportunistic cleanup of long-expired challenges.
            conn.execute(
                "DELETE FROM pairing_challenges WHERE expires_at_ms < ?1",
                params![now - 86_400_000],
            )?;
            Ok(())
        })
    }

    /// Atomically consumes an unused, unexpired challenge. Returns its scopes.
    pub fn consume_challenge(&self, challenge: &str) -> Result<Option<Vec<String>>, String> {
        let now = Utc::now().timestamp_millis();
        self.with(|conn| {
            let tx = conn.transaction()?;
            let row: Option<(i64, String, Option<i64>)> = tx
                .query_row(
                    "SELECT expires_at_ms, scopes, used_at_ms FROM pairing_challenges WHERE challenge = ?1",
                    params![challenge],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((expires_at_ms, scopes, used_at_ms)) = row else {
                return Ok(None);
            };
            if used_at_ms.is_some() || expires_at_ms <= now {
                return Ok(None);
            }
            tx.execute(
                "UPDATE pairing_challenges SET used_at_ms = ?2 WHERE challenge = ?1 AND used_at_ms IS NULL",
                params![challenge, now],
            )?;
            tx.commit()?;
            Ok(Some(
                serde_json::from_str::<Vec<String>>(&scopes).unwrap_or_default(),
            ))
        })
    }

    // ---- session metadata ---------------------------------------------

    pub fn get_session_meta(&self, session_id: &str) -> Result<SessionMeta, String> {
        self.with(|conn| {
            let row = conn
                .query_row(
                    "SELECT session_id, origin_device_id, origin_label, pinned, status,
                            execution_id, execution_origin_device_id, execution_origin_client_type,
                            execution_started_at_ms, execution_completed_at_ms, last_seq, context_tokens
                     FROM session_meta WHERE session_id = ?1",
                    params![session_id],
                    map_meta_row,
                )
                .optional()?;
            Ok(row.unwrap_or_else(|| SessionMeta::default_for(session_id)))
        })
    }

    pub fn ensure_session_meta(
        &self,
        session_id: &str,
        origin_device_id: &str,
        origin_label: &str,
    ) -> Result<SessionMeta, String> {
        let existing = self.get_session_meta(session_id)?;
        // Insert if missing; do not overwrite existing values.
        self.with(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO session_meta (session_id, origin_device_id, origin_label)
                 VALUES (?1, ?2, ?3)",
                params![session_id, origin_device_id, origin_label],
            )?;
            Ok(())
        })?;
        let _ = existing;
        self.get_session_meta(session_id)
    }

    pub fn save_session_meta(&self, meta: &SessionMeta) -> Result<(), String> {
        self.with(|conn| {
            conn.execute(
                "INSERT INTO session_meta (session_id, origin_device_id, origin_label, pinned, status,
                    execution_id, execution_origin_device_id, execution_origin_client_type,
                    execution_started_at_ms, execution_completed_at_ms, last_seq, context_tokens)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(session_id) DO UPDATE SET
                    origin_device_id = excluded.origin_device_id,
                    origin_label = excluded.origin_label,
                    pinned = excluded.pinned,
                    status = excluded.status,
                    execution_id = excluded.execution_id,
                    execution_origin_device_id = excluded.execution_origin_device_id,
                    execution_origin_client_type = excluded.execution_origin_client_type,
                    execution_started_at_ms = excluded.execution_started_at_ms,
                    execution_completed_at_ms = excluded.execution_completed_at_ms,
                    last_seq = excluded.last_seq,
                    context_tokens = excluded.context_tokens",
                params![
                    meta.session_id,
                    meta.origin_device_id,
                    meta.origin_label,
                    meta.pinned as i64,
                    meta.status,
                    meta.execution_id,
                    meta.execution_origin_device_id,
                    meta.execution_origin_client_type,
                    meta.execution_started_at_ms,
                    meta.execution_completed_at_ms,
                    meta.last_seq,
                    meta.context_tokens as i64,
                ],
            )?;
            Ok(())
        })
    }

    pub fn set_pinned(&self, session_id: &str, pinned: bool) -> Result<(), String> {
        self.ensure_session_meta(session_id, "linux-desktop", "Linux")?;
        self.with(|conn| {
            conn.execute(
                "UPDATE session_meta SET pinned = ?2 WHERE session_id = ?1",
                params![session_id, pinned as i64],
            )?;
            Ok(())
        })
    }

    pub fn start_execution(
        &self,
        session_id: &str,
        execution_id: &str,
        origin_device_id: &str,
        origin_label: &str,
        origin_client_type: &str,
        started_at_ms: i64,
    ) -> Result<(), String> {
        self.ensure_session_meta(session_id, origin_device_id, origin_label)?;
        self.with(|conn| {
            conn.execute(
                "UPDATE session_meta SET
                    origin_device_id = CASE WHEN ?2 = 'linux-desktop' AND ?3 = 'Linux' THEN origin_device_id ELSE ?2 END,
                    origin_label = CASE WHEN ?2 = 'linux-desktop' AND ?3 = 'Linux' THEN origin_label ELSE ?3 END,
                    status = 'RUNNING',
                    execution_id = ?4,
                    execution_origin_device_id = ?2,
                    execution_origin_client_type = ?5,
                    execution_started_at_ms = ?6,
                    execution_completed_at_ms = NULL
                 WHERE session_id = ?1",
                params![
                    session_id,
                    origin_device_id,
                    origin_label,
                    execution_id,
                    origin_client_type,
                    started_at_ms
                ],
            )?;
            Ok(())
        })
    }

    pub fn set_session_status(&self, session_id: &str, status: &str) -> Result<(), String> {
        self.ensure_session_meta(session_id, "linux-desktop", "Linux")?;
        self.with(|conn| {
            conn.execute(
                "UPDATE session_meta SET status = ?2 WHERE session_id = ?1",
                params![session_id, status],
            )?;
            Ok(())
        })
    }

    pub fn finish_execution(
        &self,
        session_id: &str,
        execution_id: &str,
        status: &str,
        completed_at_ms: i64,
    ) -> Result<bool, String> {
        self.with(|conn| {
            let changed = conn.execute(
                "UPDATE session_meta SET status = ?3, execution_completed_at_ms = ?4
                 WHERE session_id = ?1 AND execution_id = ?2",
                params![session_id, execution_id, status, completed_at_ms],
            )?;
            Ok(changed > 0)
        })
    }

    pub fn finish_current_execution(
        &self,
        session_id: &str,
        status: &str,
        completed_at_ms: i64,
    ) -> Result<(), String> {
        self.ensure_session_meta(session_id, "linux-desktop", "Linux")?;
        self.with(|conn| {
            conn.execute(
                "UPDATE session_meta SET status = ?2, execution_completed_at_ms = ?3
                 WHERE session_id = ?1",
                params![session_id, status, completed_at_ms],
            )?;
            Ok(())
        })
    }

    pub fn set_context_tokens(&self, session_id: &str, tokens: u64) -> Result<(), String> {
        self.ensure_session_meta(session_id, "linux-desktop", "Linux")?;
        self.with(|conn| {
            conn.execute(
                "UPDATE session_meta SET context_tokens = ?2 WHERE session_id = ?1",
                params![session_id, tokens as i64],
            )?;
            Ok(())
        })
    }

    // ---- interactions --------------------------------------------------

    pub fn upsert_interaction(&self, record: &InteractionRecord) -> Result<(), String> {
        let payload = serde_json::to_string(&record.payload).map_err(|e| e.to_string())?;
        self.with(|conn| {
            conn.execute(
                "INSERT INTO interactions (id, session_id, interaction_type, payload_json, state,
                    resolved_by, submitted_summary, created_at_ms, resolved_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(id) DO UPDATE SET
                    payload_json = excluded.payload_json,
                    state = excluded.state,
                    resolved_by = excluded.resolved_by,
                    submitted_summary = excluded.submitted_summary,
                    resolved_at_ms = excluded.resolved_at_ms",
                params![
                    record.id,
                    record.session_id,
                    record.payload.interaction_type,
                    payload,
                    record.state,
                    record.resolved_by,
                    record.submitted_summary,
                    record.created_at_ms,
                    record.resolved_at_ms,
                ],
            )?;
            Ok(())
        })
    }

    pub fn get_interaction(&self, id: &str) -> Result<Option<InteractionRecord>, String> {
        self.with(|conn| {
            let row = conn
                .query_row(
                    "SELECT id, session_id, payload_json, state, resolved_by, submitted_summary,
                            created_at_ms, resolved_at_ms
                     FROM interactions WHERE id = ?1",
                    params![id],
                    map_interaction_row,
                )
                .optional()?;
            match row {
                Some(Ok(r)) => Ok(Some(r)),
                Some(Err(e)) => Err(rusqlite::Error::FromSqlConversionFailure(
                    2,
                    rusqlite::types::Type::Text,
                    Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
                )),
                None => Ok(None),
            }
        })
    }

    pub fn list_interactions(&self, session_id: &str) -> Result<Vec<InteractionRecord>, String> {
        self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, session_id, payload_json, state, resolved_by, submitted_summary,
                        created_at_ms, resolved_at_ms
                 FROM interactions WHERE session_id = ?1 ORDER BY created_at_ms ASC",
            )?;
            let rows = stmt.query_map(params![session_id], map_interaction_row)?;
            let mut out = Vec::new();
            for row in rows {
                match row? {
                    Ok(r) => out.push(r),
                    Err(e) => {
                        return Err(rusqlite::Error::FromSqlConversionFailure(
                            2,
                            rusqlite::types::Type::Text,
                            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
                        ));
                    }
                }
            }
            Ok(out)
        })
    }

    pub fn count_pending_interactions(&self, session_id: &str) -> Result<u32, String> {
        self.with(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM interactions WHERE session_id = ?1 AND state = 'pending'",
                params![session_id],
                |r| r.get(0),
            )?;
            Ok(count.max(0) as u32)
        })
    }

    /// Atomically claims a pending interaction for a single resolver.
    pub fn claim_interaction(&self, id: &str) -> Result<bool, String> {
        self.with(|conn| {
            let changed = conn.execute(
                "UPDATE interactions SET state = 'resolving' WHERE id = ?1 AND state = 'pending'",
                params![id],
            )?;
            Ok(changed == 1)
        })
    }

    pub fn resolve_interaction(
        &self,
        id: &str,
        state: &str,
        resolved_by: &str,
        summary: Option<&str>,
    ) -> Result<bool, String> {
        let now = Utc::now().timestamp_millis();
        self.with(|conn| {
            let changed = conn.execute(
                "UPDATE interactions SET state = ?2, resolved_by = ?3, submitted_summary = COALESCE(?4, submitted_summary),
                    resolved_at_ms = ?5
                 WHERE id = ?1 AND state IN ('pending', 'resolving')",
                params![id, state, resolved_by, summary, now],
            )?;
            Ok(changed > 0)
        })
    }

    // ---- events --------------------------------------------------------

    /// Persists an event with a dense per-session sequence number. The global
    /// row id is the replay order; event_id is the opaque reconnect cursor.
    pub fn append_event(
        &self,
        project_id: Option<&str>,
        session_id: Option<&str>,
        origin_device_id: Option<&str>,
        event_type: &str,
        payload_json: &str,
    ) -> Result<StoredEvent, String> {
        let now = Utc::now().timestamp_millis();
        let event_id = homecode_core::id::ascending(homecode_core::id::Prefix::Event);
        self.with(|conn| {
            let tx = conn.transaction()?;
            let session_seq = if let Some(sid) = session_id {
                tx.execute(
                    "INSERT OR IGNORE INTO session_meta (session_id) VALUES (?1)",
                    params![sid],
                )?;
                tx.execute(
                    "UPDATE session_meta SET last_seq = last_seq + 1 WHERE session_id = ?1",
                    params![sid],
                )?;
                tx.query_row(
                    "SELECT last_seq FROM session_meta WHERE session_id = ?1",
                    params![sid],
                    |r| r.get::<_, i64>(0),
                )?
            } else {
                0
            };
            tx.execute(
                "INSERT INTO events (event_id, project_id, session_id, session_seq, origin_device_id,
                    timestamp_ms, event_type, payload_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    event_id,
                    project_id,
                    session_id,
                    session_seq,
                    origin_device_id,
                    now,
                    event_type,
                    payload_json
                ],
            )?;
            let row_id = tx.last_insert_rowid();
            // Bound event history so the SQLite database cannot grow without limit.
            if row_id % 256 == 0 && row_id > MAX_EVENTS {
                tx.execute(
                    "DELETE FROM events WHERE row_id <= ?1",
                    params![row_id - MAX_EVENTS],
                )?;
            }
            tx.commit()?;
            Ok(StoredEvent {
                row_id,
                envelope: CoreEventEnvelope {
                    event_id,
                    seq: session_seq,
                    protocol_version: PROTOCOL_VERSION.to_string(),
                    project_id: project_id.map(str::to_string),
                    session_id: session_id.map(str::to_string),
                    origin_device_id: origin_device_id.map(str::to_string),
                    timestamp_ms: now,
                    event_type: event_type.to_string(),
                    payload_json: payload_json.to_string(),
                },
            })
        })
    }

    pub fn row_id_for_event(&self, event_id: &str) -> Result<Option<i64>, String> {
        self.with(|conn| {
            conn.query_row(
                "SELECT row_id FROM events WHERE event_id = ?1",
                params![event_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()
        })
    }

    pub fn min_event_row(&self) -> Result<Option<i64>, String> {
        self.with(|conn| {
            conn.query_row("SELECT MIN(row_id) FROM events", [], |r| {
                r.get::<_, Option<i64>>(0)
            })
        })
    }

    pub fn max_event_row(&self) -> Result<i64, String> {
        self.with(|conn| {
            conn.query_row("SELECT COALESCE(MAX(row_id), 0) FROM events", [], |r| {
                r.get::<_, i64>(0)
            })
        })
    }

    pub fn max_event_for_session_row(&self, session_id: &str) -> Result<i64, String> {
        self.with(|conn| {
            conn.query_row(
                "SELECT COALESCE(MAX(row_id), 0) FROM events WHERE session_id = ?1",
                params![session_id],
                |r| r.get::<_, i64>(0),
            )
        })
    }

    pub fn events_after(
        &self,
        after_row: i64,
        session_id: Option<&str>,
        project_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<StoredEvent>, String> {
        self.with(|conn| {
            let mut out = Vec::new();
            // Filtering in SQL keeps replay scans incremental on large logs.
            let sql = match (session_id.is_some(), project_id.is_some()) {
                (true, _) => "SELECT row_id, event_id, project_id, session_id, session_seq, origin_device_id,
                                     timestamp_ms, event_type, payload_json
                              FROM events WHERE row_id > ?1 AND session_id = ?2 ORDER BY row_id ASC LIMIT ?3",
                (false, true) => "SELECT row_id, event_id, project_id, session_id, session_seq, origin_device_id,
                                         timestamp_ms, event_type, payload_json
                                  FROM events WHERE row_id > ?1 AND project_id = ?2 ORDER BY row_id ASC LIMIT ?3",
                (false, false) => "SELECT row_id, event_id, project_id, session_id, session_seq, origin_device_id,
                                          timestamp_ms, event_type, payload_json
                                   FROM events WHERE row_id > ?1 ORDER BY row_id ASC LIMIT ?2",
            };
            match (session_id, project_id) {
                (Some(sid), _) => {
                    let mut stmt = conn.prepare(sql)?;
                    let rows = stmt.query_map(params![after_row, sid, limit as i64], map_event_row)?;
                    for r in rows {
                        match r? {
                            Ok(ev) => out.push(ev),
                            Err(e) => return Err(rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))),
                        }
                    }
                }
                (None, Some(pid)) => {
                    let mut stmt = conn.prepare(sql)?;
                    let rows = stmt.query_map(params![after_row, pid, limit as i64], map_event_row)?;
                    for r in rows {
                        match r? {
                            Ok(ev) => out.push(ev),
                            Err(e) => return Err(rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))),
                        }
                    }
                }
                (None, None) => {
                    let mut stmt = conn.prepare(sql)?;
                    let rows = stmt.query_map(params![after_row, limit as i64], map_event_row)?;
                    for r in rows {
                        match r? {
                            Ok(ev) => out.push(ev),
                            Err(e) => return Err(rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))),
                        }
                    }
                }
            }
            Ok(out)
        })
    }

    pub fn last_event_id_for_session(&self, session_id: &str) -> Result<String, String> {
        self.with(|conn| {
            conn.query_row(
                "SELECT event_id FROM events WHERE session_id = ?1 ORDER BY row_id DESC LIMIT 1",
                params![session_id],
                |r| r.get::<_, String>(0),
            )
            .optional()
        })
        .map(|v| v.unwrap_or_default())
    }

    pub fn last_event_id(&self) -> Result<Option<String>, String> {
        self.with(|conn| {
            conn.query_row(
                "SELECT event_id FROM events ORDER BY row_id DESC LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
        })
    }

    // ---- idempotency ---------------------------------------------------

    pub fn get_idempotency(
        &self,
        device_id: &str,
        key: &str,
    ) -> Result<Option<IdempotentHit>, String> {
        self.with(|conn| {
            conn.query_row(
                "SELECT request_hash, status, response_json FROM idempotency
                 WHERE device_id = ?1 AND key = ?2",
                params![device_id, key],
                |r| {
                    Ok(IdempotentHit {
                        request_hash: r.get(0)?,
                        status: r.get(1)?,
                        response_json: r.get(2)?,
                    })
                },
            )
            .optional()
        })
    }

    pub fn store_idempotency(
        &self,
        device_id: &str,
        key: &str,
        request_hash: &str,
        status: i64,
        response_json: &str,
    ) -> Result<(), String> {
        let now = Utc::now().timestamp_millis();
        self.with(|conn| {
            conn.execute(
                "INSERT INTO idempotency (device_id, key, request_hash, status, response_json, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(device_id, key) DO UPDATE SET
                    request_hash = excluded.request_hash,
                    status = excluded.status,
                    response_json = excluded.response_json,
                    created_at_ms = excluded.created_at_ms",
                params![device_id, key, request_hash, status, response_json, now],
            )?;
            Ok(())
        })
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>, String> {
        self.with(|conn| {
            conn.query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
                r.get::<_, String>(0)
            })
            .optional()
        })
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<(), String> {
        self.with(|conn| {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
            Ok(())
        })
    }
}

fn map_device_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<DeviceRecord, String>> {
    let scopes_raw: String = row.get(4)?;
    let scopes = match serde_json::from_str::<Vec<String>>(&scopes_raw) {
        Ok(v) => v,
        Err(e) => return Ok(Err(e.to_string())),
    };
    Ok(Ok(DeviceRecord {
        device_id: row.get(0)?,
        label: row.get(1)?,
        token_hash: row.get(2)?,
        public_key_spki: row.get(3)?,
        scopes,
        created_at_ms: row.get(5)?,
        last_seen_ms: row.get(6)?,
        last_connection_ms: row.get(7)?,
        last_connection_type: row.get(8)?,
        revoked: row.get::<_, i64>(9)? != 0,
        revoked_at_ms: row.get(10)?,
    }))
}

fn map_meta_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionMeta> {
    Ok(SessionMeta {
        session_id: row.get(0)?,
        origin_device_id: row.get(1)?,
        origin_label: row.get(2)?,
        pinned: row.get::<_, i64>(3)? != 0,
        status: row.get(4)?,
        execution_id: row.get(5)?,
        execution_origin_device_id: row.get(6)?,
        execution_origin_client_type: row.get(7)?,
        execution_started_at_ms: row.get(8)?,
        execution_completed_at_ms: row.get(9)?,
        last_seq: row.get(10)?,
        context_tokens: row.get::<_, i64>(11)?.max(0) as u64,
    })
}

fn map_interaction_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<InteractionRecord, String>> {
    let payload_raw: String = row.get(2)?;
    let payload = match serde_json::from_str::<InteractionRequestDto>(&payload_raw) {
        Ok(v) => v,
        Err(e) => return Ok(Err(e.to_string())),
    };
    let state: String = row.get(3)?;
    let resolved_by: Option<String> = row.get(4)?;
    let submitted_summary: Option<String> = row.get(5)?;
    let payload = InteractionRequestDto {
        resolved: state == "resolved" || state == "expired" || state == "cancelled",
        resolved_by: resolved_by.clone(),
        submitted_summary: submitted_summary.clone(),
        ..payload
    };
    Ok(Ok(InteractionRecord {
        id: row.get(0)?,
        session_id: row.get(1)?,
        payload,
        state,
        resolved_by,
        submitted_summary,
        created_at_ms: row.get(6)?,
        resolved_at_ms: row.get(7)?,
    }))
}

fn map_event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<StoredEvent, String>> {
    Ok(Ok(StoredEvent {
        row_id: row.get(0)?,
        envelope: CoreEventEnvelope {
            event_id: row.get(1)?,
            seq: row.get(4)?,
            protocol_version: PROTOCOL_VERSION.to_string(),
            project_id: row.get(2)?,
            session_id: row.get(3)?,
            origin_device_id: row.get(5)?,
            timestamp_ms: row.get(6)?,
            event_type: row.get(7)?,
            payload_json: row.get(8)?,
        },
    }))
}

pub type ScopeMap = BTreeMap<String, bool>;
