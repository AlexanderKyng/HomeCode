use std::env;
use std::fs::OpenOptions;
use std::io::Write as StdWrite;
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
    /// Extra env for the companion process (e.g. HOMEGREP_JINA_MODEL_DIR).
    extra_env: std::collections::BTreeMap<String, String>,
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

        let extra_env = cfg.map(|c| c.env.clone()).unwrap_or_default();

        Self {
            kind,
            enabled,
            command,
            database_or_root,
            extra_env,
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
                request_homemem_cli(bin, base_args, &self.database_or_root, method, params).await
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

        // Real `homegrep-mcp` exposes a single `search` tool
        // (`{query, mode, max_results}`) and no symbol inspection; this is
        // the contract verified live against the HomeGrep release binary.
        let (tool_name, mut arguments) = match method {
            "search.hybrid" | "search.structural" | "search_files" => {
                let query = params
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let limit = params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(20)
                    .clamp(1, 50) as usize;
                (
                    "search",
                    json!({ "query": query, "mode": "hybrid", "max_results": limit }),
                )
            }
            "inspect.symbols" | "inspect_file_symbols" => {
                return Err(
                    "homegrep-mcp only exposes the `search` tool; symbol inspection is not supported"
                        .to_string(),
                );
            }
            other => return Err(format!("Unsupported HomeGrep MCP method '{other}'")),
        };

        let mut call_res = call_mcp_tool(session, tool_name, arguments.clone()).await;
        // A model-less homegrep-mcp (no HOMEGREP_JINA_MODEL_DIR) rejects
        // hybrid requests. When no embedding model is resolvable, degrade to
        // lexical retrieval so the tool still works on unconfigured hosts.
        // When a model dir IS configured, hybrid is the nominal mode: surface
        // the error instead of silently training/rolling out on lexical.
        if call_res
            .as_ref()
            .is_err_and(|err| err.contains("requires a local embedding model"))
            && !self.homegrep_embedding_model_configured()
        {
            arguments["mode"] = json!("lexical");
            call_res = call_mcp_tool(session, tool_name, arguments).await;
        }
        if call_res.is_err() {
            *guard = None;
        }
        call_res
    }

    fn homegrep_embedding_model_configured(&self) -> bool {
        self.extra_env.contains_key("HOMEGREP_JINA_MODEL_DIR")
            || env::var_os("HOMEGREP_JINA_MODEL_DIR").is_some()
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
            .envs(&self.extra_env)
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

async fn request_homemem_cli(
    bin: &str,
    base_args: &[String],
    database: &str,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    if matches!(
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
        let mut payload = normalize_params_for_homemem_cli(method, params);
        payload.insert("subtool".into(), json!(cli_subtool_name(method)));
        let input =
            serde_json::to_vec(&Value::Object(payload)).map_err(|error| error.to_string())?;
        let output = run_homemem_cli(
            bin,
            base_args,
            vec!["memory".into(), "--database".into(), database.into()],
            Some(input),
        )
        .await?;
        return serde_json::from_str(&output).map_err(|error| error.to_string());
    }

    match method {
        "ping" | "version" => {
            let output = run_homemem_cli(bin, base_args, vec!["version".into()], None).await?;
            let protocol_version = parse_protocol_version(&output)?;
            if method == "ping" {
                Ok(json!({ "pong": true, "protocol_version": protocol_version }))
            } else {
                Ok(json!({
                    "protocol_version": protocol_version,
                    "engine_version": output.split_whitespace().nth(1).unwrap_or_default(),
                }))
            }
        }
        "observe" => {
            let observations = if params.is_array() {
                params
            } else {
                Value::Array(vec![params])
            };
            let received = observations.as_array().map_or(0, Vec::len);
            let report =
                run_homemem_shadow_cli(bin, base_args, database, &observations, None).await?;
            Ok(json!({ "ingested": report["ingested"], "received": received }))
        }
        "shadow" => {
            let observations = params
                .get("observations")
                .cloned()
                .unwrap_or_else(|| json!([]));
            let request = params.get("request").filter(|value| !value.is_null());
            run_homemem_shadow_cli(bin, base_args, database, &observations, request).await
        }
        "recall" => {
            let report =
                run_homemem_shadow_cli(bin, base_args, database, &json!([]), Some(&params)).await?;
            Ok(json!({
                "request_id": homemem_request_id(&params),
                "retrieval": report.get("retrieval").cloned().unwrap_or(Value::Null),
            }))
        }
        "metrics" => {
            let report = run_homemem_shadow_cli(bin, base_args, database, &json!([]), None).await?;
            Ok(json!({ "metrics": report.get("metrics").cloned().unwrap_or(Value::Null) }))
        }
        "compile" => {
            let full = params.get("full").and_then(Value::as_bool).unwrap_or(false);
            let mut args = vec!["compile".into(), "--database".into(), database.into()];
            if full {
                args.push("--full".into());
            }
            let output = run_homemem_cli(bin, base_args, args, None).await?;
            Ok(json!({
                "episodes": cli_count_before(&output, "episodes")?,
                "knowledge": cli_count_before(&output, "knowledge")?,
                "rules": cli_count_before(&output, "rules")?,
            }))
        }
        "delete_observation" => {
            let id = params
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing id".to_string())?;
            let output = run_homemem_cli(
                bin,
                base_args,
                vec![
                    "delete".into(),
                    "--database".into(),
                    database.into(),
                    "--id".into(),
                    id.into(),
                ],
                None,
            )
            .await?;
            Ok(json!({ "deleted": output.starts_with("Deleted observation ") }))
        }
        "expire_observations_before" => {
            let cutoff_ms = params
                .get("cutoff_ms")
                .and_then(Value::as_i64)
                .ok_or_else(|| "missing cutoff_ms".to_string())?;
            let output = run_homemem_cli(
                bin,
                base_args,
                vec![
                    "expire".into(),
                    "--database".into(),
                    database.into(),
                    "--before-ms".into(),
                    cutoff_ms.to_string(),
                ],
                None,
            )
            .await?;
            Ok(json!({
                "deleted": cli_count_before(&output, "observations")?,
                "cutoff_ms": cutoff_ms,
            }))
        }
        other => Err(format!("unsupported HomeMem CLI operation '{other}'")),
    }
}

async fn run_homemem_cli(
    bin: &str,
    base_args: &[String],
    args: Vec<String>,
    input: Option<Vec<u8>>,
) -> Result<String, String> {
    let mut child = Command::new(bin)
        .args(base_args)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("failed to spawn homemem: {error}"))?;
    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
        stdin
            .write_all(&input)
            .await
            .map_err(|error| error.to_string())?;
    }
    let output = child
        .wait_with_output()
        .await
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    String::from_utf8(output.stdout).map_err(|error| error.to_string())
}

