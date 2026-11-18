use std::sync::Arc;

use homecode_core::agent::parse_model_ref;
use homecode_core::bus::BusEvent;
use homecode_core::ir::{MessageRole, Part, ToolStateKind};
use homecode_core::permission::Reply;
use homecode_session::SessionEngine;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// Direct in-process NDJSON stdio Agent Client Protocol (ACP) server.
pub async fn run_stdio(engine: Arc<SessionEngine>) -> Result<(), String> {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_ndjson(engine, stdin, stdout).await
}

/// Generic NDJSON ACP loop reusable over stdio or in-memory duplex streams for testing.
pub async fn run_ndjson<R, W>(
    engine: Arc<SessionEngine>,
    mut reader: R,
    mut writer: W,
) -> Result<(), String>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let writer_task = tokio::spawn(async move {
        while let Some(line) = out_rx.recv().await {
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            let _ = writer.flush().await;
        }
    });

    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| format!("ACP read error: {e}"))?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let parse_err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {err}") }
                });
                let _ = out_tx.send(format!("{parse_err}\n"));
                continue;
            }
        };

        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        if method == "session/prompt" {
            let sid = params
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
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

            let mut bus_rx = engine.bus.subscribe();
            let sid_events = sid.clone();
            let tx_events = out_tx.clone();
            let engine_perms = Arc::clone(&engine);
            let event_pump = tokio::spawn(async move {
                loop {
                    match bus_rx.recv().await {
                        Ok(BusEvent::PartDelta {
                            session_id,
                            field,
                            delta,
                            ..
                        }) if session_id == sid_events && !delta.is_empty() => {
                            let kind = if field == "reasoning" {
                                "agent_thought_chunk"
                            } else {
                                "agent_message_chunk"
                            };
                            let notif = json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": sid_events,
                                    "update": {
                                        "sessionUpdate": kind,
                                        "content": { "type": "text", "text": delta }
                                    }
                                }
                            });
                            let _ = tx_events.send(format!("{notif}\n"));
                        }
                        Ok(BusEvent::PartUpdated { part }) => {
                            if let Part::Tool {
                                session_id,
                                call_id,
                                tool,
                                state,
                                ..
                            } = *part
                                && session_id == sid_events
                            {
                                let update_type = if state.status == ToolStateKind::Running {
                                    "tool_call"
                                } else {
                                    "tool_call_update"
                                };
                                let notif = json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": {
                                        "sessionId": sid_events,
                                        "update": {
                                            "sessionUpdate": update_type,
                                            "toolCallId": call_id,
                                            "title": state.title.unwrap_or(tool),
                                            "status": format!("{:?}", state.status).to_lowercase()
                                        }
                                    }
                                });
                                let _ = tx_events.send(format!("{notif}\n"));
                            }
                        }
                        Ok(BusEvent::PermissionAsked {
                            id: perm_id,
                            session_id,
                            permission,
                            patterns,
                            ..
                        }) if session_id == sid_events => {
                            // Notify client of pending permission via ACP notification and allow replying via `session/permission_reply` or auto-reject if unhandled.
                            let notif = json!({
                                "jsonrpc": "2.0",
                                "method": "session/request_permission",
                                "params": {
                                    "sessionId": sid_events,
                                    "permissionId": perm_id,
                                    "permission": permission,
                                    "patterns": patterns,
                                }
                            });
                            let _ = tx_events.send(format!("{notif}\n"));
                            let _ = &engine_perms;
                        }
                        Ok(BusEvent::SessionIdle { session_id }) if session_id == sid_events => {
                            break;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        _ => {}
                    }
                }
            });

            let engine_prompt = Arc::clone(&engine);
            let sid_prompt = sid.clone();
            let mut prompt_fut = std::pin::pin!(async move {
                engine_prompt
                    .prompt(&sid_prompt, &prompt_text, None, None)
                    .await
            });

            // Drive prompt concurrently so `session/cancel` or `session/permission_reply` on stdin won't deadlock.
            line.clear();
            let mut stdin_eof = false;
            let result = loop {
                tokio::select! {
                    res = &mut prompt_fut => {
                        break match res {
                            Ok(reply) => {
                                let text: String = reply
                                    .parts
                                    .iter()
                                    .filter_map(|p| match p {
                                        Part::Text { text, ignored, .. } if !*ignored => {
                                            Some(text.as_str())
                                        }
                                        _ => None,
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                Ok(json!({
                                    "stopReason": reply.finish_reason.unwrap_or_else(|| "end_turn".into()),
                                    "text": text,
                                    "usage": {
                                        "inputTokens": reply.tokens.input,
                                        "outputTokens": reply.tokens.output,
                                        "reasoningTokens": reply.tokens.reasoning,
                                    }
                                }))
                            }
                            Err(e) => Err(e),
                        };
                    }
                    read_res = reader.read_line(&mut line), if !stdin_eof => {
                        match read_res {
                            Ok(0) => {
                                stdin_eof = true;
                                engine.cancel(&sid);
                            }
                            Ok(_) => {
                                if let Ok(in_msg) = serde_json::from_str::<Value>(line.trim()) {
                                    let in_method = in_msg.get("method").and_then(Value::as_str).unwrap_or("");
                                    let in_params = in_msg.get("params").cloned().unwrap_or(Value::Null);
                                    if in_method == "session/cancel" {
                                        engine.cancel(&sid);
                                    } else if in_method == "session/permission_reply"
                                        && let (Some(pid), Some(reply_str)) = (
                                            in_params.get("permissionId").and_then(Value::as_str),
                                            in_params.get("reply").and_then(Value::as_str),
                                        )
                                    {
                                        let parsed = match reply_str {
                                            "once" => Reply::Once,
                                            "always" => Reply::Always,
                                            _ => Reply::Reject,
                                        };
                                        engine.reply_permission(pid, parsed, None);
                                    }
                                }
                                line.clear();
                            }
                            Err(_) => {
                                stdin_eof = true;
                                engine.cancel(&sid);
                            }
                        }
                    }
                }
            };
            let _ = tokio::time::timeout(std::time::Duration::from_millis(100), event_pump).await;
            send_rpc_response(&out_tx, id, result);
            continue;
        }

        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": 1,
                "agentInfo": { "name": "homecode-rust", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "loadSession": true },
                "agentCapabilities": {
                    "loadSession": true,
                    "promptCapabilities": { "embeddedContext": true },
                    "sessionCapabilities": { "list": {} }
                }
            })),
            "authenticate" => Ok(json!({})),
            "session/new" => match engine.create_session(None, None, None, None) {
                Ok(s) => Ok(json!({ "sessionId": s.id })),
                Err(e) => Err(e),
            },
            "session/load" => {
                let sid = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match engine.store.get_session(sid).map_err(|e| e.to_string()) {
                    Ok(Some(_s)) => {
                        let history = engine.get_or_load_messages(sid).unwrap_or_default();
                        for msg in history {
                            let update_kind = match msg.role {
                                MessageRole::User => "user_message_chunk",
                                MessageRole::Assistant => "agent_message_chunk",
                            };
                            for part in msg.parts {
                                if let Part::Text { text, ignored, .. } = part
                                    && !ignored
                                    && !text.is_empty()
                                {
                                    let notif = json!({
                                        "jsonrpc": "2.0",
                                        "method": "session/update",
                                        "params": {
                                            "sessionId": sid,
                                            "update": {
                                                "sessionUpdate": update_kind,
                                                "content": { "type": "text", "text": text }
                                            }
                                        }
                                    });
                                    let _ = out_tx.send(format!("{notif}\n"));
                                }
                            }
                        }
                        Ok(json!({ "sessionId": sid }))
                    }
                    Ok(None) => Err(format!("Session '{sid}' not found")),
                    Err(e) => Err(e),
                }
            }
            "session/list" => {
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(40) as usize;
                match engine.store.list_sessions(Some(&engine.project.id), limit) {
                    Ok(sessions) => Ok(json!({
                        "sessions": sessions.into_iter().map(|s| json!({
                            "sessionId": s.id,
                            "title": s.title,
                            "cwd": s.directory,
                        })).collect::<Vec<_>>()
                    })),
                    Err(e) => Err(e.to_string()),
                }
            }
            "session/set_model" => {
                let sid = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let model_id = params.get("modelId").and_then(Value::as_str).unwrap_or("");
                match engine.store.get_session(sid).map_err(|e| e.to_string()) {
                    Ok(Some(mut session)) => {
                        session.model = parse_model_ref(model_id);
                        engine
                            .store
                            .upsert_session(&session)
                            .map_err(|e| e.to_string())
                            .map(|_| json!({}))
                    }
                    Ok(None) => Err(format!("Session '{sid}' not found")),
                    Err(e) => Err(e),
                }
            }
            "session/set_mode" => {
                let sid = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mode_id = params
                    .get("modeId")
                    .and_then(Value::as_str)
                    .unwrap_or("build");
                match engine.store.get_session(sid).map_err(|e| e.to_string()) {
                    Ok(Some(mut session)) => {
                        session.agent = Some(mode_id.to_string());
                        engine
                            .store
                            .upsert_session(&session)
                            .map_err(|e| e.to_string())
                            .map(|_| json!({}))
                    }
                    Ok(None) => Err(format!("Session '{sid}' not found")),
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

        send_rpc_response(&out_tx, id, result);
    }

    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}

fn send_rpc_response(
    tx: &mpsc::UnboundedSender<String>,
    id: Option<Value>,
    result: Result<Value, String>,
) {
    let Some(req_id) = id else {
        return;
    };
    let response = match result {
        Ok(res) => json!({ "jsonrpc": "2.0", "id": req_id, "result": res }),
        Err(err) => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": { "code": -32000, "message": err }
        }),
    };
    let _ = tx.send(format!("{response}\n"));
}
