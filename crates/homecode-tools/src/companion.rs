use std::env;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use directories::BaseDirs;
use homecode_core::config::CompanionConfig;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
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
            Self::HomeGrep => &["homegrep-mcp", "homegrep", "hg"],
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

enum TransportFailure {
    Unavailable(String),
    Domain(String),
}

struct StdioMcpSession {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

/// Lightweight, engine-free client for standalone `HomeMem` and `HomeGrep` companions.
/// Detects installed binaries or active Unix sockets and communicates over versioned
/// NDJSON IPC (`homemem`), MCP stdio JSON-RPC (`homegrep-mcp`), or CLI fallback
/// without embedding either companion's internal engine.
pub struct CompanionClient {
    kind: CompanionKind,
    enabled: bool,
    command: Option<Vec<String>>,
    database_or_root: String,
    socket_path: PathBuf,
    #[cfg(unix)]
    stream: Mutex<Option<UnixStream>>,
    #[cfg(not(unix))]
    _marker: Mutex<()>,
    mcp_session: Mutex<Option<StdioMcpSession>>,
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
            enabled,
            command,
            database_or_root,
            socket_path,
            #[cfg(unix)]
            stream: Mutex::new(None),
            #[cfg(not(unix))]
            _marker: Mutex::new(()),
            mcp_session: Mutex::new(None),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn is_available(&self) -> bool {
        self.enabled && (self.command.is_some() || self.socket_path.exists())
    }

    pub fn binary_command(&self) -> Option<&[String]> {
        self.command.as_deref()
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn uses_homegrep_mcp_stdio(&self) -> bool {
        if self.kind != CompanionKind::HomeGrep {
            return false;
        }
        let Some(first) = self.command.as_ref().and_then(|c| c.first()) else {
            return false;
        };
        Path::new(first)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.contains("homegrep-mcp"))
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        if !self.enabled {
            return Err(format!(
                "{} companion is disabled",
                self.kind.socket_prefix()
            ));
        }

        if self.uses_homegrep_mcp_stdio() {
            return self.request_homegrep_mcp(method, params).await;
        }

        let socket_params = match self.kind {
            CompanionKind::HomeMem => normalize_params_for_homemem_serve(params.clone()),
            CompanionKind::HomeGrep => params.clone(),
        };

        #[cfg(unix)]
        {
            match self.request_unix(method, socket_params).await {
                Ok(res) => return Ok(res),
                Err(TransportFailure::Domain(err)) => return Err(err),
                Err(TransportFailure::Unavailable(_)) => {}
            }
        }

        // Fallback to CLI invocation only when Unix socket transport is unavailable.
        self.request_cli(method, params).await
    }

