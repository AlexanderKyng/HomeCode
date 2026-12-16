use std::collections::BTreeMap;

use eventsource_stream::Eventsource;
use futures::StreamExt;
use homecode_core::ir::{Message, MessageRole, Part, ToolStateKind, Usage};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::types::{EventSender, LlmError, LlmEvent, LlmRequest, ToolChoice, ToolSpec};

#[derive(Debug, Default, Deserialize)]
struct AnthropicEvent {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    index: usize,
    #[serde(default)]
    content_block: Option<Value>,
    #[serde(default)]
    delta: Option<Value>,
    #[serde(default)]
    message: Option<Value>,
    #[serde(default)]
    usage: Option<Value>,
    #[serde(default)]
    error: Option<Value>,
}

pub async fn stream(http: &Client, req: &LlmRequest, tx: EventSender) -> Result<(), LlmError> {
    let ep = &req.endpoint;
    let api_key = ep
        .api_key
        .as_deref()
        .filter(|k| !k.is_empty())
        .ok_or_else(|| LlmError::Config("Anthropic API key is missing".into()))?;

    let mut body = Map::new();
    body.insert("model".into(), json!(ep.model_id));
    body.insert("stream".into(), json!(true));
    body.insert(
        "max_tokens".into(),
        json!(req.max_output_tokens.unwrap_or(8192)),
    );

    let system_blocks = lower_system(&req.system_blocks);
    if !system_blocks.is_empty() {
        body.insert("system".into(), Value::Array(system_blocks));
    }

    body.insert(
        "messages".into(),
        Value::Array(lower_messages(&req.messages)),
    );

    if !req.tools.is_empty() {
        body.insert("tools".into(), Value::Array(lower_tools(&req.tools)));
        let choice = match req.tool_choice {
            ToolChoice::Auto => json!({ "type": "auto" }),
            ToolChoice::Required => json!({ "type": "any" }),
            ToolChoice::None => json!({ "type": "none" }),
        };
        body.insert("tool_choice".into(), choice);
    }

    if let Some(temp) = req.temperature {
        body.insert("temperature".into(), json!(temp));
    }
    if let Some(top_p) = req.top_p {
        body.insert("top_p".into(), json!(top_p));
    }

    let url = format!("{}/messages", ep.base_url.trim_end_matches('/'));
    let mut builder = http
        .post(&url)
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .json(&Value::Object(body));

    for (k, v) in &ep.headers {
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
    let mut blocks: BTreeMap<usize, BlockKind> = BTreeMap::new();
    let mut usage = Usage::default();
    let mut finish_reason = String::from("stop");

    while let Some(frame) = sse.next().await {
        let ev = frame.map_err(|e| LlmError::Decode(format!("Anthropic SSE error: {e}")))?;
        let data = ev.data.trim();
        if data.is_empty() {
            continue;
        }
        let parsed: AnthropicEvent = serde_json::from_str(data)
            .map_err(|e| LlmError::Decode(format!("invalid Anthropic event: {e}")))?;

        match parsed.kind.as_str() {
            "message_start" => {
                if let Some(u) = parsed.message.as_ref().and_then(|m| m.get("usage")) {
                    apply_usage(&mut usage, u);
                }
            }
            "content_block_start" => {
                if let Some(cb) = parsed.content_block {
                    match cb.get("type").and_then(Value::as_str) {
                        Some("thinking") => {
                            blocks.insert(parsed.index, BlockKind::Thinking);
                            let _ = tx.send(LlmEvent::ReasoningStart).await;
                        }
                        Some("tool_use") => {
                            let id = cb
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let name = cb
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            blocks.insert(
                                parsed.index,
                                BlockKind::ToolUse {
                                    id,
                                    name,
                                    json_buf: String::new(),
                                },
                            );
                        }
                        _ => {
                            blocks.insert(parsed.index, BlockKind::Text);
                        }
                    }
                }
            }
            "content_block_delta" => {
                if let Some(delta) = parsed.delta {
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => {
                            if let Some(t) = delta.get("text").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                let _ = tx.send(LlmEvent::TextDelta(t.to_string())).await;
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(t) = delta.get("thinking").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                let _ = tx.send(LlmEvent::ReasoningDelta(t.to_string())).await;
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(part) = delta.get("partial_json").and_then(Value::as_str)
                                && let Some(BlockKind::ToolUse { json_buf, .. }) =
                                    blocks.get_mut(&parsed.index)
                            {
                                json_buf.push_str(part);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "content_block_stop" => {
                if let Some(block) = blocks.remove(&parsed.index) {
                    match block {
                        BlockKind::Thinking => {
                            let _ = tx
                                .send(LlmEvent::ReasoningEnd {
                                    opaque_id: None,
                                    encrypted_content: None,
                                })
                                .await;
                        }
                        BlockKind::ToolUse { id, name, json_buf } => {
                            let arguments = if json_buf.trim().is_empty() {
                                json!({})
                            } else {
                                serde_json::from_str::<Value>(&json_buf)
                                    .unwrap_or(Value::String(json_buf))
                            };
                            finish_reason = "tool-calls".to_string();
                            let _ = tx
                                .send(LlmEvent::ToolCall {
                                    id,
                                    name,
                                    arguments,
                                    signature: None,
                                })
                                .await;
                        }
                        BlockKind::Text => {}
                    }
                }
            }
            "message_delta" => {
                if let Some(u) = parsed.usage.as_ref() {
                    apply_usage(&mut usage, u);
                }
                if let Some(stop) = parsed
                    .delta
                    .as_ref()
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    finish_reason = match stop {
                        "tool_use" => "tool-calls".to_string(),
                        "max_tokens" => "length".to_string(),
                        _ => "stop".to_string(),
                    };
                }
            }
            "message_stop" => break,
            "error" => {
                let msg = parsed
                    .error
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "Anthropic stream error".into());
                let _ = tx.send(LlmEvent::Error(msg)).await;
                break;
            }
            _ => {}
        }
    }

    let _ = tx
        .send(LlmEvent::StepFinish {
            reason: finish_reason,
            usage,
        })
        .await;
    let _ = tx.send(LlmEvent::Done).await;
    Ok(())
}

enum BlockKind {
    Text,
    Thinking,
    ToolUse {
        id: String,
        name: String,
        json_buf: String,
    },
}

fn apply_usage(usage: &mut Usage, u: &Value) {
    if let Some(v) = u.get("input_tokens").and_then(Value::as_u64) {
        usage.input = v;
    }
    if let Some(v) = u.get("output_tokens").and_then(Value::as_u64) {
        usage.output = v;
    }
    if let Some(v) = u.get("cache_read_input_tokens").and_then(Value::as_u64) {
        usage.cache.read = v;
    }
    if let Some(v) = u.get("cache_creation_input_tokens").and_then(Value::as_u64) {
        usage.cache.write = v;
    }
}

fn lower_system(blocks: &[String]) -> Vec<Value> {
    let non_empty: Vec<&String> = blocks.iter().filter(|b| !b.trim().is_empty()).collect();
    let last_idx = non_empty.len().saturating_sub(1);
    non_empty
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            if i == last_idx {
                json!({
                    "type": "text",
                    "text": text,
                    "cache_control": { "type": "ephemeral" }
                })
            } else {
                json!({ "type": "text", "text": text })
            }
        })
        .collect()
}

fn lower_tools(tools: &[ToolSpec]) -> Vec<Value> {
    let mut sorted: Vec<&ToolSpec> = tools.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    let last_idx = sorted.len().saturating_sub(1);
    sorted
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let mut obj = Map::new();
            obj.insert("name".into(), json!(t.name));
            obj.insert("description".into(), json!(t.description));
            obj.insert("input_schema".into(), t.parameters.clone());
            if i == last_idx {
                obj.insert("cache_control".into(), json!({ "type": "ephemeral" }));
            }
            Value::Object(obj)
        })
        .collect()
}