async fn run_homemem_shadow_cli(
    bin: &str,
    base_args: &[String],
    database: &str,
    observations: &Value,
    request: Option<&Value>,
) -> Result<Value, String> {
    let trace = TempObservationFile::create(observations)?;
    let input = request
        .map(serde_json::to_vec)
        .transpose()
        .map_err(|error| error.to_string())?;
    let output = run_homemem_cli(
        bin,
        base_args,
        vec![
            "shadow".into(),
            "--database".into(),
            database.into(),
            "--trace".into(),
            trace.path.display().to_string(),
        ],
        input,
    )
    .await?;
    serde_json::from_str(&output).map_err(|error| error.to_string())
}

struct TempObservationFile {
    path: PathBuf,
}

impl TempObservationFile {
    fn create(observations: &Value) -> Result<Self, String> {
        let entries = match observations {
            Value::Array(entries) => entries.as_slice(),
            Value::Null => &[],
            value => std::slice::from_ref(value),
        };
        let mut contents = Vec::new();
        for entry in entries {
            serde_json::to_writer(&mut contents, entry).map_err(|error| error.to_string())?;
            contents.push(b'\n');
        }

        let temp_dir = env::temp_dir();
        for _ in 0..8 {
            let path = temp_dir.join(format!(
                "homemem-homecode-{}-{}.jsonl",
                std::process::id(),
                NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed)
            ));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(mut file) => {
                    if let Err(error) = file.write_all(&contents) {
                        let _ = std::fs::remove_file(&path);
                        return Err(error.to_string());
                    }
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.to_string()),
            }
        }
        Err("could not create a private temporary HomeMem trace".to_string())
    }
}

