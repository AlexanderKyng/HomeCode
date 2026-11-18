use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, oneshot};

use crate::tool::{Tool, ToolContext, ToolOutput};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LspArgs {
    operation: String,
    file_path: String,
    line: u64,
    character: u64,
    #[serde(default)]
    query: Option<String>,
}

type PendingMap = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, String>>>>>;

struct LspServerClient {
    _child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: PendingMap,
    next_id: AtomicI64,
}

impl LspServerClient {
    async fn spawn(bin: &str, args: &[&str], root: &Path) -> Result<Arc<Self>, String> {
        let mut child = Command::new(bin)
            .args(args)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Failed to spawn LSP server '{bin}': {e}"))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Missing LSP stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Missing LSP stdout".to_string())?;

        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let pending_reader = Arc::clone(&pending);

        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut content_len: Option<usize> = None;
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                break;
                            }
                            if let Some(val) = trimmed
                                .strip_prefix("Content-Length:")
                                .or_else(|| trimmed.strip_prefix("content-length:"))
                                && let Ok(len) = val.trim().parse::<usize>()
                            {
                                content_len = Some(len);
                            }
                        }
                    }
                }

                let Some(len) = content_len else {
                    continue;
                };
                let mut buf = vec![0u8; len];
                if reader.read_exact(&mut buf).await.is_err() {
                    return;
                }
                if let Ok(msg) = serde_json::from_slice::<Value>(&buf)
                    && let Some(id) = msg.get("id").and_then(Value::as_i64)
                    && let Some(tx) = pending_reader.lock().await.remove(&id)
                {
                    if let Some(err) = msg.get("error") {
                        let _ = tx.send(Err(err.to_string()));
                    } else {
                        let _ = tx.send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
                    }
                }
            }
        });

        let client = Arc::new(Self {
            _child: child,
            stdin: Arc::new(Mutex::new(stdin)),
            pending,
            next_id: AtomicI64::new(1),
        });

        let root_uri = format!("file://{}", root.display());
        let _ = client
            .request(
                "initialize",
                json!({
                    "processId": std::process::id(),
                    "rootUri": root_uri,
                    "capabilities": {}
                }),
            )
            .await?;
        client.notify("initialized", json!({})).await?;

        Ok(client)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.write_frame(&msg).await
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(e) = self.write_frame(&msg).await {
            self.pending.lock().await.remove(&id);
            return Err(e);
        }

        tokio::time::timeout(std::time::Duration::from_secs(10), rx)
            .await
            .map_err(|_| format!("LSP request timed out: {method}"))?
            .map_err(|_| "LSP response channel closed".to_string())?
    }

    async fn write_frame(&self, msg: &Value) -> Result<(), String> {
        let body = serde_json::to_vec(msg).map_err(|e| e.to_string())?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(header.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        stdin.write_all(&body).await.map_err(|e| e.to_string())?;
        stdin.flush().await.map_err(|e| e.to_string())
    }
}

#[derive(Default)]
pub struct LspTool {
    servers: Mutex<HashMap<(PathBuf, String), Arc<LspServerClient>>>,
}

impl LspTool {
    async fn get_client(&self, root: &Path, ext: &str) -> Result<Arc<LspServerClient>, String> {
        let (bin, args): (&str, &[&str]) = match ext {
            "rs" => ("rust-analyzer", &[]),
            "ts" | "tsx" | "js" | "jsx" => ("typescript-language-server", &["--stdio"]),
            "py" => ("pyright-langserver", &["--stdio"]),
            "go" => ("gopls", &[]),
            "c" | "cpp" | "cc" | "h" | "hpp" => ("clangd", &[]),
            other => return Err(format!("No default LSP server configured for '.{other}'")),
        };

        let key = (root.to_path_buf(), bin.to_string());
        let mut guard = self.servers.lock().await;
        if let Some(existing) = guard.get(&key) {
            return Ok(Arc::clone(existing));
        }
        let client = LspServerClient::spawn(bin, args, root).await?;
        guard.insert(key, Arc::clone(&client));
        Ok(client)
    }
}

#[async_trait]
impl Tool for LspTool {
    fn id(&self) -> &'static str {
        "lsp"
    }

    fn description(&self) -> String {
        "Query Language Server Protocol operations (`goToDefinition`, `findReferences`, `hover`, `documentSymbol`, `workspaceSymbol`, `goToImplementation`).".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "operation": {
                    "type": "string",
                    "enum": ["goToDefinition", "findReferences", "hover", "documentSymbol", "workspaceSymbol", "goToImplementation"]
                },
                "filePath": { "type": "string" },
                "line": { "type": "integer", "minimum": 1 },
                "character": { "type": "integer", "minimum": 1 },
                "query": { "type": "string" }
            },
            "required": ["operation", "filePath", "line", "character"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: LspArgs =
            serde_json::from_value(args).map_err(|e| format!("Invalid lsp parameters: {e}"))?;
        let target = ctx.resolve_path(&params.file_path);
        let ext = target
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");

        let client = self.get_client(&ctx.worktree, ext).await?;
        let uri = format!("file://{}", target.display());
        if let Ok(text) = std::fs::read_to_string(&target) {
            let _ = client
                .notify(
                    "textDocument/didOpen",
                    json!({
                        "textDocument": {
                            "uri": uri,
                            "languageId": ext,
                            "version": 1,
                            "text": text,
                        }
                    }),
                )
                .await;
        }

        let pos = json!({
            "line": params.line.saturating_sub(1),
            "character": params.character.saturating_sub(1),
        });
        let result = match params.operation.as_str() {
            "goToDefinition" => {
                client
                    .request(
                        "textDocument/definition",
                        json!({ "textDocument": { "uri": uri }, "position": pos }),
                    )
                    .await?
            }
            "findReferences" => {
                client
                    .request(
                        "textDocument/references",
                        json!({
                            "textDocument": { "uri": uri },
                            "position": pos,
                            "context": { "includeDeclaration": true }
                        }),
                    )
                    .await?
            }
            "hover" => {
                client
                    .request(
                        "textDocument/hover",
                        json!({ "textDocument": { "uri": uri }, "position": pos }),
                    )
                    .await?
            }
            "documentSymbol" => {
                client
                    .request(
                        "textDocument/documentSymbol",
                        json!({ "textDocument": { "uri": uri } }),
                    )
                    .await?
            }
            "workspaceSymbol" => {
                client
                    .request(
                        "workspace/symbol",
                        json!({ "query": params.query.unwrap_or_default() }),
                    )
                    .await?
            }
            "goToImplementation" => {
                client
                    .request(
                        "textDocument/implementation",
                        json!({ "textDocument": { "uri": uri }, "position": pos }),
                    )
                    .await?
            }
            other => return Err(format!("Unsupported LSP operation '{other}'")),
        };

        Ok(ToolOutput {
            title: format!("lsp.{}", params.operation),
            output: serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string()),
            ..Default::default()
        })
    }
}