    #[cfg(unix)]
    async fn request_unix(&self, method: &str, params: Value) -> Result<Value, TransportFailure> {
        let mut guard = self.stream.lock().await;
        if guard.is_none() {
            let mut stream = match UnixStream::connect(&self.socket_path).await {
                Ok(s) => s,
                Err(_) => {
                    self.spawn_daemon()
                        .await
                        .map_err(TransportFailure::Unavailable)?;
                    let mut connected = None;
                    for _ in 0..40 {
                        if let Ok(s) = UnixStream::connect(&self.socket_path).await {
                            connected = Some(s);
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    connected.ok_or_else(|| {
                        TransportFailure::Unavailable(format!(
                            "{} daemon socket unreachable at {}",
                            self.kind.socket_prefix(),
                            self.socket_path.display()
                        ))
                    })?
                }
            };

            if self.kind == CompanionKind::HomeMem {
                verify_homemem_handshake(&mut stream)
                    .await
                    .map_err(TransportFailure::Unavailable)?;
            }
            *guard = Some(stream);
        }

        let stream = guard
            .as_mut()
            .ok_or_else(|| TransportFailure::Unavailable("missing stream".to_string()))?;

        match send_ndjson_rpc(stream, method, params).await {
            Ok(val) => Ok(val),
            Err(TransportFailure::Unavailable(e)) => {
                *guard = None;
                Err(TransportFailure::Unavailable(e))
            }
            Err(domain) => Err(domain),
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
                if !matches!(
                    method,
                    "search"
                        | "write"
                        | "read"
                        | "status"
                        | "policy_list"
                        | "policies"
                        | "policy_check"
                        | "policy_evaluate"
                        | "skill_list"
                        | "skills"
                ) {
                    return Err(format!(
                        "HomeMem operation '{method}' requires the native daemon transport; the one-shot CLI fallback only supports memory and policy queries"
                    ));
                }
                cmd.args(["memory", "--database", &self.database_or_root]);
                let mut payload = normalize_params_for_homemem_cli(method, params);
                payload.insert("subtool".into(), json!(cli_subtool_name(method)));
                let mut child = cmd
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| format!("failed to spawn homemem: {e}"))?;
                if let Some(mut stdin) = child.stdin.take() {
                    let body =
                        serde_json::to_vec(&Value::Object(payload)).map_err(|e| e.to_string())?;
                    stdin.write_all(&body).await.map_err(|e| e.to_string())?;
                }
                let output = child.wait_with_output().await.map_err(|e| e.to_string())?;
                if !output.status.success() {
                    return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
                }
                serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())
            }
            CompanionKind::HomeGrep => {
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

    async fn request_homegrep_mcp(&self, method: &str, params: Value) -> Result<Value, String> {
        let mut guard = self.mcp_session.lock().await;
        if guard.is_none() {
            let session = self.spawn_homegrep_mcp_session().await?;
            *guard = Some(session);
        }

        let session = guard
            .as_mut()
            .ok_or_else(|| "missing homegrep-mcp session".to_string())?;

        let (tool_name, arguments) = match method {
            "search.hybrid" | "search.structural" | "search_files" => {
                let query = params
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let limit = params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(20)
                    .clamp(1, 100);
                ("search_files", json!({ "query": query, "limit": limit }))
            }
            "inspect.symbols" | "inspect_file_symbols" => ("inspect_file_symbols", params),
            other => return Err(format!("Unsupported HomeGrep MCP method '{other}'")),
        };

        let call_res = call_mcp_tool(session, tool_name, arguments).await;
        if call_res.is_err() {
            *guard = None;
        }
        call_res
    }

    async fn spawn_homegrep_mcp_session(&self) -> Result<StdioMcpSession, String> {
        let Some(cmd_parts) = &self.command else {
            return Err("homegrep-mcp binary not detected".to_string());
        };
        let (bin, base_args) = cmd_parts
            .split_first()
            .ok_or_else(|| "empty homegrep-mcp command".to_string())?;

        let mut cmd = Command::new(bin);
        cmd.args(base_args)
            .args(["--root", &self.database_or_root])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn homegrep-mcp: {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "homegrep-mcp missing stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "homegrep-mcp missing stdout".to_string())?;

        let mut session = StdioMcpSession {
            _child: child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        };

        let init_req = json!({
            "jsonrpc": "2.0",
            "id": session.next_id,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "homecode-rust", "version": env!("CARGO_PKG_VERSION") }
            }
        });
        session.next_id += 1;
        let _init_resp = send_mcp_jsonrpc(&mut session, &init_req).await?;

        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        });
        let notif_line = format!(
            "{}\n",
            serde_json::to_string(&notif).map_err(|e| e.to_string())?
        );
        session
            .stdin
            .write_all(notif_line.as_bytes())
            .await
            .map_err(|e| format!("homegrep-mcp write failed: {e}"))?;
        let _ = session.stdin.flush().await;

        Ok(session)
    }
}

#[cfg(unix)]
async fn verify_homemem_handshake(stream: &mut UnixStream) -> Result<(), String> {
    let val = match send_ndjson_rpc(stream, "version", json!({})).await {
        Ok(v) => v,
        Err(TransportFailure::Unavailable(e)) | Err(TransportFailure::Domain(e)) => {
            return Err(e);
        }
    };
    let proto = val
        .get("protocol_version")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if proto != 1 {
        return Err(format!(
            "unsupported homemem protocol_version {proto} (expected 1)"
        ));
    }
    Ok(())
}