fn lower_messages(messages: &[Message]) -> Vec<Value> {
    let mut out = Vec::new();
    let last_user_idx = messages.iter().rposition(|m| m.role == MessageRole::User);

    for (idx, msg) in messages.iter().enumerate() {
        match msg.role {
            MessageRole::User => {
                let mut content = Vec::new();
                for part in &msg.parts {
                    if let Part::Text { text, ignored, .. } = part
                        && !*ignored
                        && !text.is_empty()
                    {
                        content.push(json!({ "type": "text", "text": text }));
                    }
                }
                if idx == last_user_idx.unwrap_or(usize::MAX)
                    && let Some(last) = content.last_mut()
                    && let Some(obj) = last.as_object_mut()
                {
                    obj.insert("cache_control".into(), json!({ "type": "ephemeral" }));
                }
                if !content.is_empty() {
                    out.push(json!({ "role": "user", "content": content }));
                }
            }
            MessageRole::Assistant => {
                let mut assistant_blocks = Vec::new();
                let mut tool_results = Vec::new();

                for part in &msg.parts {
                    match part {
                        Part::Reasoning { text, .. } if !text.is_empty() => {
                            assistant_blocks.push(json!({ "type": "thinking", "thinking": text }));
                        }
                        Part::Text { text, ignored, .. } if !*ignored && !text.is_empty() => {
                            assistant_blocks.push(json!({ "type": "text", "text": text }));
                        }
                        Part::Tool {
                            call_id,
                            tool,
                            state,
                            ..
                        } => {
                            assistant_blocks.push(json!({
                                "type": "tool_use",
                                "id": call_id,
                                "name": tool,
                                "input": state.input,
                            }));
                            if matches!(
                                state.status,
                                ToolStateKind::Completed | ToolStateKind::Error
                            ) {
                                let content = state
                                    .output
                                    .as_deref()
                                    .or(state.error.as_deref())
                                    .unwrap_or("");
                                tool_results.push(json!({
                                    "type": "tool_result",
                                    "tool_use_id": call_id,
                                    "content": content,
                                    "is_error": state.status == ToolStateKind::Error,
                                }));
                            }
                        }
                        _ => {}
                    }
                }

                if !assistant_blocks.is_empty() {
                    out.push(json!({ "role": "assistant", "content": assistant_blocks }));
                }
                if !tool_results.is_empty() {
                    out.push(json!({ "role": "user", "content": tool_results }));
                }
            }
        }
    }
    out
}
