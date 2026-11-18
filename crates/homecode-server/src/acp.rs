use std::sync::Arc;

use homecode_core::ir::Part;
use homecode_session::SessionEngine;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Direct in-process NDJSON stdio Agent Client Protocol (ACP) server.
/// Replaces the 4,870-LOC TypeScript `acp/` + `acp-next/` HTTP self-proxy loop.
pub async fn run_stdio(engine: Arc<SessionEngine>) -> Result<(), String> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut reader = BufReader::new(stdin);
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| format!("ACP stdin read error: {e}"))?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => continue,
        };

        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": 1,
                "agentInfo": { "name": "homecode-rust", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "loadSession": true }
            })),
            "session/new" => {
                match engine.create_session(None, None, None, None) {
                    Ok(s) => Ok(json!({ "sessionId": s.id })),
                    Err(e) => Err(e),
                }
            }
            "session/prompt" => {
                let sid = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let prompt_text = params
                    .get("prompt")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| item.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();

                match engine.prompt(sid, &prompt_text, None, None).await {
                    Ok(reply) => {
                        let text: String = reply
                            .parts
                            .iter()
                            .filter_map(|p| match p {
                                Part::Text { text, ignored, .. } if !*ignored => Some(text.as_str()),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        Ok(json!({
                            "stopReason": reply.finish_reason.unwrap_or_else(|| "end_turn".into()),
                            "text": text
                        }))
                    }
                    Err(e) => Err(e),
                }
            }
            "session/cancel" => {
                if let Some(sid) = params.get("sessionId").and_then(Value::as_str) {
                    engine.cancel(sid);
                }
                Ok(json!({}))
            }
            other => Err(format!("Unsupported ACP method: {other}")),
        };

        if let Some(req_id) = id {
            let response = match result {
                Ok(res) => json!({ "jsonrpc": "2.0", "id": req_id, "result": res }),
                Err(err) => json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": { "code": -32000, "message": err }
                }),
            };
            let out_line = format!("{response}\n");
            stdout
                .write_all(out_line.as_bytes())
                .await
                .map_err(|e| format!("ACP stdout error: {e}"))?;
            let _ = stdout.flush().await;
        }
    }

    Ok(())
}
