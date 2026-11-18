use std::env;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use directories::BaseDirs;
use homecode_core::config::CompanionConfig;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;

#[cfg(unix)]
use tokio::net::UnixStream;

static NEXT_REQ_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompanionKind {
    HomeMem,
    HomeGrep,
}

impl CompanionKind {
    pub fn binary_names(self) -> &'static [&'static str] {
        match self {
            Self::HomeMem => &["homemem"],
            Self::HomeGrep => &["homegrep", "hg"],
        }
    }

    pub fn env_override_keys(self) -> &'static [&'static str] {
        match self {
            Self::HomeMem => &["HOMEMEM_BIN", "HOME_MEM_PATH"],
            Self::HomeGrep => &["HOMEGREP_BIN", "HOME_GREP_PATH"],
        }
    }

    pub fn socket_prefix(self) -> &'static str {
        match self {
            Self::HomeMem => "homemem",
            Self::HomeGrep => "homegrep",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NdjsonRequest<'a> {
    id: u64,
    method: &'a str,
    params: Value,
}

#[derive(Debug, Clone, Deserialize)]
struct NdjsonResponse {
    #[allow(dead_code)]
    id: Option<u64>,
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    result: Value,
    #[serde(default)]
    error: Option<String>,
}

/// Lightweight, engine-free client for standalone `HomeMem` and `HomeGrep` companions.
/// Detects installed binaries or active Unix sockets and executes native operations in the
/// background without embedding either companion's internal code or using generic MCP.
pub struct CompanionClient {
    kind: CompanionKind,
    command: Option<Vec<String>>,
    database_or_root: String,
    socket_path: PathBuf,
    #[cfg(unix)]
    stream: Mutex<Option<UnixStream>>,
    #[cfg(not(unix))]
    _marker: Mutex<()>,
}

impl CompanionClient {
    pub fn detect(
        kind: CompanionKind,
        cfg: Option<&CompanionConfig>,
        workspace_root: &Path,
    ) -> Self {
        let enabled = cfg.and_then(|c| c.enabled).unwrap_or(true);
        let command = if !enabled {
            None
        } else {
            resolve_command(kind, cfg)
        };

        let database_or_root = match kind {
            CompanionKind::HomeMem => cfg
                .and_then(|c| c.database.clone())
                .unwrap_or_else(default_homemem_db),
            CompanionKind::HomeGrep => workspace_root.display().to_string(),
        };

        let socket_path = cfg
            .and_then(|c| c.socket.as_ref().map(PathBuf::from))
            .unwrap_or_else(|| default_socket(kind.socket_prefix(), &database_or_root));

        Self {
            kind,
            command,
            database_or_root,
            socket_path,
            #[cfg(unix)]
            stream: Mutex::new(None),
            #[cfg(not(unix))]
            _marker: Mutex::new(()),
        }
    }

    pub fn is_available(&self) -> bool {
        self.command.is_some() || self.socket_path.exists()
    }

    pub fn binary_command(&self) -> Option<&[String]> {
        self.command.as_deref()
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        #[cfg(unix)]
        {
            if let Ok(res) = self.request_unix(method, params.clone()).await {
                return Ok(res);
            }
        }

        // Fallback to CLI invocation for single-shot portability (e.g. Windows or daemonless setup).
        self.request_cli(method, params).await
    }

