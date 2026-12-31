use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chrono::Utc;
use homecode_core::bus::BusEvent;
use homecode_core::ir::{
    DiffStatus, Message, MessageRole, Part, Session, SessionStatus, ToolStateKind,
};
use homecode_core::model_profile;
use homecode_core::paths::AppPaths;
use homecode_core::permission::Reply;
use homecode_session::SessionEngine;
use rand::RngCore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

use crate::dto::*;
use crate::identity::HostIdentity;
use crate::settings::{MobileSettings, write_private};
use crate::store::{DeviceRecord, InteractionRecord, MobileStore, SessionMeta, StoredEvent};
use crate::terminal::TerminalManager;

pub const ALLOWED_SCOPES: &[&str] = &[
    "sessions:read",
    "sessions:write",
    "approvals:write",
    "terminal:attach",
    "devices:revoke",
];

const PAIRING_TTL_MS: i64 = 120_000;

#[derive(Debug, Clone)]
pub struct AuthContext {
    pub device_id: String,
    pub label: String,
    pub scopes: Vec<String>,
    pub connection_type: String,
}

impl AuthContext {
    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|s| s == scope) || self.scopes.iter().any(|s| s == "*")
    }
}

#[derive(Debug, Clone)]
pub struct PairingBundle {
    pub uri: String,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Default)]
pub struct RuntimeStatus {
    pub listening: bool,
    pub bound_addr: Option<String>,
    pub active_connections: u32,
    pub relay_connected: bool,
}

pub struct MobileHub {
    pub engine: Arc<SessionEngine>,
    pub paths: AppPaths,
    pub store: MobileStore,
    pub identity: HostIdentity,
    settings: StdRwLock<MobileSettings>,
    terminal_manager: TerminalManager,
    event_tx: broadcast::Sender<StoredEvent>,
    revocation_tx: broadcast::Sender<String>,
    runtime: StdRwLock<RuntimeStatus>,
    started: AtomicBool,
    bus_started: AtomicBool,
    seen_subs: StdMutex<HashSet<String>>,
    pairing_rate: StdMutex<HashMap<String, Vec<Instant>>>,
    next_id: AtomicU64,
    pub command_lock: tokio::sync::Mutex<()>,
}

impl MobileHub {
    pub fn load(engine: Arc<SessionEngine>, paths: AppPaths) -> Result<Arc<Self>, String> {
        let settings = MobileSettings::load(&paths);
        let view = StdRwLock::new(settings.clone());
        let identity = HostIdentity::load_or_create(&paths.state, &settings.server_name)?;
        let store = MobileStore::open(&paths.state.join("mobile.sqlite"))?;
        let terminal_manager = TerminalManager::new(engine.worktree.clone());
        let (event_tx, _) = broadcast::channel(8192);
        let (revocation_tx, _) = broadcast::channel(256);
        Ok(Arc::new(Self {
            engine,
            paths,
            store,
            identity,
            settings: view,
            terminal_manager,
            event_tx,
            revocation_tx,
            runtime: StdRwLock::new(RuntimeStatus::default()),
            started: AtomicBool::new(false),
            bus_started: AtomicBool::new(false),
            seen_subs: StdMutex::new(HashSet::new()),
            pairing_rate: StdMutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            command_lock: tokio::sync::Mutex::new(()),
        }))
    }

