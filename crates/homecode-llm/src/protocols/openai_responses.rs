use std::collections::BTreeMap;

use eventsource_stream::Eventsource;
use futures::{SinkExt, StreamExt};
use homecode_core::ir::{Message, MessageRole, Part, ToolStateKind, Usage};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::types::{EventSender, LlmError, LlmEvent, LlmRequest, ToolChoice, ToolSpec};

#[derive(Debug, Default, Deserialize)]
struct ResponsesEvent {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    delta: Option<String>,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    item: Option<Value>,
    #[serde(default)]
    response: Option<Value>,
    #[serde(default)]
    error: Option<Value>,
}

pub async fn stream(http: &Client, req: &LlmRequest, tx: EventSender) -> Result<(), LlmError> {
    let body = build_body(req);

    if req.endpoint.use_websocket
        && let Ok(()) = stream_websocket(req, &body, tx.clone()).await
    {
        return Ok(());
    }

    stream_http(http, req, body, tx).await
}

async fn stream_http(
    http: &Client,
    req: &LlmRequest,
    mut body: Map<String, Value>,
    tx: EventSender,
) -> Result<(), LlmError> {
    body.insert("stream".into(), json!(true));
    let url = format!("{}/responses", req.endpoint.base_url.trim_end_matches('/'));
    let mut builder = http.post(&url).json(&Value::Object(body));
    if let Some(key) = &req.endpoint.api_key
        && !key.is_empty()
    {
        builder = builder.bearer_auth(key);
    }
    for (k, v) in &req.endpoint.headers {
        builder = builder.header(k, v);
    }

    let response = builder.send().await?;
    let status = response.status();
    if !status.is_success() {
        let body_text = response.text().await.unwrap_or_default();
        return Err(LlmError::Api {
            status: status.as_u16(),
            body: body_text,
        });
    }

    let mut sse = response.bytes_stream().eventsource();
    let mut state = StreamState::default();

    while let Some(frame) = sse.next().await {
        let ev = frame.map_err(|e| LlmError::Decode(format!("Responses SSE error: {e}")))?;
        let data = ev.data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if state.handle_raw_event(data, &tx).await? {
            break;
        }
    }

    state.finish(&tx).await;
    Ok(())
}