    #[cfg(unix)]
    async fn request_unix(&self, method: &str, params: Value) -> Result<Value, String> {
        let mut guard = self.stream.lock().await;
        if guard.is_none() {
            let stream = match UnixStream::connect(&self.socket_path).await {
                Ok(s) => s,
                Err(_) => {
                    self.spawn_daemon().await?;
                    let mut connected = None;
                    for _ in 0..40 {
                        if let Ok(s) = UnixStream::connect(&self.socket_path).await {
                            connected = Some(s);
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    connected.ok_or_else(|| {
                        format!(
                            "{} daemon socket unreachable at {}",
                            self.kind.socket_prefix(),
                            self.socket_path.display()
                        )
                    })?
                }
            };
            *guard = Some(stream);
        }

        let stream = guard.as_mut().ok_or_else(|| "missing stream".to_string())?;
        let id = NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed);
        let line = serde_json::to_string(&NdjsonRequest { id, method, params })
            .map_err(|e| e.to_string())?;

        if let Err(e) = stream.write_all(format!("{line}\n").as_bytes()).await {
            *guard = None;
            return Err(format!("companion socket write failed: {e}"));
        }

        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        let read_res = tokio::time::timeout(
            Duration::from_secs(10),
            reader.read_line(&mut resp_line),
        )
        .await
        .map_err(|_| format!("companion request timed out: {method}"))?;

        match read_res {
            Ok(0) => {
                *guard = None;
                Err("companion socket closed".into())
            }
            Ok(_) => {
                let parsed: NdjsonResponse =
                    serde_json::from_str(&resp_line).map_err(|e| e.to_string())?;
                if parsed.ok {
                    Ok(parsed.result)
                } else {
                    Err(parsed
                        .error
                        .unwrap_or_else(|| format!("{} request failed", self.kind.socket_prefix())))
                }
            }
            Err(e) => {
                *guard = None;
                Err(format!("companion socket read failed: {e}"))
            }
        }
    }

    #[cfg(unix)]
    async fn spawn_daemon(&self) -> Result<(), String> {
        let Some(cmd_parts) = &self.command else {
            return Err(format!("{} binary not detected", self.kind.socket_prefix()));
        };
        let (bin, base_args) = cmd_parts
            .split_first()
            .ok_or_else(|| "empty companion command".to_string())?;

        let mut cmd = Command::new(bin);
        cmd.args(base_args);
        match self.kind {
            CompanionKind::HomeMem => {
                cmd.args([
                    "serve",
                    "--database",
                    &self.database_or_root,
                    "--socket",
                    &self.socket_path.display().to_string(),
                ]);
            }
            CompanionKind::HomeGrep => {
                cmd.args([
                    "serve",
                    "--root",
                    &self.database_or_root,
                    "--socket",
                    &self.socket_path.display().to_string(),
                ]);
            }
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to spawn {} daemon: {e}", self.kind.socket_prefix()))?;
        Ok(())
    }

    async fn request_cli(&self, method: &str, params: Value) -> Result<Value, String> {
        let Some(cmd_parts) = &self.command else {
            return Err(format!(
                "{} is not installed or configured",
                self.kind.socket_prefix()
            ));
        };
        let (bin, base_args) = cmd_parts
            .split_first()
            .ok_or_else(|| "empty companion command".to_string())?;

        let mut cmd = Command::new(bin);
        cmd.args(base_args);
        match self.kind {
            CompanionKind::HomeMem => {
                cmd.args(["memory", "--database", &self.database_or_root]);
                let mut payload = match params {
                    Value::Object(map) => map,
                    _ => serde_json::Map::new(),
                };
                payload.insert("subtool".into(), json!(method));
                let mut child = cmd
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| format!("failed to spawn homemem: {e}"))?;
                if let Some(mut stdin) = child.stdin.take() {
                    let body = serde_json::to_vec(&Value::Object(payload))
                        .map_err(|e| e.to_string())?;
                    stdin.write_all(&body).await.map_err(|e| e.to_string())?;
                }
                let output = child.wait_with_output().await.map_err(|e| e.to_string())?;
                if !output.status.success() {
                    return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
                }
                serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())
            }
            CompanionKind::HomeGrep => {
                // Native Rust HomeGrep CLI JSON mode fallback.
                let query = params
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                cmd.args(["--json", "--root", &self.database_or_root, query]);
                let output = cmd
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
                    .await
                    .map_err(|e| format!("failed to execute homegrep: {e}"))?;
                if !output.status.success() {
                    return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
                }
                serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())
            }
        }
    }
}

#[derive(Clone)]
pub struct Companions {
    pub homemem: std::sync::Arc<CompanionClient>,
    pub homegrep: std::sync::Arc<CompanionClient>,
}

impl Companions {
    pub fn detect(
        homemem_cfg: Option<&CompanionConfig>,
        homegrep_cfg: Option<&CompanionConfig>,
        workspace_root: &Path,
    ) -> Self {
        Self {
            homemem: std::sync::Arc::new(CompanionClient::detect(
                CompanionKind::HomeMem,
                homemem_cfg,
                workspace_root,
            )),
            homegrep: std::sync::Arc::new(CompanionClient::detect(
                CompanionKind::HomeGrep,
                homegrep_cfg,
                workspace_root,
            )),
        }
    }
}

fn resolve_command(kind: CompanionKind, cfg: Option<&CompanionConfig>) -> Option<Vec<String>> {
    if let Some(cmd) = cfg.map(|c| &c.command)
        && !cmd.is_empty()
    {
        return Some(cmd.clone());
    }

    for key in kind.env_override_keys() {
        if let Ok(val) = env::var(key)
            && !val.trim().is_empty()
        {
            return Some(vec![val]);
        }
    }

    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for name in kind.binary_names() {
            let candidate = dir.join(format!("{name}{}", env::consts::EXE_SUFFIX));
            if candidate.is_file() {
                return Some(vec![candidate.display().to_string()]);
            }
        }
    }

    for name in kind.binary_names() {
        if let Ok(found) = which::which(name) {
            return Some(vec![found.display().to_string()]);
        }
    }

    None
}

fn default_homemem_db() -> String {
    if let Ok(xdg) = env::var("XDG_STATE_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg)
            .join("homemem")
            .join("homemem.sqlite3")
            .display()
            .to_string();
    }
    if let Some(base) = BaseDirs::new() {
        return base
            .home_dir()
            .join(".local/state/homemem/homemem.sqlite3")
            .display()
            .to_string();
    }
    ".homemem-state/homemem.sqlite3".to_string()
}

fn default_socket(prefix: &str, key: &str) -> PathBuf {
    let runtime_dir = env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);

    let mut hasher = Sha256::new();
    hasher.update([0u8]);
    hasher.update(key.as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    runtime_dir.join(format!("{prefix}-{}.sock", &hex[..16]))
}