    pub fn settings(&self) -> MobileSettings {
        self.settings.read().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn update_settings(
        &self,
        f: impl FnOnce(&mut MobileSettings),
    ) -> Result<MobileSettings, String> {
        let mut guard = self
            .settings
            .write()
            .map_err(|_| "settings lock poisoned".to_string())?;
        f(&mut guard);
        guard.save(&self.paths)?;
        Ok(guard.clone())
    }

    pub fn set_runtime(&self, f: impl FnOnce(&mut RuntimeStatus)) {
        if let Ok(mut guard) = self.runtime.write() {
            f(&mut guard);
        }
    }

    pub fn runtime_status(&self) -> RuntimeStatus {
        self.runtime.read().map(|r| r.clone()).unwrap_or_default()
    }

    pub fn effective_lan_url(&self) -> Option<String> {
        let settings = self.settings();
        settings
            .lan_url
            .clone()
            .or_else(|| derive_lan_url(&settings, self.runtime_status().bound_addr.as_deref()))
    }

    pub fn connect_status(&self) -> ConnectStatusDto {
        let settings = self.settings();
        let rt = self.runtime_status();
        ConnectStatusDto {
            enabled: settings.enabled,
            listening: rt.listening,
            lan_url: settings.lan_url.clone(),
            relay_url: settings.relay.as_ref().map(|r| r.public_url.clone()),
            relay_connected: rt.relay_connected,
            cert_pin_sha256: Some(self.identity.cert_pin_sha256.clone()),
            active_connections: rt.active_connections,
        }
    }

    pub fn terminal_manager(&self) -> &TerminalManager {
        &self.terminal_manager
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<StoredEvent> {
        self.event_tx.subscribe()
    }

    pub fn subscribe_revocations(&self) -> broadcast::Receiver<String> {
        self.revocation_tx.subscribe()
    }

    pub fn ensure_bus_listener(self: &Arc<Self>) {
        if self.bus_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let hub = Arc::clone(self);
        let mut rx = self.engine.bus.subscribe();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => hub.handle_bus_event(ev),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // A lagged internal bus means some events were not indexed.
                        // Tell all SSE clients to reconcile via snapshot.
                        hub.broadcast_ephemeral(
                            None,
                            None,
                            "snapshot.required",
                            json!({"reason":"event_log_lagged"}),
                        );
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        let hub = Arc::clone(self);
        let mut lifecycle = self.terminal_manager.subscribe_lifecycle();
        tokio::spawn(async move {
            loop {
                match lifecycle.recv().await {
                    Ok(ev) => {
                        let event_type = if ev.status == "EXITED" {
                            "terminal.exited"
                        } else {
                            "terminal.updated"
                        };
                        let payload = json!({
                            "terminalId": ev.terminal_id,
                            "sessionId": ev.session_id,
                            "status": ev.status,
                            "exitCode": ev.exit_code,
                            "lastOffset": ev.offset,
                        });
                        let project = hub.engine.project.id.clone();
                        hub.persist_and_broadcast(
                            Some(&project),
                            Some(&ev.session_id),
                            None,
                            event_type,
                            payload,
                        );
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    pub fn mark_started(&self, bound_addr: &str) {
        self.started.store(true, Ordering::SeqCst);
        self.set_runtime(|rt| {
            rt.listening = true;
            rt.bound_addr = Some(bound_addr.to_string());
        });
    }

    pub fn mark_stopped(&self) {
        self.started.store(false, Ordering::SeqCst);
        self.set_runtime(|rt| {
            rt.listening = false;
            rt.active_connections = 0;
        });
    }

    // ---- auth & pairing ------------------------------------------------

    pub fn authenticate(&self, headers: &axum::http::HeaderMap) -> Result<AuthContext, ApiError> {
        let protocol = headers
            .get("x-homecode-protocol")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if protocol.is_empty() {
            return Err(ApiError::new(
                "INVALID_PROTOCOL",
                "Missing X-HomeCode-Protocol header",
            ));
        }
        if !protocol.starts_with("1.") {
            return Err(ApiError::new(
                "UPGRADE_REQUIRED",
                format!("Unsupported protocol version '{protocol}'"),
            ));
        }
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| ApiError::new("UNAUTHORIZED", "Missing Authorization header"))?;
        let token = auth
            .strip_prefix("Bearer ")
            .ok_or_else(|| ApiError::new("UNAUTHORIZED", "Expected Bearer device token"))?
            .trim();
        if token.is_empty() {
            return Err(ApiError::new("UNAUTHORIZED", "Empty device token"));
        }
        let device = self
            .store
            .get_device_by_token_hash(&hash_token(token))
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::new("UNAUTHORIZED", "Unknown or invalid device token"))?;
        if device.revoked {
            return Err(ApiError::new(
                "DEVICE_REVOKED",
                "This device has been revoked",
            ));
        }
        if let Some(claimed) = headers.get("x-device-id").and_then(|v| v.to_str().ok())
            && claimed != device.device_id
        {
            return Err(ApiError::new(
                "FORBIDDEN_SCOPE",
                "X-Device-Id does not match the authenticated device",
            ));
        }
        let connection_type = headers
            .get("x-homecode-route")
            .and_then(|v| v.to_str().ok())
            .filter(|s| matches!(*s, "lan" | "direct" | "relay"))
            .unwrap_or("lan")
            .to_string();
        let _ = self
            .store
            .touch_device(&device.device_id, Some(&connection_type), false);
        Ok(AuthContext {
            device_id: device.device_id,
            label: device.label,
            scopes: device.scopes,
            connection_type,
        })
    }

    pub fn require_scope(&self, ctx: &AuthContext, scope: &str) -> Result<(), ApiError> {
        if ctx.has_scope(scope) {
            Ok(())
        } else {
            Err(ApiError::new(
                "FORBIDDEN_SCOPE",
                format!("Device is not authorized for scope '{scope}'"),
            ))
        }
    }

    pub fn check_rate_limit(
        &self,
        key: &str,
        limit: usize,
        window: Duration,
    ) -> Result<(), ApiError> {
        let mut guard = self
            .pairing_rate
            .lock()
            .map_err(|_| ApiError::internal("rate limiter lock poisoned"))?;
        let now = Instant::now();
        let entry = guard.entry(key.to_string()).or_default();
        entry.retain(|t| now.duration_since(*t) < window);
        if entry.len() >= limit {
            return Err(ApiError::new(
                "RATE_LIMITED",
                "Too many requests; retry later",
            ));
        }
        entry.push(now);
        Ok(())
    }

    pub fn create_pairing_bundle(&self) -> Result<PairingBundle, String> {
        let settings = self.settings();
        let mut challenge_bytes = [0u8; 24];
        rand::rng().fill_bytes(&mut challenge_bytes);
        let challenge = URL_SAFE_NO_PAD.encode(challenge_bytes);
        let expires_at_ms = Utc::now().timestamp_millis() + PAIRING_TTL_MS;
        let scopes: Vec<String> = [
            "sessions:read",
            "sessions:write",
            "approvals:write",
            "terminal:attach",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        self.store
            .insert_challenge(&challenge, expires_at_ms, &scopes)
            .map_err(|e| e.to_string())?;

        let lan_url = settings
            .lan_url
            .clone()
            .or_else(|| derive_lan_url(&settings, self.runtime_status().bound_addr.as_deref()));
        let relay_url = settings.relay.as_ref().map(|r| r.public_url.clone());
        let primary = lan_url
            .clone()
            .or_else(|| relay_url.clone())
            .ok_or_else(|| "No LAN binding or relay URL configured".to_string())?;
        let mut params = vec![
            ("v".to_string(), "1".to_string()),
            ("url".to_string(), primary.clone()),
            ("challenge".to_string(), challenge),
            ("exp".to_string(), expires_at_ms.to_string()),
            ("pin".to_string(), self.identity.cert_pin_sha256.clone()),
            ("scopes".to_string(), scopes.join(",")),
        ];
        if let Some(lan) = lan_url {
            params.push(("lan".to_string(), lan));
        }
        if let Some(relay) = relay_url {
            params.push(("relay".to_string(), relay));
        }
        if let Some(relay) = &settings.relay
            && !relay.node_id.is_empty()
        {
            params.push(("nodeId".to_string(), relay.node_id.clone()));
        }
        params.push((
            "hostPub".to_string(),
            self.identity.public_key_spki_base64.clone(),
        ));
        let query = params
            .into_iter()
            .map(|(k, v)| format!("{}={}", url_encode(&k), url_encode(&v)))
            .collect::<Vec<_>>()
            .join("&");
        Ok(PairingBundle {
            uri: format!("homecode://pair?{query}"),
            expires_at_ms,
        })
    }

    pub fn exchange_pairing(
        &self,
        req: PairingExchangeRequest,
        remote_ip: &str,
    ) -> Result<PairingExchangeResponse, ApiError> {
        self.check_rate_limit(&format!("pair:{remote_ip}"), 12, Duration::from_secs(60))?;
        let now = Utc::now().timestamp_millis();
        if (now - req.timestamp_ms).abs() > 300_000 {
            return Err(ApiError::new(
                "CHALLENGE_EXPIRED",
                "Pairing request timestamp is outside the allowed window",
            ));
        }
        if req.challenge.len() < 16
            || req.challenge.len() > 256
            || !req
                .challenge
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            return Err(ApiError::new(
                "INVALID_PAIRING_CHALLENGE",
                "Malformed pairing challenge",
            ));
        }
        if req.device_id.len() < 3
            || req.device_id.len() > 80
            || !req
                .device_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        {
            return Err(ApiError::new(
                "INVALID_PAIRING_CHALLENGE",
                "Malformed device id",
            ));
        }
        if req.nonce.trim().is_empty() || req.nonce.len() > 128 {
            return Err(ApiError::new(
                "INVALID_PAIRING_CHALLENGE",
                "Malformed nonce",
            ));
        }
        let spki = STANDARD
            .decode(req.public_key_spki_base64.trim())
            .map_err(|_| {
                ApiError::new(
                    "INVALID_PAIRING_CHALLENGE",
                    "Device public key is not valid base64",
                )
            })?;
        if spki.len() < 64 || spki.len() > 1024 {
            return Err(ApiError::new(
                "INVALID_PAIRING_CHALLENGE",
                "Device public key has invalid length",
            ));
        }
        if openssl::pkey::PKey::public_key_from_der(&spki).is_err() {
            return Err(ApiError::new(
                "INVALID_PAIRING_CHALLENGE",
                "Device public key is not a valid SPKI key",
            ));
        }

        let challenge_scopes = self
            .store
            .consume_challenge(&req.challenge)
            .map_err(ApiError::internal)?;
        let Some(mut scopes) = challenge_scopes else {
            // Distinguish used vs expired/unknown without leaking too much.
            return Err(ApiError::new(
                "CHALLENGE_EXPIRED",
                "Pairing challenge is expired, used, or unknown; generate a fresh QR code",
            ));
        };
        if !req.requested_scopes.is_empty() {
            scopes.retain(|s| req.requested_scopes.iter().any(|r| r == s));
        }
        scopes.retain(|s| ALLOWED_SCOPES.contains(&s.as_str()));
        if scopes.is_empty() {
            return Err(ApiError::new(
                "FORBIDDEN_SCOPE",
                "No valid scopes requested",
            ));
        }
        let mut token_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut token_bytes);
        let token = URL_SAFE_NO_PAD.encode(token_bytes);
        let label = req.device_label.trim().chars().take(64).collect::<String>();
        let label = if label.is_empty() {
            "Android device".to_string()
        } else {
            label
        };
        let existing = self
            .store
            .get_device(&req.device_id)
            .map_err(ApiError::internal)?;
        let device = DeviceRecord {
            device_id: req.device_id.clone(),
            label,
            token_hash: hash_token(&token),
            public_key_spki: STANDARD.encode(&spki),
            scopes: scopes.clone(),
            created_at_ms: existing.as_ref().map(|d| d.created_at_ms).unwrap_or(now),
            last_seen_ms: now,
            last_connection_ms: Some(now),
            last_connection_type: Some("lan".to_string()),
            revoked: false,
            revoked_at_ms: None,
        };
        self.store
            .create_device(&device)
            .map_err(ApiError::internal)?;
        Ok(PairingExchangeResponse {
            device_id: req.device_id,
            device_token: token,
            server_id: self.identity.server_id.clone(),
            server_name: {
                let s = self.settings().server_name;
                if s.trim().is_empty() {
                    "HomeCode Core".to_string()
                } else {
                    s
                }
            },
            granted_scopes: scopes,
            protocol_version: PROTOCOL_VERSION.to_string(),
            cert_pin_sha256: Some(self.identity.cert_pin_sha256.clone()),
            expires_at_ms: None,
        })
    }

    pub fn revoke_device(&self, device_id: &str) -> Result<bool, ApiError> {
        let changed = self
            .store
            .revoke_device(device_id)
            .map_err(ApiError::internal)?;
        if changed {
            let _ = self.revocation_tx.send(device_id.to_string());
        }
        Ok(changed)
    }

    pub fn list_devices(&self) -> Result<Vec<PairedDeviceDto>, ApiError> {
        let devices = self.store.list_devices().map_err(ApiError::internal)?;
        Ok(devices.iter().map(|d| d.to_dto()).collect())
    }

    // ---- events --------------------------------------------------------

    pub fn persist_and_broadcast(
        &self,
        project_id: Option<&str>,
        session_id: Option<&str>,
        origin_device_id: Option<&str>,
        event_type: &str,
        payload: Value,
    ) -> Option<StoredEvent> {
        let payload_json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
        match self.store.append_event(
            project_id,
            session_id,
            origin_device_id,
            event_type,
            &payload_json,
        ) {
            Ok(stored) => {
                let _ = self.event_tx.send(stored.clone());
                Some(stored)
            }
            Err(err) => {
                tracing::error!("failed to persist mobile event {event_type}: {err}");
                None
            }
        }
    }

    pub fn broadcast_ephemeral(
        &self,
        project_id: Option<&str>,
        session_id: Option<&str>,
        event_type: &str,
        payload: Value,
    ) {
        let payload_json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
        let now = Utc::now().timestamp_millis();
        let event_id = format!(
            "evt_live_{}_{}",
            now,
            self.next_id.fetch_add(1, Ordering::Relaxed)
        );
        let stored = StoredEvent {
            row_id: 0,
            envelope: CoreEventEnvelope {
                event_id,
                seq: 0,
                protocol_version: PROTOCOL_VERSION.to_string(),
                project_id: project_id.map(str::to_string),
                session_id: session_id.map(str::to_string),
                origin_device_id: None,
                timestamp_ms: now,
                event_type: event_type.to_string(),
                payload_json,
            },
        };
        let _ = self.event_tx.send(stored);
    }

    fn handle_bus_event(&self, event: BusEvent) {
        match event {
            BusEvent::ServerConnected {} | BusEvent::ServerHeartbeat {} => {}
            BusEvent::SessionUpdated { info } => {
                let session = *info;
                self.observe_session_update(&session);
            }
            BusEvent::SessionDeleted { session_id } => {
                let _ = self.store.set_session_status(&session_id, "IDLE");
                self.persist_and_broadcast(
                    Some(&self.engine.project.id),
                    Some(&session_id),
                    None,
                    "session.deleted",
                    json!({"sessionId": session_id}),
                );
            }
            BusEvent::SessionStatus { session_id, status } => match status {
                SessionStatus::Busy => {
                    self.ensure_execution_started(&session_id, None, None);
                    self.persist_and_broadcast(
                        Some(&self.engine.project.id),
                        Some(&session_id),
                        None,
                        "session.state",
                        json!({"sessionId": session_id, "status": "RUNNING"}),
                    );
                }
                SessionStatus::Retry {
                    attempt,
                    message,
                    next,
                } => {
                    self.ensure_execution_started(&session_id, None, None);
                    self.persist_and_broadcast(
                        Some(&self.engine.project.id),
                        Some(&session_id),
                        None,
                        "session.state",
                        json!({
                            "sessionId": session_id,
                            "status": "RUNNING",
                            "retry": {"attempt": attempt, "message": message, "next": next}
                        }),
                    );
                }
                SessionStatus::Idle => {
                    self.handle_idle(&session_id);
                }
            },
            BusEvent::SessionIdle { session_id } => {
                self.handle_idle(&session_id);
            }
            BusEvent::SessionError { session_id, error } => {
                let now = Utc::now().timestamp_millis();
                let _ = self
                    .store
                    .finish_current_execution(&session_id, "FAILED", now);
                self.persist_and_broadcast(
                    Some(&self.engine.project.id),
                    Some(&session_id),
                    None,
                    "session.failed",
                    json!({"sessionId": session_id, "error": error}),
                );
                self.emit_subagent_status_if_child(&session_id, "FAILED");
            }
            BusEvent::MessageUpdated { info } => {
                self.handle_message_updated(&info);
            }
            BusEvent::PartUpdated { part } => {
                self.handle_part_updated(&part);
            }
            BusEvent::PartDelta {
                session_id,
                message_id,
                part_id,
                field,
                delta,
            } => {
                let payload = json!({
                    "messageId": message_id,
                    "delta": delta,
                    "partId": part_id,
                    "field": field,
                    "reasoning": field == "reasoning",
                });
                self.broadcast_ephemeral(
                    Some(&self.engine.project.id),
                    Some(&session_id),
                    "message.delta",
                    payload,
                );
            }
            BusEvent::PermissionAsked {
                id,
                session_id,
                permission,
                patterns,
                metadata,
                always,
            } => {
                self.handle_permission_asked(
                    &id,
                    &session_id,
                    &permission,
                    &patterns,
                    &metadata,
                    &always,
                );
            }
            BusEvent::PermissionReplied {
                session_id,
                request_id,
                reply,
            } => {
                self.handle_interaction_resolved(
                    &request_id,
                    &session_id,
                    None,
                    "resolved",
                    Some(&reply),
                    Some(&format!("Reply: {reply}")),
                );
            }
            BusEvent::QuestionAsked {
                id,
                session_id,
                questions,
            } => {
                self.handle_question_asked(&id, &session_id, &questions);
            }
            BusEvent::QuestionReplied {
                session_id,
                request_id,
                answers,
            } => {
                let summary = serde_json::to_string(&answers).unwrap_or_default();
                self.handle_interaction_resolved(
                    &request_id,
                    &session_id,
                    None,
                    "resolved",
                    Some("answered"),
                    Some(&summary),
                );
            }
            BusEvent::QuestionRejected {
                session_id,
                request_id,
            } => {
                self.handle_interaction_resolved(
                    &request_id,
                    &session_id,
                    None,
                    "rejected",
                    Some("rejected"),
                    Some("Dismissed"),
                );
            }
            BusEvent::TodoUpdated { session_id, todos } => {
                let plan: Vec<PlanStepDto> = todos
                    .iter()
                    .enumerate()
                    .map(|(i, t)| PlanStepDto {
                        id: format!("step_{i}"),
                        title: t.content.clone(),
                        status: todo_status_name(&t.status).to_string(),
                        detail: None,
                    })
                    .collect();
                self.persist_and_broadcast(
                    Some(&self.engine.project.id),
                    Some(&session_id),
                    None,
                    "plan.updated",
                    json!({"sessionId": session_id, "plan": plan}),
                );
            }
            BusEvent::FileEdited { file } => {
                self.persist_and_broadcast(
                    Some(&self.engine.project.id),
                    None,
                    None,
                    "diff.updated",
                    json!({"file": file}),
                );
            }
            BusEvent::VcsBranchUpdated { branch } => {
                self.persist_and_broadcast(
                    Some(&self.engine.project.id),
                    None,
                    None,
                    "vcs.branch.updated",
                    json!({"branch": branch}),
                );
            }
            BusEvent::BackgroundTaskStarted {
                session_id,
                task_id,
                description,
            } => {
                self.persist_and_broadcast(
                    Some(&self.engine.project.id),
                    Some(&session_id),
                    None,
                    "background_task.started",
                    json!({"taskId": task_id, "description": description}),
                );
            }
            BusEvent::BackgroundTaskCompleted {
                session_id,
                task_id,
                description,
                output_path,
                output_tail,
                exit_code,
            } => {
                self.persist_and_broadcast(
                    Some(&self.engine.project.id),
                    Some(&session_id),
                    None,
                    "background_task.completed",
                    json!({
                        "taskId": task_id,
                        "description": description,
                        "outputPath": output_path,
                        "outputTail": output_tail,
                        "exitCode": exit_code,
                    }),
                );
            }
        }
    }

    fn observe_session_update(&self, session: &Session) {
        let meta = match self.store.get_session_meta(&session.id) {
            Ok(m) => m,
            Err(_) => return,
        };
        if session.parent_id.is_some() {
            let first_seen = self
                .seen_subs
                .lock()
                .map(|mut set| set.insert(session.id.clone()))
                .unwrap_or(false);
            let event_type = if first_seen {
                "subagent.started"
            } else {
                "subagent.updated"
            };
            self.persist_and_broadcast(
                Some(&self.engine.project.id),
                Some(&session.id),
                None,
                event_type,
                json!({
                    "subAgentId": session.id,
                    "parentSessionId": session.parent_id,
                    "name": session.title,
                    "status": meta.status,
                }),
            );
        } else {
            self.persist_and_broadcast(
                Some(&self.engine.project.id),
                Some(&session.id),
                Some(&meta.origin_device_id),
                "session.updated",
                json!({"sessionId": session.id, "title": session.title, "status": meta.status}),
            );
        }
    }

    fn ensure_execution_started(
        &self,
        session_id: &str,
        device_id: Option<&str>,
        label: Option<&str>,
    ) -> String {
        let meta = self
            .store
            .get_session_meta(session_id)
            .unwrap_or_else(|_| SessionMeta::default_for(session_id));
        if meta.status == "RUNNING" && meta.execution_id.is_some() {
            return meta.execution_id.unwrap_or_default();
        }
        let exec_id = format!(
            "exec_{}",
            homecode_core::id::ascending(homecode_core::id::Prefix::Job)
        );
        let now = Utc::now().timestamp_millis();
        let device = device_id.unwrap_or("linux-desktop");
        let label = label.unwrap_or("Linux");
        let client_type = if device_id.is_some() {
            "android"
        } else {
            "desktop"
        };
        let _ = self
            .store
            .start_execution(session_id, &exec_id, device, label, client_type, now);
        exec_id
    }

    pub fn record_execution_start(
        &self,
        session_id: &str,
        device_id: &str,
        label: &str,
        client_type: &str,
    ) -> String {
        let exec_id = format!(
            "exec_{}",
            homecode_core::id::ascending(homecode_core::id::Prefix::Job)
        );
        let now = Utc::now().timestamp_millis();
        let _ =
            self.store
                .start_execution(session_id, &exec_id, device_id, label, client_type, now);
        exec_id
    }

    fn handle_idle(&self, session_id: &str) {
        let meta = self
            .store
            .get_session_meta(session_id)
            .unwrap_or_else(|_| SessionMeta::default_for(session_id));
        if meta.execution_completed_at_ms.is_some()
            && matches!(meta.status.as_str(), "COMPLETED" | "FAILED" | "INTERRUPTED")
        {
            // Engine emits both SessionStatus::Idle and SessionIdle; complete once.
            return;
        }
        let now = Utc::now().timestamp_millis();
        let final_status = match meta.status.as_str() {
            "FAILED" => "FAILED",
            "INTERRUPTED" => "INTERRUPTED",
            "RUNNING" | "QUEUED" | "WAITING_INPUT" | "WAITING_APPROVAL" | "IDLE" => "COMPLETED",
            other => other,
        };
        let _ = self
            .store
            .finish_current_execution(session_id, final_status, now);
        let event_type = match final_status {
            "COMPLETED" => "session.completed",
            "FAILED" => "session.state",
            _ => "session.state",
        };
        self.persist_and_broadcast(
            Some(&self.engine.project.id),
            Some(session_id),
            None,
            event_type,
            json!({"sessionId": session_id, "status": final_status}),
        );
        let sub_status = match final_status {
            "COMPLETED" => "COMPLETED",
            "FAILED" => "FAILED",
            "INTERRUPTED" => "INTERRUPTED",
            _ => "IDLE",
        };
        self.emit_subagent_status_if_child(session_id, sub_status);
    }

    fn emit_subagent_status_if_child(&self, session_id: &str, status: &str) {
        if let Ok(Some(session)) = self.engine.store.get_session(session_id)
            && session.parent_id.is_some()
        {
            let (event_type, payload_status) = match status {
                "COMPLETED" => ("subagent.completed", "COMPLETED"),
                "FAILED" => ("subagent.failed", "FAILED"),
                _ => ("subagent.updated", status),
            };
            self.persist_and_broadcast(
                Some(&self.engine.project.id),
                Some(session_id),
                None,
                event_type,
                json!({
                    "subAgentId": session_id,
                    "parentSessionId": session.parent_id,
                    "name": session.title,
                    "status": payload_status,
                }),
            );
        }
    }

    fn handle_message_updated(&self, message: &Message) {
        if let Ok(Some(session)) = self.engine.store.get_session(&message.session_id)
            && session.parent_id.is_some()
        {
            self.persist_and_broadcast(
                Some(&self.engine.project.id),
                Some(&message.session_id),
                None,
                "subagent.updated",
                json!({"subAgentId": message.session_id, "parentSessionId": session.parent_id}),
            );
        }
        let dto = message_dto(message);
        let payload = serde_json::to_value(&dto).unwrap_or_else(|_| json!({}));
        if message.role == MessageRole::User {
            self.persist_and_broadcast(
                Some(&self.engine.project.id),
                Some(&message.session_id),
                None,
                "message.created",
                payload,
            );
            return;
        }
        if message.time_completed.is_some() {
            if message.tokens.input > 0 || message.tokens.output > 0 {
                let context = message
                    .tokens
                    .input
                    .saturating_add(message.tokens.output)
                    .saturating_add(message.tokens.reasoning);
                let _ = self.store.set_context_tokens(&message.session_id, context);
            }
            self.persist_and_broadcast(
                Some(&self.engine.project.id),
                Some(&message.session_id),
                None,
                "message.completed",
                json!({"messageId": message.id, "sessionId": message.session_id, "message": payload}),
            );
        } else {
            self.broadcast_ephemeral(
                Some(&self.engine.project.id),
                Some(&message.session_id),
                "message.created",
                payload,
            );
        }
    }

    fn handle_part_updated(&self, part: &Part) {
        if let Part::Tool {
            session_id,
            message_id,
            call_id,
            tool,
            state,
            ..
        } = part
        {
            let dto = tool_call_dto(part);
            let payload = json!({
                "toolCallId": call_id,
                "sessionId": session_id,
                "messageId": message_id,
                "toolCall": dto,
            });
            let event_type = match state.status {
                ToolStateKind::Pending | ToolStateKind::Running => {
                    if state.time_start.is_some() {
                        "tool.started"
                    } else {
                        "tool.updated"
                    }
                }
                ToolStateKind::Completed => "tool.completed",
                ToolStateKind::Error => "tool.failed",
            };
            let _ = tool;
            self.persist_and_broadcast(
                Some(&self.engine.project.id),
                Some(session_id),
                None,
                event_type,
                payload,
            );
        }
    }

    fn session_agent_info(&self, session_id: &str) -> (String, String) {
        let session = self.engine.store.get_session(session_id).ok().flatten();
        let agent = session
            .as_ref()
            .and_then(|s| s.agent.clone())
            .unwrap_or_else(|| "build".to_string());
        let title = session
            .as_ref()
            .map(|s| s.title.clone())
            .unwrap_or_default();
        (agent.clone(), format!("{agent} · {title}"))
    }

    fn handle_permission_asked(
        &self,
        id: &str,
        session_id: &str,
        permission: &str,
        patterns: &[String],
        metadata: &Value,
        always: &[String],
    ) {
        let (agent_id, execution_context) = self.session_agent_info(session_id);
        let now = Utc::now().timestamp_millis();
        let tool_name = metadata
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or(permission)
            .to_string();
        let description = if let Some(cmd) = metadata.get("command").and_then(Value::as_str) {
            format!("Command: {cmd}")
        } else if !patterns.is_empty() {
            format!("Scope: {}", patterns.join(", "))
        } else {
            format!("Permission: {permission}")
        };
        let payload = InteractionRequestDto {
            id: id.to_string(),
            session_id: session_id.to_string(),
            agent_id: agent_id.clone(),
            agent_name: agent_id,
            execution_context: Some(execution_context),
            interaction_type: "tool_approval".to_string(),
            title: format!("Allow {tool_name}?"),
            description: Some(description),
            options: vec![
                InteractionOptionDto {
                    id: "approve".into(),
                    label: "Allow once".into(),
                    description: Some("Approve this request only".into()),
                },
                InteractionOptionDto {
                    id: "allow_session".into(),
                    label: "Always allow".into(),
                    description: Some("Approve matching requests for this project".into()),
                },
                InteractionOptionDto {
                    id: "reject".into(),
                    label: "Reject".into(),
                    description: Some("Deny this request".into()),
                },
            ],
            fields: Vec::new(),
            tool_name: Some(tool_name),
            tool_arguments_json: Some(metadata.to_string()),
            permission_scope: Some(permission.to_string()),
            raw_payload_json: Some(
                json!({
                    "permission": permission,
                    "patterns": patterns,
                    "metadata": metadata,
                    "always": always,
                })
                .to_string(),
            ),
            resolved: false,
            resolved_by: None,
            submitted_summary: None,
            created_at_ms: now,
        };
        let record = InteractionRecord {
            id: id.to_string(),
            session_id: session_id.to_string(),
            state: "pending".to_string(),
            resolved_by: None,
            submitted_summary: None,
            created_at_ms: now,
            resolved_at_ms: None,
            payload: payload.clone(),
        };
        let _ = self.store.upsert_interaction(&record);
        let _ = self
            .store
            .set_session_status(session_id, "WAITING_APPROVAL");
        self.persist_and_broadcast(
            Some(&self.engine.project.id),
            Some(session_id),
            None,
            "interaction.requested",
            serde_json::to_value(&payload).unwrap_or_else(|_| json!({})),
        );
        self.persist_and_broadcast(
            Some(&self.engine.project.id),
            Some(session_id),
            None,
            "session.state",
            json!({"sessionId": session_id, "status": "WAITING_APPROVAL"}),
        );
    }

    fn handle_question_asked(&self, id: &str, session_id: &str, questions: &Value) {
        let (agent_id, execution_context) = self.session_agent_info(session_id);
        let now = Utc::now().timestamp_millis();
        let items: Vec<&Value> = questions
            .as_array()
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        let (interaction_type, title, description, options, fields) = if items.len() <= 1 {
            let item = items.first().copied().unwrap_or(&Value::Null);
            let q = item
                .get("question")
                .and_then(Value::as_str)
                .unwrap_or("Input requested by agent")
                .to_string();
            let header = item
                .get("header")
                .and_then(Value::as_str)
                .map(str::to_string);
            let context = item
                .get("context")
                .and_then(Value::as_str)
                .map(str::to_string);
            let opts = extract_options(item);
            let multiple = item
                .get("multiple")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let kind = if opts.is_empty() {
                "free_text"
            } else if multiple {
                "multi_choice"
            } else {
                "single_choice"
            };
            (
                kind.to_string(),
                if let Some(h) = header.filter(|h| !h.is_empty()) {
                    format!("{h}: {q}")
                } else {
                    q
                },
                context,
                opts,
                Vec::new(),
            )
        } else {
            let mut fields = Vec::new();
            for (index, item) in items.iter().enumerate() {
                let q = item
                    .get("question")
                    .and_then(Value::as_str)
                    .unwrap_or("Input")
                    .to_string();
                let opts = extract_options(item);
                let multiple = item
                    .get("multiple")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let field_type = if opts.is_empty() {
                    "text"
                } else if multiple {
                    "multi_choice"
                } else {
                    "single_choice"
                };
                fields.push(FormFieldDto {
                    id: format!("q{index}"),
                    label: q,
                    field_type: field_type.to_string(),
                    required: true,
                    placeholder: item
                        .get("context")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    options: opts,
                });
            }
            (
                "form".to_string(),
                "Agent requested input".to_string(),
                Some(format!("{} questions", items.len())),
                Vec::new(),
                fields,
            )
        };
        let payload = InteractionRequestDto {
            id: id.to_string(),
            session_id: session_id.to_string(),
            agent_id: agent_id.clone(),
            agent_name: agent_id,
            execution_context: Some(execution_context),
            interaction_type,
            title,
            description,
            options,
            fields,
            tool_name: Some("question".to_string()),
            tool_arguments_json: Some(questions.to_string()),
            permission_scope: None,
            raw_payload_json: Some(questions.to_string()),
            resolved: false,
            resolved_by: None,
            submitted_summary: None,
            created_at_ms: now,
        };
        let record = InteractionRecord {
            id: id.to_string(),
            session_id: session_id.to_string(),
            state: "pending".to_string(),
            resolved_by: None,
            submitted_summary: None,
            created_at_ms: now,
            resolved_at_ms: None,
            payload: payload.clone(),
        };
        let _ = self.store.upsert_interaction(&record);
        let _ = self.store.set_session_status(session_id, "WAITING_INPUT");
        self.persist_and_broadcast(
            Some(&self.engine.project.id),
            Some(session_id),
            None,
            "interaction.requested",
            serde_json::to_value(&payload).unwrap_or_else(|_| json!({})),
        );
        self.persist_and_broadcast(
            Some(&self.engine.project.id),
            Some(session_id),
            None,
            "session.state",
            json!({"sessionId": session_id, "status": "WAITING_INPUT"}),
        );
    }

    fn handle_interaction_resolved(
        &self,
        interaction_id: &str,
        session_id: &str,
        resolved_by: Option<&str>,
        state: &str,
        decision: Option<&str>,
        summary: Option<&str>,
    ) {
        let record = self.store.get_interaction(interaction_id).ok().flatten();
        if record
            .as_ref()
            .is_some_and(|r| r.state == "resolved" || r.state == "rejected")
        {
            // Already resolved and broadcast (e.g. by an Android HTTP response);
            // the late bus echo must not create duplicate client events.
            return;
        }
        let existing_resolver = record.as_ref().and_then(|r| r.resolved_by.clone());
        let resolver = resolved_by
            .map(str::to_string)
            .or(existing_resolver)
            .unwrap_or_else(|| "linux".to_string());
        let changed = self
            .store
            .resolve_interaction(interaction_id, state, &resolver, summary)
            .unwrap_or(false);
        if !changed
            && record
                .as_ref()
                .is_some_and(|r| r.state.starts_with("resolved"))
        {
            // Already resolved by another client; still emit an idempotent resolution event.
        }
        let meta = self.store.get_session_meta(session_id).ok();
        if meta
            .as_ref()
            .is_some_and(|m| m.status == "WAITING_APPROVAL" || m.status == "WAITING_INPUT")
        {
            let _ = self.store.set_session_status(session_id, "RUNNING");
        }
        self.persist_and_broadcast(
            Some(&self.engine.project.id),
            Some(session_id),
            None,
            "interaction.resolved",
            json!({
                "interactionId": interaction_id,
                "sessionId": session_id,
                "resolvedBy": resolver,
                "state": state,
                "decision": decision,
                "submittedSummary": summary,
            }),
        );
        self.persist_and_broadcast(
            Some(&self.engine.project.id),
            Some(session_id),
            None,
            "session.state",
            json!({"sessionId": session_id, "status": "RUNNING"}),
        );
    }

    // ---- Android-facing commands --------------------------------------

    pub fn create_session(&self, req: CreateSessionRequest) -> Result<SessionDto, ApiError> {
        if req.project_id != self.engine.project.id {
            return Err(ApiError::new(
                "FORBIDDEN_SCOPE",
                "Only the project bound to this HomeCode Core workspace can start sessions",
            ));
        }
        let model = req
            .model
            .as_deref()
            .and_then(homecode_core::agent::parse_model_ref);
        let session = self
            .engine
            .create_session(req.title.clone(), None, model, None)
            .map_err(ApiError::bad_request)?;
        self.store
            .ensure_session_meta(&session.id, &req.origin_device_id, &req.origin_label)
            .map_err(ApiError::internal)?;
        self.session_dto(
            &self
                .engine
                .store
                .get_session(&session.id)
                .ok()
                .flatten()
                .unwrap_or(session),
            None,
        )
    }

    pub fn update_session(
        &self,
        session_id: &str,
        req: UpdateSessionRequest,
    ) -> Result<SessionDto, ApiError> {
        let mut session = self
            .engine
            .store
            .get_session(session_id)
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::not_found("Session not found"))?;
        if let Some(title) = req.title {
            let title = title.trim();
            if title.is_empty() || title.chars().count() > 200 {
                return Err(ApiError::new(
                    "INVALID_REQUEST",
                    "Title must be 1..200 characters",
                ));
            }
            session.title = title.to_string();
        }
        if let Some(pinned) = req.pinned {
            self.store
                .set_pinned(session_id, pinned)
                .map_err(ApiError::internal)?;
        }
        if let Some(archived) = req.archived {
            session.time_archived = if archived {
                Some(Utc::now().timestamp_millis())
            } else {
                None
            };
        }
        session.time_updated = Utc::now().timestamp_millis();
        self.engine
            .store
            .upsert_session(&session)
            .map_err(ApiError::internal)?;
        self.engine.bus.publish(BusEvent::SessionUpdated {
            info: Box::new(session.clone()),
        });
        let meta = self
            .store
            .get_session_meta(session_id)
            .map_err(ApiError::internal)?;
        self.session_dto_with_meta(&session, meta, None)
    }

    pub fn delete_session(&self, session_id: &str) -> Result<(), ApiError> {
        self.engine.cancel(session_id);
        let deleted = self
            .engine
            .store
            .delete_session(session_id)
            .map_err(ApiError::internal)?;
        if !deleted {
            return Err(ApiError::not_found("Session not found"));
        }
        self.engine.invalidate_session_cache(session_id);
        self.engine.bus.publish(BusEvent::SessionDeleted {
            session_id: session_id.to_string(),
        });
        Ok(())
    }

    pub fn control_session(
        &self,
        auth: &AuthContext,
        session_id: &str,
        action: &str,
    ) -> Result<SessionDto, ApiError> {
        let mut session = self
            .engine
            .store
            .get_session(session_id)
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::not_found("Session not found"))?;
        match action {
            "interrupt" | "cancel" | "stop" => {
                let _ = self.store.set_session_status(session_id, "INTERRUPTED");
                self.engine.cancel(session_id);
            }
            "continue" | "resume" => {
                let meta = self
                    .store
                    .get_session_meta(session_id)
                    .map_err(ApiError::internal)?;
                if meta.status == "RUNNING" {
                    return Err(ApiError::new(
                        "CONFLICT_ALREADY_RUNNING",
                        "Session is already running",
                    ));
                }
                self.record_execution_start(session_id, &auth.device_id, &auth.label, "android");
                let engine = Arc::clone(&self.engine);
                let sid = session_id.to_string();
                let agent = session.agent.clone();
                let model = session.model.clone();
                tokio::spawn(async move {
                    let _ = engine
                        .prompt(
                            &sid,
                            "Continue from where you left off.",
                            agent.as_deref(),
                            model,
                        )
                        .await;
                });
                session.time_updated = Utc::now().timestamp_millis();
            }
            other => {
                return Err(ApiError::new(
                    "INVALID_REQUEST",
                    format!("Unsupported control action '{other}'"),
                ));
            }
        }
        let meta = self
            .store
            .get_session_meta(session_id)
            .map_err(ApiError::internal)?;
        self.session_dto_with_meta(&session, meta, None)
    }

    pub fn respond_interaction(
        &self,
        auth: &AuthContext,
        session_id: &str,
        interaction_id: &str,
        req: RespondInteractionRequest,
    ) -> Result<(), ApiError> {
        if req.origin_device_id != auth.device_id {
            return Err(ApiError::new(
                "FORBIDDEN_SCOPE",
                "originDeviceId must match the authenticated device",
            ));
        }
        let record = self
            .store
            .get_interaction(interaction_id)
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::not_found("Interaction not found"))?;
        if record.session_id != session_id {
            return Err(ApiError::not_found(
                "Interaction does not belong to this session",
            ));
        }
        if record.state != "pending" {
            return Err(ApiError::new(
                "CONFLICT_ALREADY_ANSWERED",
                format!("Interaction was already {}", record.state),
            ));
        }
        if !self
            .store
            .claim_interaction(interaction_id)
            .map_err(ApiError::internal)?
        {
            return Err(ApiError::new(
                "CONFLICT_ALREADY_ANSWERED",
                "Interaction was already answered by another client",
            ));
        }
        let is_permission = record.payload.interaction_type == "tool_approval";
        if is_permission {
            let decision = req
                .decision
                .as_deref()
                .or_else(|| req.selected_option_ids.first().map(String::as_str))
                .unwrap_or("reject");
            let reply = match decision {
                "approve" | "allow" | "allow_once" | "once" => Reply::Once,
                "allow_session" | "always" => Reply::Always,
                "reject" | "deny" => Reply::Reject,
                other => {
                    return Err(ApiError::new(
                        "INVALID_REQUEST",
                        format!("Unsupported approval decision '{other}'"),
                    ));
                }
            };
            let ok = self
                .engine
                .reply_permission(interaction_id, reply, req.free_text.clone());
            let summary = format!("{} by {}", decision.replace('_', " "), auth.label);
            if !ok {
                let _ = self.store.resolve_interaction(
                    interaction_id,
                    "resolved",
                    "other-client",
                    Some("Resolved by another client"),
                );
                return Err(ApiError::new(
                    "CONFLICT_ALREADY_ANSWERED",
                    "Interaction was already resolved by another client",
                ));
            }
            let _ = self.store.resolve_interaction(
                interaction_id,
                if reply == Reply::Reject {
                    "rejected"
                } else {
                    "resolved"
                },
                &auth.label,
                Some(&summary),
            );
            self.emit_mobile_resolution(
                session_id,
                interaction_id,
                &auth.label,
                decision,
                &summary,
            );
            return Ok(());
        }

        // Structured question/form.
        let answers = build_question_answers(&record, &req)?;
        let summary = summarize_answer(&req);
        let ok = self.engine.questions.resolve(interaction_id, answers);
        if !ok {
            let _ = self.store.resolve_interaction(
                interaction_id,
                "resolved",
                "other-client",
                Some("Resolved by another client"),
            );
            return Err(ApiError::new(
                "CONFLICT_ALREADY_ANSWERED",
                "Interaction was already resolved by another client",
            ));
        }
        let _ =
            self.store
                .resolve_interaction(interaction_id, "resolved", &auth.label, Some(&summary));
        let decision = req.decision.as_deref().unwrap_or("submit");
        self.emit_mobile_resolution(session_id, interaction_id, &auth.label, decision, &summary);
        Ok(())
    }

    fn emit_mobile_resolution(
        &self,
        session_id: &str,
        interaction_id: &str,
        resolved_by: &str,
        decision: &str,
        summary: &str,
    ) {
        let _ = self.store.set_session_status(session_id, "RUNNING");
        self.persist_and_broadcast(
            Some(&self.engine.project.id),
            Some(session_id),
            None,
            "interaction.resolved",
            json!({
                "interactionId": interaction_id,
                "sessionId": session_id,
                "resolvedBy": resolved_by,
                "state": "resolved",
                "decision": decision,
                "submittedSummary": summary,
            }),
        );
        self.persist_and_broadcast(
            Some(&self.engine.project.id),
            Some(session_id),
            None,
            "session.state",
            json!({"sessionId": session_id, "status": "RUNNING"}),
        );
    }

    // ---- read models ---------------------------------------------------

    pub fn list_projects(&self) -> Result<Vec<ProjectDto>, ApiError> {
        let projects = self
            .engine
            .store
            .list_projects()
            .map_err(ApiError::internal)?;
        let sessions = self
            .engine
            .store
            .list_all_sessions(None, 10_000)
            .map_err(ApiError::internal)?;
        let mut out = Vec::new();
        for p in projects {
            let git = git_info(std::path::Path::new(&p.worktree));
            let conv_count = sessions
                .iter()
                .filter(|s| {
                    s.project_id == p.id && s.parent_id.is_none() && s.time_archived.is_none()
                })
                .count() as i32;
            let last_activity = sessions
                .iter()
                .filter(|s| s.project_id == p.id)
                .map(|s| s.time_updated)
                .max()
                .unwrap_or(p.time_updated);
            out.push(ProjectDto {
                id: p.id,
                name: p.name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| {
                    std::path::Path::new(&p.worktree)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "Project".to_string())
                }),
                working_directory: p.worktree,
                git_branch: git.branch,
                git_dirty: git.dirty,
                git_ahead: git.ahead,
                git_behind: git.behind,
                conversation_count: conv_count,
                last_activity_ms: last_activity,
            });
        }
        Ok(out)
    }