#[cfg(unix)]
async fn send_ndjson_rpc(
    stream: &mut UnixStream,
    method: &str,
    params: Value,
) -> Result<Value, TransportFailure> {
    let id = NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed);
    let line = serde_json::to_string(&NdjsonRequest { id, method, params })
        .map_err(|e| TransportFailure::Unavailable(e.to_string()))?;

    stream
        .write_all(format!("{line}\n").as_bytes())
        .await
        .map_err(|e| {
            TransportFailure::Unavailable(format!("companion socket write failed: {e}"))
        })?;

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    let read_res = tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut resp_line))
        .await
        .map_err(|_| {
            TransportFailure::Unavailable(format!("companion request timed out: {method}"))
        })?;

    match read_res {
        Ok(0) => Err(TransportFailure::Unavailable(
            "companion socket closed".into(),
        )),
        Ok(_) => {
            let parsed: NdjsonResponse = serde_json::from_str(&resp_line)
                .map_err(|e| TransportFailure::Unavailable(e.to_string()))?;
            if parsed.ok {
                Ok(parsed.result)
            } else {
                Err(TransportFailure::Domain(
                    parsed.error.unwrap_or_else(|| format!("{method} failed")),
                ))
            }
        }
        Err(e) => Err(TransportFailure::Unavailable(format!(
            "companion socket read failed: {e}"
        ))),
    }
}

async fn send_mcp_jsonrpc(session: &mut StdioMcpSession, req: &Value) -> Result<Value, String> {
    let expected_id = req.get("id").and_then(Value::as_u64);
    let line = format!(
        "{}\n",
        serde_json::to_string(req).map_err(|e| e.to_string())?
    );
    session
        .stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("homegrep-mcp write failed: {e}"))?;
    session
        .stdin
        .flush()
        .await
        .map_err(|e| format!("homegrep-mcp flush failed: {e}"))?;

    for _ in 0..32 {
        let mut buf = String::new();
        let n = tokio::time::timeout(Duration::from_secs(15), session.stdout.read_line(&mut buf))
            .await
            .map_err(|_| "homegrep-mcp request timed out".to_string())?
            .map_err(|e| format!("homegrep-mcp read failed: {e}"))?;
        if n == 0 {
            return Err("homegrep-mcp closed stdout".to_string());
        }
        let Ok(msg) = serde_json::from_str::<Value>(buf.trim()) else {
            continue;
        };
        if let Some(exp) = expected_id
            && msg.get("id").and_then(Value::as_u64) != Some(exp)
        {
            continue;
        }
        if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("MCP error");
            return Err(format!("homegrep-mcp error: {detail}"));
        }
        return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
    }
    Err("homegrep-mcp exceeded notification limit waiting for response".to_string())
}

async fn call_mcp_tool(
    session: &mut StdioMcpSession,
    tool_name: &str,
    arguments: Value,
) -> Result<Value, String> {
    let id = session.next_id;
    session.next_id += 1;
    let req = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": tool_name,
            "arguments": arguments
        }
    });
    let result = send_mcp_jsonrpc(session, &req).await?;
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let text = extract_mcp_text(&result);
        return Err(if text.is_empty() {
            format!("homegrep-mcp tool '{tool_name}' failed")
        } else {
            text
        });
    }
    if let Some(structured) = result.get("structuredContent").filter(|v| !v.is_null()) {
        return Ok(structured.clone());
    }
    let text = extract_mcp_text(&result);
    if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
        return Ok(parsed);
    }
    Ok(json!({ "text": text }))
}

fn extract_mcp_text(result: &Value) -> String {
    result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn normalize_params_for_homemem_serve(params: Value) -> Value {
    let Value::Object(mut map) = params else {
        return params;
    };
    if !map.contains_key("scope")
        && let Some(wing) = map.get("wing").cloned()
    {
        map.insert("scope".into(), wing);
    }
    if !map.contains_key("topic")
        && let Some(room) = map.get("room").cloned()
    {
        map.insert("topic".into(), room);
    }
    Value::Object(map)
}

fn normalize_params_for_homemem_cli(method: &str, params: Value) -> Map<String, Value> {
    let mut map = match params {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    if !map.contains_key("wing")
        && let Some(scope) = map.get("scope").cloned()
    {
        map.insert("wing".into(), scope);
    }
    if !map.contains_key("room")
        && let Some(topic) = map.get("topic").cloned()
    {
        map.insert("room".into(), topic);
    }
    if method == "write" {
        map.entry("room").or_insert_with(|| json!("general"));
        map.entry("author").or_insert_with(|| json!("homecode"));
        map.entry("session_id").or_insert_with(|| json!("unknown"));
    }
    map
}

fn cli_subtool_name(method: &str) -> &str {
    match method {
        "policy_evaluate" => "policy_check",
        "policies" => "policy_list",
        "skills" => "skill_list",
        other => other,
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
