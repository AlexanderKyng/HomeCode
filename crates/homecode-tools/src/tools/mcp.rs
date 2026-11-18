use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use homecode_core::config::Config;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, oneshot};

use crate::tool::{Tool, ToolContext, ToolOutput};

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

pub struct McpClient {
    name: String,
    _child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: PendingMap,
    next_id: AtomicU64,
}

impl McpClient {
    pub async fn connect_stdio(
        name: &str,
        command: &[String],
        env: &HashMap<String, String>,
    ) -> Result<Arc<Self>, String> {
        let (bin, args) = command
            .split_first()
            .ok_or_else(|| format!("MCP server '{name}' has empty command"))?;
        let mut cmd = Command::new(bin);
        cmd.args(args)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn MCP '{name}': {e}"))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Missing MCP stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Missing MCP stdout".to_string())?;

        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let pending_reader = Arc::clone(&pending);

        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {
                        if let Ok(msg) = serde_json::from_str::<Value>(line.trim())
                            && let Some(id) = msg.get("id").and_then(Value::as_u64)
                            && let Some(tx) = pending_reader.lock().await.remove(&id)
                        {
                            if let Some(err) = msg.get("error") {
                                let _ = tx.send(Err(err.to_string()));
                            } else {
                                let _ =
                                    tx.send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
                            }
                        }
                    }
                }
            }
        });

        let client = Arc::new(Self {
            name: name.to_string(),
            _child: child,
            stdin: Arc::new(Mutex::new(stdin)),
            pending,
            next_id: AtomicU64::new(1),
        });

        let _ = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "homecode-rust", "version": "0.1.0" }
                }),
            )
            .await?;

        let notif = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        let raw = serde_json::to_string(&notif).map_err(|e| e.to_string())?;
        client
            .stdin
            .lock()
            .await
            .write_all(format!("{raw}\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;

        Ok(client)
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let line = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
        {
            let mut stdin = self.stdin.lock().await;
            if let Err(e) = stdin.write_all(format!("{line}\n").as_bytes()).await {
                self.pending.lock().await.remove(&id);
                return Err(e.to_string());
            }
            let _ = stdin.flush().await;
        }

        tokio::time::timeout(std::time::Duration::from_secs(30), rx)
            .await
            .map_err(|_| format!("MCP '{}' request timed out: {method}", self.name))?
            .map_err(|_| "MCP channel closed".to_string())?
    }

    pub async fn list_tools(&self) -> Result<Vec<Value>, String> {
        let res = self.request("tools/list", json!({})).await?;
        Ok(res
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }
}

pub struct McpToolWrapper {
    pub full_id: &'static str,
    pub tool_name: String,
    pub description: String,
    pub schema: Value,
    pub client: Arc<McpClient>,
}

#[async_trait]
impl Tool for McpToolWrapper {
    fn id(&self) -> &'static str {
        self.full_id
    }

    fn description(&self) -> String {
        self.description.clone()
    }

    fn parameters_schema(&self) -> Value {
        self.schema.clone()
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, String> {
        let res = self
            .client
            .request(
                "tools/call",
                json!({
                    "name": self.tool_name,
                    "arguments": args,
                }),
            )
            .await?;

        let text = res
            .get("content")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| serde_json::to_string_pretty(&res).unwrap_or_default());

        Ok(ToolOutput {
            title: self.full_id.to_string(),
            output: text,
            ..Default::default()
        })
    }
}

pub async fn connect_configured_mcp_tools(cfg: &Config) -> Vec<Arc<dyn Tool>> {
    let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
    for (server_name, spec) in &cfg.mcp {
        if spec.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let Some(cmd_arr) = spec.get("command").and_then(Value::as_array) else {
            continue;
        };
        let command: Vec<String> = cmd_arr
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        if command.is_empty() {
            continue;
        }
        let env: HashMap<String, String> = spec
            .get("environment")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();

        if let Ok(client) = McpClient::connect_stdio(server_name, &command, &env).await
            && let Ok(list) = client.list_tools().await
        {
            for item in list {
                let Some(tname) = item.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let sanitized =
                    format!("{}_{}", sanitize_ident(server_name), sanitize_ident(tname));
                let leaked: &'static str = Box::leak(sanitized.into_boxed_str());
                tools.push(Arc::new(McpToolWrapper {
                    full_id: leaked,
                    tool_name: tname.to_string(),
                    description: item
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    schema: item
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
                    client: Arc::clone(&client),
                }));
            }
        }
    }
    tools
}

fn sanitize_ident(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