    pub fn list_sessions(
        &self,
        project_id: Option<&str>,
        include_archived: bool,
    ) -> Result<Vec<SessionDto>, ApiError> {
        let all = self
            .engine
            .store
            .list_all_sessions(project_id, 10_000)
            .map_err(ApiError::internal)?;
        let mut out = Vec::new();
        for s in all {
            // Hard invariant: SubAgents are never returned as top-level conversations.
            if s.parent_id.is_some() {
                continue;
            }
            if !include_archived && s.time_archived.is_some() {
                continue;
            }
            let meta = self
                .store
                .get_session_meta(&s.id)
                .map_err(ApiError::internal)?;
            out.push(self.session_dto_with_meta(&s, meta, None)?);
        }
        out.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
        });
        Ok(out)
    }

    pub fn session_dto(
        &self,
        session: &Session,
        messages: Option<&[Message]>,
    ) -> Result<SessionDto, ApiError> {
        let meta = self
            .store
            .get_session_meta(&session.id)
            .map_err(ApiError::internal)?;
        self.session_dto_with_meta(session, meta, messages)
    }

    pub fn session_dto_with_meta(
        &self,
        session: &Session,
        meta: SessionMeta,
        messages: Option<&[Message]>,
    ) -> Result<SessionDto, ApiError> {
        let project_name = self
            .engine
            .store
            .get_project(&session.project_id)
            .ok()
            .flatten()
            .and_then(|p| p.name)
            .unwrap_or_else(|| {
                std::path::Path::new(&self.engine.workspace_dir)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "HomeCode".to_string())
            });
        let git = git_info(std::path::Path::new(&session.directory));
        let provider = session
            .model
            .as_ref()
            .map(|m| m.provider_id.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let model_id = session
            .model
            .as_ref()
            .map(|m| m.model_id.clone())
            .unwrap_or_else(|| "default".to_string());
        let profile =
            model_profile::resolve_model_profile(&self.engine.config, &provider, &model_id);
        let status = if meta.status == "RUNNING"
            || meta.status == "WAITING_INPUT"
            || meta.status == "WAITING_APPROVAL"
        {
            meta.status.clone()
        } else if session.time_archived.is_some()
            && meta.status != "FAILED"
            && meta.status != "INTERRUPTED"
        {
            "ARCHIVED".to_string()
        } else {
            meta.status.clone()
        };
        let pending_interactions = self
            .store
            .count_pending_interactions(&session.id)
            .unwrap_or(0);
        let active_sub_agents = self
            .engine
            .store
            .list_all_sessions(None, 10_000)
            .map(|list| {
                list.iter()
                    .filter(|s| {
                        s.parent_id.as_deref() == Some(session.id.as_str())
                            && self
                                .store
                                .get_session_meta(&s.id)
                                .map(|m| m.status == "RUNNING")
                                .unwrap_or(false)
                    })
                    .count() as u32
            })
            .unwrap_or(0);
        let active_terminals = self.terminal_manager.count_active_for_session(&session.id);
        let modified_files = session
            .summary
            .as_ref()
            .map(|s| s.files as u32)
            .unwrap_or(0);
        let (mcp_servers, plan) = if let Some(msgs) = messages {
            (
                mcp_usage(&self.engine, msgs),
                self.plan_for_session(&session.id),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let last_event = self
            .store
            .last_event_id_for_session(&session.id)
            .unwrap_or_default();
        let context_tokens = if let Some(msgs) = messages {
            current_context_tokens(msgs).max(meta.context_tokens)
        } else {
            meta.context_tokens
        };
        Ok(SessionDto {
            id: session.id.clone(),
            project_id: session.project_id.clone(),
            project_name,
            title: session.title.clone(),
            parent_session_id: session.parent_id.clone(),
            working_directory: session.directory.clone(),
            git_branch: git.branch,
            git_status_summary: git.summary,
            status,
            origin_device_id: meta.origin_device_id.clone(),
            origin_label: meta.origin_label.clone(),
            pinned: meta.pinned,
            archived: session.time_archived.is_some(),
            model: model_id,
            provider,
            created_at_ms: session.time_created,
            last_activity_ms: session
                .time_updated
                .max(meta.execution_completed_at_ms.unwrap_or(0)),
            ended_at_ms: meta.execution_completed_at_ms,
            usage: TokenUsageDto {
                context_tokens,
                context_window_max: profile.effective_context_window,
                input_tokens_cumulative: session.tokens.input,
                output_tokens_cumulative: session.tokens.output,
                cache_read_tokens: session.tokens.cache.read,
                cache_write_tokens: session.tokens.cache.write,
            },
            mcp_servers,
            plan,
            pending_interaction_count: pending_interactions,
            active_sub_agent_count: active_sub_agents,
            active_terminal_count: active_terminals,
            modified_file_count: modified_files,
            last_event_id: if last_event.is_empty() {
                None
            } else {
                Some(last_event)
            },
            last_seq: meta.last_seq,
            execution_id: meta.execution_id.clone(),
            execution_origin_device_id: meta.execution_origin_device_id.clone(),
            execution_origin_client_type: meta.execution_origin_client_type.clone(),
            execution_started_at_ms: meta.execution_started_at_ms,
            execution_completed_at_ms: meta.execution_completed_at_ms,
        })
    }

    pub fn list_messages(&self, session_id: &str) -> Result<Vec<Message>, ApiError> {
        self.engine
            .store
            .get_session(session_id)
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::not_found("Session not found"))?;
        self.engine
            .get_or_load_messages(session_id)
            .map_err(ApiError::internal)
    }

    pub fn snapshot(&self, session_id: &str) -> Result<SessionSnapshotDto, ApiError> {
        let last_event_id;
        let mut last_seq;
        for _ in 0..4 {
            let before_max = self.store.max_event_row().map_err(ApiError::internal)?;
            let session = self
                .engine
                .store
                .get_session(session_id)
                .map_err(ApiError::internal)?
                .ok_or_else(|| ApiError::not_found("Session not found"))?;
            let messages = self
                .engine
                .get_or_load_messages(session_id)
                .map_err(ApiError::internal)?;
            let meta = self
                .store
                .get_session_meta(session_id)
                .map_err(ApiError::internal)?;
            last_seq = meta.last_seq;
            let after_max = self.store.max_event_row().map_err(ApiError::internal)?;
            if before_max != after_max {
                continue;
            }
            last_event_id = self
                .store
                .last_event_id()
                .map_err(ApiError::internal)?
                .unwrap_or_default();
            let session_dto = self.session_dto_with_meta(&session, meta, Some(&messages))?;
            let message_dtos: Vec<MessageDto> = messages.iter().map(message_dto).collect();
            let interactions: Vec<InteractionRequestDto> = self
                .store
                .list_interactions(session_id)
                .map_err(ApiError::internal)?
                .into_iter()
                .map(|r| r.payload)
                .collect();
            let sub_agents = self.sub_agent_tree(session_id)?;
            let terminals = self.terminal_manager.list_for_session(session_id);
            let diffs = session
                .summary
                .as_ref()
                .map(|s| {
                    s.diffs
                        .iter()
                        .map(|d| FileDiffDto {
                            path: d.file.clone().unwrap_or_default(),
                            change_type: diff_status_name(d.status.as_ref()).to_string(),
                            additions: d.additions,
                            deletions: d.deletions,
                            unified_diff: d.patch.clone().unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            return Ok(SessionSnapshotDto {
                session: session_dto,
                messages: message_dtos,
                interactions,
                sub_agents,
                terminals,
                diffs,
                last_event_id,
                last_seq,
            });
        }
        Err(ApiError::new(
            "SNAPSHOT_UNSTABLE",
            "Session changed repeatedly while building snapshot; retry",
        ))
    }

    pub fn sub_agent_tree(&self, root_session_id: &str) -> Result<Vec<SubAgentDto>, ApiError> {
        let all = self
            .engine
            .store
            .list_all_sessions(None, 10_000)
            .map_err(ApiError::internal)?;
        let by_parent: HashMap<String, Vec<Session>> = {
            let mut map: HashMap<String, Vec<Session>> = HashMap::new();
            for s in &all {
                if let Some(parent) = &s.parent_id {
                    map.entry(parent.clone()).or_default().push(s.clone());
                }
            }
            map
        };
        fn build(
            hub: &MobileHub,
            parent: &str,
            root: &str,
            by_parent: &HashMap<String, Vec<Session>>,
        ) -> Result<Vec<SubAgentDto>, ApiError> {
            let mut out = Vec::new();
            let Some(children) = by_parent.get(parent) else {
                return Ok(out);
            };
            for child in children {
                let meta = hub
                    .store
                    .get_session_meta(&child.id)
                    .unwrap_or_else(|_| SessionMeta::default_for(&child.id));
                let record = hub.engine.subagents.get(&child.id);
                let messages = hub
                    .engine
                    .get_or_load_messages(&child.id)
                    .unwrap_or_default();
                let message_dtos: Vec<MessageDto> = messages.iter().map(message_dto).collect();
                let tool_calls: Vec<ToolCallDto> = message_dtos
                    .iter()
                    .flat_map(|m| m.tool_calls.clone())
                    .collect();
                let terminal_output = hub
                    .terminal_manager
                    .list_for_session(&child.id)
                    .into_iter()
                    .next()
                    .map(|t| t.buffered_output);
                let result_text = record.as_ref().and_then(|r| r.result.clone()).or_else(|| {
                    messages
                        .iter()
                        .rev()
                        .find(|m| m.role == MessageRole::Assistant)
                        .map(|m| {
                            m.parts
                                .iter()
                                .filter_map(|p| match p {
                                    Part::Text { text, .. } => Some(text.as_str()),
                                    _ => None,
                                })
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                });
                let name = record
                    .as_ref()
                    .map(|r| r.name.clone())
                    .unwrap_or_else(|| child.title.clone());
                let role = record
                    .as_ref()
                    .and_then(|r| r.config_name.clone())
                    .or_else(|| child.agent.clone())
                    .unwrap_or_else(|| "subagent".to_string());
                let status = match meta.status.as_str() {
                    "RUNNING" => "RUNNING".to_string(),
                    "FAILED" => "FAILED".to_string(),
                    "INTERRUPTED" => "INTERRUPTED".to_string(),
                    "COMPLETED" => "COMPLETED".to_string(),
                    _ => "IDLE".to_string(),
                };
                let children_dto = build(hub, &child.id, root, by_parent)?;
                out.push(SubAgentDto {
                    id: child.id.clone(),
                    parent_session_id: parent.to_string(),
                    parent_sub_agent_id: if parent == root {
                        None
                    } else {
                        Some(parent.to_string())
                    },
                    name,
                    role,
                    status,
                    started_at_ms: child.time_created,
                    ended_at_ms: meta
                        .execution_completed_at_ms
                        .or(record.as_ref().map(|r| r.time_updated)),
                    summary: record.as_ref().and_then(|r| r.error.clone()),
                    messages: message_dtos,
                    tool_calls,
                    terminal_output,
                    result_text,
                    children: children_dto,
                });
            }
            out.sort_by_key(|a| a.started_at_ms);
            Ok(out)
        }
        build(self, root_session_id, root_session_id, &by_parent)
    }

    fn plan_for_session(&self, session_id: &str) -> Vec<PlanStepDto> {
        self.engine
            .store
            .list_todos(session_id)
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(i, t)| PlanStepDto {
                id: format!("step_{i}"),
                title: t.content,
                status: todo_status_name(&t.status).to_string(),
                detail: None,
            })
            .collect()
    }

    // ---- terminals -----------------------------------------------------

    pub fn create_terminal(
        &self,
        session_id: &str,
        req: CreateTerminalRequest,
    ) -> Result<TerminalDto, ApiError> {
        let session = self
            .engine
            .store
            .get_session(session_id)
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::not_found("Session not found"))?;
        let cwd = req.cwd.or_else(|| Some(session.directory.clone()));
        let handle = self
            .terminal_manager
            .spawn(
                session_id,
                req.title,
                cwd.as_deref(),
                req.shell.as_deref(),
                req.cols,
                req.rows,
            )
            .map_err(ApiError::bad_request)?;
        let dto = handle.dto();
        self.persist_and_broadcast(
            Some(&self.engine.project.id),
            Some(session_id),
            None,
            "terminal.updated",
            crate::terminal::TerminalManager::to_event_payload(&handle, None),
        );
        Ok(dto)
    }

    pub fn list_terminals(&self, session_id: &str) -> Vec<TerminalDto> {
        self.terminal_manager.list_for_session(session_id)
    }

    pub fn terminate_terminal(&self, session_id: &str, terminal_id: &str) -> Result<(), ApiError> {
        if !self.terminal_manager.terminate(session_id, terminal_id) {
            return Err(ApiError::not_found("Terminal not found"));
        }
        self.persist_and_broadcast(
            Some(&self.engine.project.id),
            Some(session_id),
            None,
            "terminal.updated",
            json!({"terminalId": terminal_id, "sessionId": session_id, "status": "TERMINATING"}),
        );
        Ok(())
    }
}

// ---- helpers -----------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub envelope: ApiErrorEnvelope,
}

impl ApiError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            status: match code {
                "UNAUTHORIZED" => 401,
                "DEVICE_REVOKED" | "FORBIDDEN_SCOPE" => 403,
                "NOT_FOUND" => 404,
                "CONFLICT_ALREADY_ANSWERED" | "IDEMPOTENCY_CONFLICT" => 409,
                "RATE_LIMITED" => 429,
                "INVALID_PAIRING_CHALLENGE" | "CHALLENGE_EXPIRED" | "CHALLENGE_USED" => 400,
                "INTERNAL_ERROR" => 500,
                _ => 400,
            },
            envelope: ApiErrorEnvelope::new(code, message, None),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("NOT_FOUND", message)
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new("INVALID_REQUEST", message)
    }

    pub fn internal(message: impl ToString) -> Self {
        Self::new("INTERNAL_ERROR", message.to_string())
    }
}

fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"homecode-device-token-v1\0");
    hasher.update(token.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn url_encode(input: &str) -> String {
    let mut out = String::new();
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub(crate) fn derive_lan_url(
    settings: &MobileSettings,
    bound_addr: Option<&str>,
) -> Option<String> {
    let port = bound_addr
        .or(Some(settings.bind_addr.as_str()))
        .and_then(|a| a.rsplit(':').next())
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(8443);
    let ip = local_ipv4().unwrap_or_else(|| "127.0.0.1".to_string());
    Some(format!("https://{ip}:{port}"))
}

fn local_ipv4() -> Option<String> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    let _ = socket.connect("192.0.2.1:80");
    socket.local_addr().ok().map(|a| a.ip().to_string())
}

fn todo_status_name(status: &homecode_core::ir::TodoStatus) -> &'static str {
    use homecode_core::ir::TodoStatus;
    match status {
        TodoStatus::Pending => "PENDING",
        TodoStatus::InProgress => "IN_PROGRESS",
        TodoStatus::Completed => "COMPLETED",
        TodoStatus::Cancelled => "FAILED",
    }
}