impl Drop for TempObservationFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn parse_protocol_version(output: &str) -> Result<u64, String> {
    output
        .trim()
        .split_once("(protocol ")
        .and_then(|(_, value)| value.strip_suffix(')'))
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| format!("could not read HomeMem protocol version from '{output}'"))
}

fn cli_count_before(output: &str, word: &str) -> Result<usize, String> {
    let words: Vec<_> = output.split_whitespace().collect();
    let index = words
        .iter()
        .position(|candidate| candidate.trim_matches(|ch: char| !ch.is_alphanumeric()) == word)
        .ok_or_else(|| format!("could not read '{word}' from HomeMem CLI output"))?;
    words
        .get(index.wrapping_sub(1))
        .and_then(|value| {
            value
                .trim_matches(|ch: char| !ch.is_ascii_digit())
                .parse()
                .ok()
        })
        .ok_or_else(|| format!("could not parse '{word}' from HomeMem CLI output"))
}

fn homemem_request_id(request: &Value) -> String {
    let fields = [
        "package",
        "package_version",
        "diagnostic_fingerprint",
        "symbol",
    ];
    let mut hasher = Sha256::new();
    for field in fields {
        hasher.update([0]);
        hasher.update(
            request
                .get(field)
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
    }
    let digest = hasher.finalize();
    let hex = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("request-{hex}")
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

#[cfg(test)]
mod homemem_cli_tests {
    use super::*;

    #[test]
    fn temporary_observation_trace_is_private_and_removed() {
        let trace = TempObservationFile::create(&json!([])).expect("temporary trace");
        let path = trace.path.clone();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("trace metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0);
        }
        drop(trace);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn cli_fallback_covers_home_mem_operations_without_mcp() {
        let candidates = [
            "/mnt/Core/Projects/homemem/target/release/homemem",
            "/mnt/Core/Projects/HomeCode/packages/homecode/dist/homecode-linux-x64/bin/homemem",
        ];
        let Some(binary) = candidates.iter().find(|path| Path::new(path).is_file()) else {
            eprintln!("skipping HomeMem CLI contract test: binary not present on disk");
            return;
        };

        let tmp = tempfile::tempdir().expect("temporary HomeMem state");
        let private_dir = tmp.path().join("homemem_private");
        std::fs::create_dir_all(&private_dir).expect("private state directory");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&private_dir, std::fs::Permissions::from_mode(0o700))
                .expect("private directory permissions");
        }
        let database = private_dir.join("homemem.sqlite3");
        let binary = *binary;
        let base_args = Vec::new();

        let version = request_homemem_cli(
            binary,
            &base_args,
            database.to_str().expect("UTF-8 temp path"),
            "version",
            json!({}),
        )
        .await
        .expect("version");
        assert!(version["protocol_version"].as_u64().is_some());

        let ping = request_homemem_cli(
            binary,
            &base_args,
            database.to_str().expect("UTF-8 temp path"),
            "ping",
            json!({}),
        )
        .await
        .expect("ping");
        assert_eq!(ping["pong"], json!(true));

        let observation = json!({
            "id": "homemem-cli-observation",
            "occurred_at_ms": 1_800_000_000_000_i64,
            "sequence": 1,
            "stream": {
                "producer": "homecode-rust-contract",
                "workspace_id": "contract-suite",
                "session_id": "cli-contract"
            },
            "correlation_id": null,
            "kind": {
                "type": "explicit_memory_observed",
                "content": "HomeMem CLI observation marker",
                "scope": "contract-suite",
                "topic": "native-api",
                "author": "contract-test"
            }
        });
        let observed = request_homemem_cli(
            binary,
            &base_args,
            database.to_str().expect("UTF-8 temp path"),
            "observe",
            json!([observation]),
        )
        .await
        .expect("observe via shadow CLI");
        assert_eq!(observed["ingested"], json!(1));

        let search = request_homemem_cli(
            binary,
            &base_args,
            database.to_str().expect("UTF-8 temp path"),
            "search",
            json!({ "query": "HomeMem CLI observation marker", "scope": "contract-suite" }),
        )
        .await
        .expect("search");
        assert!(
            search["results"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        );

        let read = request_homemem_cli(
            binary,
            &base_args,
            database.to_str().expect("UTF-8 temp path"),
            "read",
            json!({ "scope": "contract-suite", "limit": 10 }),
        )
        .await
        .expect("read");
        assert!(
            read["results"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        );

        let recall_request = json!({
            "package": "homecode-contract",
            "package_version": "0.1.0",
            "diagnostic_fingerprint": "cli-contract-fingerprint",
            "symbol": "MemoryTool",
            "token_budget": 128
        });
        let shadow = request_homemem_cli(
            binary,
            &base_args,
            database.to_str().expect("UTF-8 temp path"),
            "shadow",
            json!({ "observations": [], "request": recall_request }),
        )
        .await
        .expect("shadow");
        assert!(shadow.get("retrieval").is_some());

        let recall = request_homemem_cli(
            binary,
            &base_args,
            database.to_str().expect("UTF-8 temp path"),
            "recall",
            recall_request,
        )
        .await
        .expect("recall via shadow CLI");
        assert!(recall["request_id"].as_str().is_some());
        assert!(recall.get("retrieval").is_some());

        let metrics = request_homemem_cli(
            binary,
            &base_args,
            database.to_str().expect("UTF-8 temp path"),
            "metrics",
            json!({}),
        )
        .await
        .expect("metrics via shadow CLI");
        assert!(metrics.get("metrics").is_some());

        let compile = request_homemem_cli(
            binary,
            &base_args,
            database.to_str().expect("UTF-8 temp path"),
            "compile",
            json!({ "full": true }),
        )
        .await
        .expect("compile");
        assert!(compile.get("episodes").is_some());

        for (method, params, key) in [
            (
                "policy_check",
                json!({ "scope": "contract-suite" }),
                "policies",
            ),
            (
                "policy_list",
                json!({ "scope": "contract-suite" }),
                "policies",
            ),
            ("skill_list", json!({ "scope": "contract-suite" }), "skills"),
            ("status", json!({}), "status"),
        ] {
            let result = request_homemem_cli(
                binary,
                &base_args,
                database.to_str().expect("UTF-8 temp path"),
                method,
                params,
            )
            .await
            .unwrap_or_else(|error| panic!("{method}: {error}"));
            assert!(result.get(key).is_some(), "{method} result: {result}");
        }

        let written = request_homemem_cli(
            binary,
            &base_args,
            database.to_str().expect("UTF-8 temp path"),
            "write",
            json!({
                "content": "HomeMem CLI write marker",
                "scope": "contract-suite",
                "topic": "cli",
                "author": "contract-test",
                "session_id": "cli-contract"
            }),
        )
        .await
        .expect("write");
        let observation_id = written["observation_id"]
            .as_str()
            .expect("write observation id");
        let deleted = request_homemem_cli(
            binary,
            &base_args,
            database.to_str().expect("UTF-8 temp path"),
            "delete_observation",
            json!({ "id": observation_id }),
        )
        .await
        .expect("delete observation");
        assert_eq!(deleted["deleted"], json!(true));

        let expired = request_homemem_cli(
            binary,
            &base_args,
            database.to_str().expect("UTF-8 temp path"),
            "expire_observations_before",
            json!({ "cutoff_ms": 9_000_000_000_000_000_i64 }),
        )
        .await
        .expect("expire observations");
        assert!(expired["deleted"].as_u64().is_some());
    }
}