async fn stream_websocket(
    req: &LlmRequest,
    body: &Map<String, Value>,
    tx: EventSender,
) -> Result<(), LlmError> {
    let http_url = format!("{}/responses", req.endpoint.base_url.trim_end_matches('/'));
    let ws_url = http_url
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);

    let mut ws_req = ws_url
        .into_client_request()
        .map_err(|e| LlmError::WebSocket(e.to_string()))?;
    if let Some(key) = &req.endpoint.api_key
        && !key.is_empty()
    {
        ws_req.headers_mut().insert(
            "Authorization",
            format!("Bearer {key}")
                .parse()
                .map_err(|e| LlmError::WebSocket(format!("invalid auth header: {e}")))?,
        );
    }

    let (mut socket, _) = connect_async(ws_req)
        .await
        .map_err(|e| LlmError::WebSocket(e.to_string()))?;

    let mut create_msg = body.clone();
    create_msg.insert("type".into(), json!("response.create"));
    let payload = serde_json::to_string(&Value::Object(create_msg))
        .map_err(|e| LlmError::Decode(e.to_string()))?;
    socket
        .send(WsMessage::Text(payload.into()))
        .await
        .map_err(|e| LlmError::WebSocket(e.to_string()))?;

    let mut state = StreamState::default();
    while let Some(frame) = socket.next().await {
        let msg = frame.map_err(|e| LlmError::WebSocket(e.to_string()))?;
        match msg {
            WsMessage::Text(text) if state.handle_raw_event(&text, &tx).await? => break,
            WsMessage::Text(_) => {}
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
    state.finish(&tx).await;
    Ok(())
}

#[derive(Default)]
struct StreamState {
    in_reasoning: bool,
    pending_calls: BTreeMap<String, (String, String, String)>,
    finish_reason: Option<String>,
    usage: Usage,
}

impl StreamState {
    async fn handle_raw_event(&mut self, data: &str, tx: &EventSender) -> Result<bool, LlmError> {
        let ev: ResponsesEvent = serde_json::from_str(data)
            .map_err(|e| LlmError::Decode(format!("invalid Responses event: {e}")))?;

        match ev.kind.as_str() {
            "response.output_text.delta" => {
                if let Some(delta) = ev.delta
                    && !delta.is_empty()
                {
                    let _ = tx.send(LlmEvent::TextDelta(delta)).await;
                }
            }
            "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.reasoning_summary.delta" => {
                if !self.in_reasoning {
                    self.in_reasoning = true;
                    let _ = tx.send(LlmEvent::ReasoningStart).await;
                }
                if let Some(delta) = ev.delta
                    && !delta.is_empty()
                {
                    let _ = tx.send(LlmEvent::ReasoningDelta(delta)).await;
                }
            }
            "response.output_item.added" => {
                if let Some(item) = ev.item
                    && item.get("type").and_then(Value::as_str) == Some("function_call")
                {
                    let item_id = item
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let call_id = item
                        .get("call_id")
                        .and_then(Value::as_str)
                        .unwrap_or(&item_id)
                        .to_string();
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    self.pending_calls
                        .insert(item_id, (call_id, name, String::new()));
                }
            }
            "response.function_call_arguments.delta" => {
                if let (Some(item_id), Some(delta)) = (ev.item_id, ev.delta)
                    && let Some(entry) = self.pending_calls.get_mut(&item_id)
                {
                    entry.2.push_str(&delta);
                }
            }
            "response.output_item.done" => {
                if let Some(item) = ev.item {
                    match item.get("type").and_then(Value::as_str) {
                        Some("function_call") => {
                            let item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
                            let pending = self.pending_calls.remove(item_id);
                            let call_id = item
                                .get("call_id")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .or_else(|| pending.as_ref().map(|p| p.0.clone()))
                                .unwrap_or_else(|| {
                                    homecode_core::id::ascending(homecode_core::id::Prefix::Tool)
                                });
                            let name = item
                                .get("name")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .or_else(|| pending.as_ref().map(|p| p.1.clone()))
                                .unwrap_or_default();
                            let raw_args = item
                                .get("arguments")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .or_else(|| pending.map(|p| p.2))
                                .unwrap_or_else(|| "{}".to_string());
                            match serde_json::from_str::<Value>(&raw_args) {
                                Ok(arguments) => {
                                    self.finish_reason = Some("tool-calls".to_string());
                                    let _ = tx
                                        .send(LlmEvent::ToolCall {
                                            id: call_id,
                                            name,
                                            arguments,
                                            signature: None,
                                        })
                                        .await;
                                }
                                Err(_) => self.finish_reason = Some("length".to_string()),
                            }
                        }
                        Some("reasoning") => {
                            if self.in_reasoning {
                                self.in_reasoning = false;
                            }
                            let opaque_id =
                                item.get("id").and_then(Value::as_str).map(str::to_string);
                            let encrypted_content = item
                                .get("encrypted_content")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            let _ = tx
                                .send(LlmEvent::ReasoningEnd {
                                    opaque_id,
                                    encrypted_content,
                                })
                                .await;
                        }
                        _ => {}
                    }
                }
            }
            "response.completed" | "response.incomplete" => {
                if let Some(resp) = ev.response {
                    if let Some(u) = resp.get("usage") {
                        let input = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                        let cached = u
                            .pointer("/input_tokens_details/cached_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let output = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                        let reasoning = u
                            .pointer("/output_tokens_details/reasoning_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        self.usage.input = input.saturating_sub(cached);
                        self.usage.output = output;
                        self.usage.reasoning = reasoning;
                        self.usage.cache.read = cached;
                    }
                    let status = resp
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("completed");
                    self.finish_reason = Some(if status == "incomplete" {
                        "length".to_string()
                    } else {
                        self.finish_reason
                            .take()
                            .unwrap_or_else(|| "stop".to_string())
                    });
                }
                return Ok(true);
            }
            "response.failed" | "error" => {
                let msg = ev
                    .error
                    .or_else(|| ev.response.and_then(|r| r.get("error").cloned()))
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "OpenAI Responses request failed".into());
                let _ = tx.send(LlmEvent::Error(msg)).await;
                return Ok(true);
            }
            _ => {}
        }

        Ok(false)
    }

    async fn finish(self, tx: &EventSender) {
        if self.in_reasoning {
            let _ = tx
                .send(LlmEvent::ReasoningEnd {
                    opaque_id: None,
                    encrypted_content: None,
                })
                .await;
        }
        let reason = self.finish_reason.unwrap_or_else(|| "stop".to_string());
        let _ = tx
            .send(LlmEvent::StepFinish {
                reason,
                usage: self.usage,
            })
            .await;
        let _ = tx.send(LlmEvent::Done).await;
    }
}

fn build_body(req: &LlmRequest) -> Map<String, Value> {
    let mut body = Map::new();
    body.insert("model".into(), json!(req.endpoint.model_id));

    let instructions = req
        .system_blocks
        .iter()
        .filter(|s| !s.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n\n");
    if !instructions.is_empty() {
        body.insert("instructions".into(), json!(instructions));
    }

    let store = req.store.unwrap_or(false);
    body.insert("store".into(), json!(store));
    body.insert(
        "input".into(),
        Value::Array(lower_input(&req.messages, store)),
    );

    if !req.tools.is_empty() {
        body.insert("tools".into(), Value::Array(lower_tools(&req.tools)));
        let choice = match req.tool_choice {
            ToolChoice::Auto => "auto",
            ToolChoice::Required => "required",
            ToolChoice::None => "none",
        };
        body.insert("tool_choice".into(), json!(choice));
    }

    if let Some(temp) = req.temperature {
        body.insert("temperature".into(), json!(temp));
    }
    if let Some(top_p) = req.top_p {
        body.insert("top_p".into(), json!(top_p));
    }
    if let Some(max_tok) = req.max_output_tokens {
        body.insert("max_output_tokens".into(), json!(max_tok));
    }
    if let Some(effort) = &req.reasoning_effort {
        let wire = if effort == "off" {
            "none"
        } else {
            effort.as_str()
        };
        body.insert(
            "reasoning".into(),
            json!({ "effort": wire, "summary": "auto" }),
        );
    }
    if let Some(cache_key) = &req.prompt_cache_key {
        body.insert("prompt_cache_key".into(), json!(cache_key));
    }
    if !store {
        body.insert("include".into(), json!(["reasoning.encrypted_content"]));
    }

    body
}

fn lower_tools(tools: &[ToolSpec]) -> Vec<Value> {
    let mut sorted: Vec<&ToolSpec> = tools.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    sorted
        .into_iter()
        .map(|t| {
            json!({
                "type": "function",
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters,
            })
        })
        .collect()
}

fn lower_input(messages: &[Message], store: bool) -> Vec<Value> {
    let mut items = Vec::new();
    for msg in messages {
        match msg.role {
            MessageRole::User => {
                let mut content = Vec::new();
                for part in &msg.parts {
                    match part {
                        Part::Text { text, ignored, .. } if !*ignored => {
                            content.push(json!({ "type": "input_text", "text": text }));
                        }
                        Part::File { url, mime, .. } if mime.starts_with("image/") => {
                            content.push(json!({ "type": "input_image", "image_url": url }));
                        }
                        _ => {}
                    }
                }
                if !content.is_empty() {
                    items.push(json!({ "role": "user", "content": content }));
                }
            }
            MessageRole::Assistant => {
                let mut text_items = Vec::new();
                let mut tool_outputs = Vec::new();

                for part in &msg.parts {
                    match part {
                        Part::Reasoning {
                            text,
                            opaque_id,
                            encrypted_content,
                            ..
                        } => {
                            if !text_items.is_empty() {
                                items.push(json!({
                                    "role": "assistant",
                                    "content": std::mem::take(&mut text_items),
                                }));
                            }
                            if store {
                                if let Some(id) = opaque_id {
                                    items.push(json!({ "type": "item_reference", "id": id }));
                                }
                            } else if let (Some(id), Some(enc)) = (opaque_id, encrypted_content) {
                                let summary = if text.is_empty() {
                                    vec![]
                                } else {
                                    vec![json!({ "type": "summary_text", "text": text })]
                                };
                                items.push(json!({
                                    "type": "reasoning",
                                    "id": id,
                                    "summary": summary,
                                    "encrypted_content": enc
                                }));
                            }
                        }
                        Part::Text { text, ignored, .. } if !*ignored && !text.is_empty() => {
                            text_items.push(json!({ "type": "output_text", "text": text }));
                        }
                        Part::Tool {
                            call_id,
                            tool,
                            state,
                            ..
                        } => {
                            if !text_items.is_empty() {
                                items.push(json!({
                                    "role": "assistant",
                                    "content": std::mem::take(&mut text_items),
                                }));
                            }
                            let args_str = serde_json::to_string(&state.input)
                                .unwrap_or_else(|_| "{}".to_string());
                            items.push(json!({
                                "type": "function_call",
                                "call_id": call_id,
                                "name": tool,
                                "arguments": args_str,
                            }));
                            if matches!(
                                state.status,
                                ToolStateKind::Completed | ToolStateKind::Error
                            ) {
                                let output = state
                                    .output
                                    .as_deref()
                                    .or(state.error.as_deref())
                                    .unwrap_or("");
                                tool_outputs.push(json!({
                                    "type": "function_call_output",
                                    "call_id": call_id,
                                    "output": output,
                                }));
                            }
                        }
                        _ => {}
                    }
                }

                if !text_items.is_empty() {
                    items.push(json!({ "role": "assistant", "content": text_items }));
                }
                items.extend(tool_outputs);
            }
        }
    }
    items
}