fn diff_status_name(status: Option<&DiffStatus>) -> &'static str {
    match status {
        Some(DiffStatus::Added) => "added",
        Some(DiffStatus::Deleted) => "deleted",
        _ => "modified",
    }
}

fn extract_options(item: &Value) -> Vec<InteractionOptionDto> {
    item.get("options")
        .and_then(Value::as_array)
        .map(|opts| {
            opts.iter()
                .enumerate()
                .map(|(i, opt)| {
                    let label = opt
                        .get("label")
                        .and_then(Value::as_str)
                        .unwrap_or("Option")
                        .to_string();
                    InteractionOptionDto {
                        id: format!("opt_{i}"),
                        label,
                        description: opt
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn build_question_answers(
    record: &InteractionRecord,
    req: &RespondInteractionRequest,
) -> Result<Value, ApiError> {
    if let Some(raw) = &record.payload.raw_payload_json
        && let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw)
    {
        if items.len() <= 1 {
            let item = items.first().cloned().unwrap_or(Value::Null);
            let opts = item
                .get("options")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut selected: Vec<String> = req
                .selected_option_ids
                .iter()
                .map(|id| {
                    if let Some(index) = id
                        .strip_prefix("opt_")
                        .and_then(|s| s.parse::<usize>().ok())
                        && let Some(opt) = opts.get(index)
                        && let Some(label) = opt.get("label").and_then(Value::as_str)
                    {
                        return label.to_string();
                    }
                    id.clone()
                })
                .collect();
            if let Some(free) = req
                .free_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                selected.push(free.to_string());
            }
            if selected.is_empty()
                && let Some(decision) = req.decision.as_deref()
                && !matches!(decision, "submit" | "accept")
            {
                selected.push(decision.to_string());
            }
            if selected.is_empty() {
                return Err(ApiError::bad_request(
                    "At least one option or free-text answer is required",
                ));
            }
            return Ok(json!([selected]));
        }
        let mut answers = Vec::new();
        for (index, _item) in items.iter().enumerate() {
            let key = format!("q{index}");
            let value = req
                .form_values
                .get(&key)
                .or_else(|| req.form_values.get(&index.to_string()))
                .cloned()
                .or_else(|| {
                    if index == 0 {
                        req.free_text.clone()
                    } else {
                        None
                    }
                })
                .unwrap_or_default();
            if value.trim().is_empty() {
                return Err(ApiError::bad_request(format!(
                    "Missing answer for field '{key}'"
                )));
            }
            answers.push(json!([value]));
        }
        return Ok(Value::Array(answers));
    }
    let mut selected = req.selected_option_ids.clone();
    if let Some(free) = req
        .free_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        selected.push(free.to_string());
    }
    Ok(json!([selected]))
}

fn summarize_answer(req: &RespondInteractionRequest) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(d) = &req.decision {
        parts.push(d.replace('_', " "));
    }
    if !req.selected_option_ids.is_empty() {
        parts.push(req.selected_option_ids.join(", "));
    }
    if let Some(free) = &req.free_text
        && !free.trim().is_empty()
    {
        parts.push(free.chars().take(80).collect());
    }
    if !req.form_values.is_empty() {
        let values: Vec<String> = req
            .form_values
            .iter()
            .map(|(k, v)| format!("{k}={}", v.chars().take(60).collect::<String>()))
            .collect();
        parts.push(values.join(", "));
    }
    if parts.is_empty() {
        "Submitted by Android".to_string()
    } else {
        parts.join(" · ")
    }
}

fn message_dto(message: &Message) -> MessageDto {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tool_calls = Vec::new();
    let mut attachments = Vec::new();
    for part in &message.parts {
        match part {
            Part::Text {
                text,
                synthetic,
                ignored,
                ..
            } if !*ignored => {
                if !content.is_empty() && !*synthetic {
                    content.push('\n');
                }
                content.push_str(text);
            }
            Part::Reasoning { text, .. } => {
                reasoning.push_str(text);
            }
            Part::Tool { .. } => tool_calls.push(tool_call_dto(part)),
            Part::File {
                id,
                mime,
                url,
                filename,
                ..
            } => attachments.push(AttachmentDto {
                id: id.clone(),
                name: filename.clone().unwrap_or_else(|| "attachment".to_string()),
                mime_type: mime.clone(),
                size_bytes: 0,
                local_uri: Some(url.clone()),
                data_base64: None,
            }),
            _ => {}
        }
    }
    MessageDto {
        id: message.id.clone(),
        session_id: message.session_id.clone(),
        role: match message.role {
            MessageRole::User => "USER".to_string(),
            MessageRole::Assistant => "ASSISTANT".to_string(),
        },
        content,
        streaming: message.role == MessageRole::Assistant && message.time_completed.is_none(),
        created_at_ms: message.time_created,
        attachments,
        tool_calls,
        error_text: message.error.clone(),
        reasoning: if reasoning.is_empty() {
            None
        } else {
            Some(reasoning)
        },
    }
}

fn tool_call_dto(part: &Part) -> ToolCallDto {
    match part {
        Part::Tool {
            id,
            session_id,
            message_id,
            state,
            tool,
            ..
        } => {
            let mut metadata = BTreeMap::new();
            for (k, v) in &state.metadata {
                let text = v
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string());
                metadata.insert(k.clone(), text.chars().take(1024).collect());
            }
            let mcp_server = mcp_server_for_tool_name(tool, &[]).or_else(|| {
                state
                    .metadata
                    .get("mcpServer")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
            let duration_ms = match (state.time_start, state.time_end) {
                (Some(start), Some(end)) => Some((end - start).max(0)),
                _ => None,
            };
            ToolCallDto {
                id: id.clone(),
                session_id: session_id.clone(),
                message_id: message_id.clone(),
                name: tool.clone(),
                mcp_server,
                summary: state.title.clone().unwrap_or_else(|| tool.clone()),
                arguments_json: state.input.to_string(),
                result_text: state.output.clone(),
                error_text: state.error.clone(),
                status: match state.status {
                    ToolStateKind::Pending => "PENDING",
                    ToolStateKind::Running => "RUNNING",
                    ToolStateKind::Completed => "COMPLETED",
                    ToolStateKind::Error => "FAILED",
                }
                .to_string(),
                duration_ms,
                started_at_ms: state.time_start.unwrap_or(0),
                metadata,
            }
        }
        _ => ToolCallDto {
            id: part.id().to_string(),
            session_id: String::new(),
            message_id: String::new(),
            name: "unknown".into(),
            mcp_server: None,
            summary: String::new(),
            arguments_json: "{}".into(),
            result_text: None,
            error_text: None,
            status: "RUNNING".into(),
            duration_ms: None,
            started_at_ms: 0,
            metadata: BTreeMap::new(),
        },
    }
}

fn mcp_server_for_tool_name(name: &str, configured: &[String]) -> Option<String> {
    for server in configured {
        let prefix = format!(
            "{}_",
            server
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                })
                .collect::<String>()
        );
        if name.starts_with(&prefix) {
            return Some(server.clone());
        }
    }
    None
}

fn mcp_usage(engine: &SessionEngine, messages: &[Message]) -> Vec<McpServerUsageDto> {
    let configured: Vec<String> = engine.config.mcp.keys().cloned().collect();
    let mut usage: BTreeMap<String, BTreeMap<String, u32>> = BTreeMap::new();
    for server in &configured {
        usage.entry(server.clone()).or_default();
    }
    for message in messages {
        for part in &message.parts {
            if let Part::Tool { tool, state, .. } = part
                && let Some(server) = mcp_server_for_tool_name(tool, &configured)
            {
                let count = usage
                    .entry(server)
                    .or_default()
                    .entry(tool.clone())
                    .or_default();
                *count += 1;
                let _ = state;
            }
        }
    }
    usage
        .into_iter()
        .filter(|(server_name, _)| {
            // Only report MCP servers that actually ran at least one tool.
            messages.iter().any(|message| {
                message.parts.iter().any(|part| {
                    matches!(part, Part::Tool { tool, .. } if mcp_server_for_tool_name(tool, &configured).as_deref() == Some(server_name.as_str()))
                })
            })
        })
        .map(|(server_name, tool_counts)| McpServerUsageDto {
            server_name,
            connected: true,
            tool_counts,
        })
        .collect()
}

fn current_context_tokens(messages: &[Message]) -> u64 {
    for msg in messages.iter().rev() {
        if msg.role == MessageRole::Assistant && (msg.tokens.input > 0 || msg.tokens.output > 0) {
            return msg
                .tokens
                .input
                .saturating_add(msg.tokens.output)
                .saturating_add(msg.tokens.reasoning);
        }
    }
    0
}

struct GitInfo {
    branch: Option<String>,
    dirty: bool,
    ahead: i32,
    behind: i32,
    summary: Option<String>,
}

fn git_info(dir: &std::path::Path) -> GitInfo {
    if !dir.is_dir() {
        return GitInfo {
            branch: None,
            dirty: false,
            ahead: 0,
            behind: 0,
            summary: None,
        };
    }
    let branch = run_git(dir, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "HEAD");
    let status = run_git(dir, &["status", "--porcelain=v1"]).unwrap_or_default();
    let dirty = !status.trim().is_empty();
    let changed = status.lines().filter(|l| !l.trim().is_empty()).count();
    let (ahead, behind) = run_git(
        dir,
        &["rev-list", "--left-right", "--count", "@{upstream}...HEAD"],
    )
    .and_then(|raw| {
        let mut parts = raw.split_whitespace();
        let behind = parts.next()?.parse::<i32>().ok()?;
        let ahead = parts.next()?.parse::<i32>().ok()?;
        Some((ahead, behind))
    })
    .unwrap_or((0, 0));
    let summary = if dirty {
        Some(format!("{changed} changed file(s)"))
    } else {
        Some("clean".to_string())
    };
    GitInfo {
        branch,
        dirty,
        ahead,
        behind,
        summary,
    }
}

fn run_git(dir: &std::path::Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).to_string())
}

impl MobileHub {
    /// Arc-taking variant used by HTTP handlers; avoids any unsafe reference recovery.
    pub fn send_message_arc(
        self: &Arc<Self>,
        auth: &AuthContext,
        session_id: &str,
        req: SendMessageRequest,
    ) -> Result<MessageDto, ApiError> {
        let session = self
            .engine
            .store
            .get_session(session_id)
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::not_found("Session not found"))?;
        if session.parent_id.is_some() {
            return Err(ApiError::new(
                "FORBIDDEN_SCOPE",
                "SubAgent sessions cannot receive direct client messages",
            ));
        }
        if req.origin_device_id != auth.device_id {
            return Err(ApiError::new(
                "FORBIDDEN_SCOPE",
                "originDeviceId must match the authenticated device",
            ));
        }
        if req.content.trim().is_empty() && req.attachments.is_empty() {
            return Err(ApiError::new("INVALID_REQUEST", "Message content is empty"));
        }
        if req.content.len() > 1_000_000 {
            return Err(ApiError::new(
                "INVALID_REQUEST",
                "Message content is too large",
            ));
        }
        if req.attachments.len() > 16 {
            return Err(ApiError::new("INVALID_REQUEST", "Too many attachments"));
        }
        let mut content = req.content.clone();
        let mut saved_attachments: Vec<AttachmentDto> = Vec::new();
        if !req.attachments.is_empty() {
            content.push_str("\n\n[Attachments]\n");
            let mut total_bytes = 0usize;
            let attachment_dir = self
                .engine
                .worktree
                .join(".homecode")
                .join("mobile-attachments");
            for att in &req.attachments {
                let safe_name: String = att
                    .name
                    .chars()
                    .filter(|c| !c.is_control() && *c != '/' && *c != '\\')
                    .take(120)
                    .collect();
                let safe_name = if safe_name.trim().is_empty() {
                    "attachment".to_string()
                } else {
                    safe_name
                };
                let mut saved_path: Option<String> = None;
                let mut size = att.size_bytes;
                if let Some(raw) = att.data_base64.as_deref() {
                    let bytes = STANDARD
                        .decode(raw)
                        .map_err(|_| ApiError::bad_request("Attachment is not valid base64"))?;
                    if bytes.len() > 5 * 1024 * 1024 {
                        return Err(ApiError::bad_request("Attachment exceeds 5 MiB limit"));
                    }
                    total_bytes += bytes.len();
                    if total_bytes > 10 * 1024 * 1024 {
                        return Err(ApiError::bad_request(
                            "Total attachments exceed 10 MiB limit",
                        ));
                    }
                    std::fs::create_dir_all(&attachment_dir)
                        .map_err(|e| ApiError::internal(format!("create attachment dir: {e}")))?;
                    let safe_id: String = att
                        .id
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                        .take(64)
                        .collect();
                    let prefix = if safe_id.is_empty() {
                        homecode_core::id::ascending(homecode_core::id::Prefix::Job)
                    } else {
                        safe_id
                    };
                    let file_name = format!("{prefix}_{safe_name}");
                    let path = attachment_dir.join(&file_name);
                    write_private(&path, &bytes)
                        .map_err(|e| ApiError::internal(format!("write attachment: {e}")))?;
                    size = bytes.len() as u64;
                    saved_path = Some(format!(".homecode/mobile-attachments/{file_name}"));
                }
                let mut saved = att.clone();
                saved.name = safe_name.clone();
                saved.size_bytes = size;
                saved.data_base64 = None;
                if let Some(path) = saved_path {
                    saved.local_uri = Some(path.clone());
                    content.push_str(&format!(
                        "- {} ({}, {} bytes) saved at {}\n",
                        safe_name, att.mime_type, size, path
                    ));
                } else {
                    content.push_str(&format!(
                        "- {} ({}, {} bytes) id={}\n",
                        safe_name, att.mime_type, size, att.id
                    ));
                }
                saved_attachments.push(saved);
            }
        }
        let agent = req.agent.clone().or(session.agent.clone());
        let model = req
            .model
            .as_deref()
            .and_then(homecode_core::agent::parse_model_ref)
            .or(session.model.clone());
        self.record_execution_start(session_id, &auth.device_id, &auth.label, "android");
        let now = Utc::now().timestamp_millis();
        let optimistic = MessageDto {
            id: format!(
                "pending_{}",
                homecode_core::id::ascending(homecode_core::id::Prefix::Message)
            ),
            session_id: session_id.to_string(),
            role: "USER".to_string(),
            content: req.content.clone(),
            streaming: false,
            created_at_ms: now,
            attachments: saved_attachments,
            tool_calls: Vec::new(),
            error_text: None,
            reasoning: None,
        };
        let engine = Arc::clone(&self.engine);
        let hub = Arc::clone(self);
        let sid = session_id.to_string();
        let origin = auth.device_id.clone();
        let _ = &hub;
        let _ = &origin;
        tokio::spawn(async move {
            let _ = engine.prompt(&sid, &content, agent.as_deref(), model).await;
        });
        Ok(optimistic)
    }
}
