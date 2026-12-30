use std::collections::BTreeMap;

use eventsource_stream::Eventsource;
use futures::StreamExt;
use homecode_core::ir::{Message, MessageRole, Part, ToolStateKind, Usage};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::atem::{self, AtemStreamParser};
use crate::llama_server::{SlotManager, hash_json_item};
use crate::types::{EventSender, LlmError, LlmEvent, LlmRequest, ToolChoice, ToolSpec};

#[derive(Debug, Deserialize)]
struct ChatChunk {
    #[serde(default)]
    choices: Vec<ChatChoice>,
    #[serde(default)]
    usage: Option<ChatUsage>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    #[serde(default)]
    delta: ChatDelta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ChatDelta {
    #[serde(default)]
    content: Option<ChatContent>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ChatToolCallDelta>,
}

/// Mistral types `content` as `str | list[ContentChunk]` and may switch between
/// the two arms mid-stream. Missing and null decode as `None`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ChatContent {
    Text(String),
    Chunks(Vec<ContentChunk>),
}

#[derive(Debug, Deserialize)]
struct ContentChunk {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thinking: Option<ThinkingValue>,
    #[serde(default)]
    signature: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ThinkingValue {
    Text(String),
    Items(Vec<ThinkingItem>),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ThinkingItem {
    Text(String),
    Object { text: Option<String> },
}

fn chunk_text(chunk: &ContentChunk) -> Option<&str> {
    chunk.text.as_deref().filter(|t| !t.is_empty())
}

fn chunk_reasoning(chunk: &ContentChunk) -> Option<String> {
    if chunk.kind.as_deref() != Some("thinking") {
        return None;
    }
    let text = match chunk.thinking.as_ref()? {
        ThinkingValue::Text(text) => text.clone(),
        ThinkingValue::Items(items) => items
            .iter()
            .filter_map(|item| match item {
                ThinkingItem::Text(text) => Some(text.as_str()),
                ThinkingItem::Object { text } => text.as_deref(),
            })
            .collect::<String>(),
    };
    (!text.is_empty()).then_some(text)
}

#[derive(Debug, Deserialize)]
struct ChatToolCallDelta {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<ChatFunctionDelta>,
}

#[derive(Debug, Deserialize)]
struct ChatFunctionDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct ChatUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    prompt_tokens_details: Option<PromptTokensDetails>,
    #[serde(default)]
    completion_tokens_details: Option<CompletionTokensDetails>,
}

#[derive(Debug, Deserialize)]
struct PromptTokensDetails {
    #[serde(default)]
    cached_tokens: u64,
}

#[derive(Debug, Deserialize)]
struct CompletionTokensDetails {
    #[serde(default)]
    reasoning_tokens: u64,
}

/// Materialize buffered tool-call deltas into events. Malformed calls are
/// never dropped (P0-3): dropping corrupts the dialogue invisibly and teaches
/// the model to abandon calls. A call without a name surfaces as an "unknown
/// tool" error in the engine; invalid JSON arguments are preserved verbatim as
/// a string so the tool layer rejects them with a visible `role:"tool"` error
/// the model can fix on the next turn.
fn finalize_pending_tools(
    pending_tools: BTreeMap<usize, (String, String, String)>,
    complete_tool_turn: bool,
) -> Vec<LlmEvent> {
    let mut events = Vec::new();
    if !complete_tool_turn {
        return events;
    }
    for (_, (id, name, args_raw)) in pending_tools {
        let call_id = if id.is_empty() {
            homecode_core::id::ascending(homecode_core::id::Prefix::Tool)
        } else {
            id
        };
        let arguments = match serde_json::from_str::<Value>(&args_raw) {
            Ok(arguments) => arguments,
            Err(_) => Value::String(args_raw),
        };
        events.push(LlmEvent::ToolCall {
            id: call_id,
            name,
            arguments,
            signature: None,
        });
    }
    events
}

pub async fn stream(
    http: &Client,
    slots: &SlotManager,
    req: &LlmRequest,
    tx: EventSender,
) -> Result<(), LlmError> {
    let ep = &req.endpoint;
    let use_atem = atem::is_atem_model(&ep.provider_id, &ep.model_id, &ep.tool_format);

    let _slot_guard = if req.slot_id.is_none()
        && let Some(llama) = &ep.llama_server
    {
        let key = format!("{}:{}", ep.provider_id, ep.base_url);
        Some(
            slots
                .acquire(&key, &req.session_id, llama.slots, req.is_subagent)
                .await?,
        )
    } else {
        None
    };
    let effective_slot_id = req
        .slot_id
        .or_else(|| _slot_guard.as_ref().map(|g| g.slot_id));

    let mut system_blocks = req.system_blocks.clone();
    if use_atem && !req.tools.is_empty() {
        system_blocks.push(atem::render_system_prompt(
            &req.tools,
            req.reasoning_effort.as_deref(),
        ));
    }

    let lower_opts = LowerOptions {
        use_atem,
        replay_reasoning: ep.replay_reasoning,
        structured_reasoning_replay: ep.structured_reasoning_replay,
        supports_images: ep.supports_images,
        max_images: ep.max_images,
    };
    let wire_messages = lower_messages_with_options(&system_blocks, &req.messages, &lower_opts);

    if let Some(llama) = &ep.llama_server
        && llama.strict_cache
    {
        let mut hashes = Vec::with_capacity(wire_messages.len() + 1);
        if !use_atem && !req.tools.is_empty() {
            let tools_bytes = serde_json::to_vec(&lower_tools(&req.tools))
                .map_err(|e| LlmError::Decode(e.to_string()))?;
            hashes.push(hash_json_item(&tools_bytes));
        }
        for msg in &wire_messages {
            let bytes = serde_json::to_vec(msg).map_err(|e| LlmError::Decode(e.to_string()))?;
            hashes.push(hash_json_item(&bytes));
        }
        slots.check_prefix_stability(&req.session_id, &hashes)?;
    }

    let mut body = Map::new();
    body.insert("model".into(), Value::String(ep.model_id.clone()));
    body.insert("messages".into(), Value::Array(wire_messages));
    body.insert("stream".into(), Value::Bool(true));
    body.insert("stream_options".into(), json!({ "include_usage": true }));

    if !use_atem && !req.tools.is_empty() {
        body.insert("tools".into(), Value::Array(lower_tools(&req.tools)));
        let choice = match req.tool_choice {
            ToolChoice::Auto => "auto",
            ToolChoice::Required => "required",
            ToolChoice::None => "none",
        };
        body.insert("tool_choice".into(), Value::String(choice.into()));
    }

    if !ep.picks_own_sampling {
        if let Some(temp) = req.temperature {
            body.insert("temperature".into(), json!(temp));
        }
        if let Some(top_p) = req.top_p {
            body.insert("top_p".into(), json!(top_p));
        }
    }
    if let Some(max_tok) = req.max_output_tokens {
        body.insert("max_tokens".into(), json!(max_tok));
    }
    if let Some(effort) = &req.reasoning_effort {
        let wire = if effort == "off" {
            "none"
        } else {
            effort.as_str()
        };
        body.insert("reasoning_effort".into(), json!(wire));
    }
    if let Some(cache_key) = &req.prompt_cache_key
        && ep.provider_id == "openrouter"
    {
        body.insert("prompt_cache_key".into(), json!(cache_key));
    }

    if let (Some(llama), Some(slot_id)) = (&ep.llama_server, effective_slot_id) {
        if llama.cache_prompt {
            body.insert("cache_prompt".into(), json!(true));
        }
        body.insert("id_slot".into(), json!(slot_id));
    }

    let url = format!("{}/chat/completions", ep.base_url.trim_end_matches('/'));
    let mut builder = http.post(&url).json(&Value::Object(body));
    if let Some(key) = &ep.api_key
        && !key.is_empty()
        && key != "none"
    {
        builder = builder.bearer_auth(key);
    }
    if ep.provider_id == "openrouter" {
        builder = builder
            .header("HTTP-Referer", "https://github.com/AlexanderKyng/homecode")
            .header("X-Title", "HomeCode");
    }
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
    let mut atem_parser = use_atem.then(AtemStreamParser::new);
    let mut pending_tools: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
    let mut in_reasoning = false;
    let mut saw_tool_call = false;
    let mut saw_finish_reason = false;
    let mut finish_reason = String::from("stop");
    let mut usage = Usage::default();

    while let Some(frame) = sse.next().await {
        let ev = match frame {
            Ok(ev) => ev,
            Err(e) => return Err(LlmError::Decode(format!("SSE stream error: {e}"))),
        };
        let data = ev.data.trim();
        if data.is_empty() {
            continue;
        }
        if data == "[DONE]" {
            break;
        }

        let chunk: ChatChunk = serde_json::from_str(data)
            .map_err(|e| LlmError::Decode(format!("invalid chat chunk: {e} ({data})")))?;

        if let Some(u) = chunk.usage {
            let cached = u
                .prompt_tokens_details
                .map(|d| d.cached_tokens)
                .unwrap_or(0);
            let reasoning = u
                .completion_tokens_details
                .map(|d| d.reasoning_tokens)
                .unwrap_or(0);
            usage.input = u.prompt_tokens.saturating_sub(cached);
            usage.output = u.completion_tokens;
            usage.reasoning = reasoning;
            usage.cache.read = cached;
        }

        for choice in chunk.choices {
            if let Some(reason) = choice.finish_reason {
                saw_finish_reason = true;
                finish_reason = match reason.as_str() {
                    "max_tokens" => "length".to_string(),
                    "function_call" => "tool_calls".to_string(),
                    _ => reason,
                };
            }

            let reasoning_piece = choice
                .delta
                .reasoning_content
                .or(choice.delta.reasoning)
                .or(choice.delta.thinking);
            if let Some(r) = reasoning_piece
                && !r.is_empty()
            {
                if !in_reasoning {
                    in_reasoning = true;
                    let _ = tx.send(LlmEvent::ReasoningStart).await;
                }
                let _ = tx.send(LlmEvent::ReasoningDelta(r)).await;
            }

            if let Some(content) = choice.delta.content {
                let mut visible = Vec::new();
                let mut reasoning = Vec::new();
                match content {
                    ChatContent::Text(text) => {
                        if !text.is_empty() {
                            visible.push(text);
                        }
                    }
                    ChatContent::Chunks(chunks) => {
                        for chunk in chunks {
                            if let Some(r) = chunk_reasoning(&chunk) {
                                reasoning.push(r);
                            } else if let Some(t) = chunk_text(&chunk).map(str::to_string) {
                                visible.push(t);
                            } else if chunk.kind.as_deref() == Some("thinking")
                                && let Some(sig) = chunk.signature.clone()
                                && !in_reasoning
                            {
                                let _ = tx.send(LlmEvent::ReasoningStart).await;
                                let _ = tx
                                    .send(LlmEvent::ReasoningEnd {
                                        opaque_id: Some(sig),
                                        encrypted_content: None,
                                    })
                                    .await;
                            }
                        }
                    }
                }
                // Reasoning chunks precede visible text in one arm; close it
                // before emitting the visible token(s).
                if !reasoning.is_empty() {
                    if !in_reasoning {
                        in_reasoning = true;
                        let _ = tx.send(LlmEvent::ReasoningStart).await;
                    }
                    for r in reasoning {
                        let _ = tx.send(LlmEvent::ReasoningDelta(r)).await;
                    }
                }
                if !visible.is_empty() {
                    if in_reasoning {
                        in_reasoning = false;
                        let _ = tx
                            .send(LlmEvent::ReasoningEnd {
                                opaque_id: None,
                                encrypted_content: None,
                            })
                            .await;
                    }
                    for text in visible {
                        if text.is_empty() {
                            continue;
                        }
                        if let Some(parser) = atem_parser.as_mut() {
                            for parsed in parser.push(&text) {
                                if matches!(parsed, LlmEvent::ToolCall { .. }) {
                                    saw_tool_call = true;
                                    finish_reason = "tool-calls".to_string();
                                }
                                let _ = tx.send(parsed).await;
                            }
                        } else {
                            let _ = tx.send(LlmEvent::TextDelta(text)).await;
                        }
                    }
                }
            }

            for tc in choice.delta.tool_calls {
                let entry = pending_tools.entry(tc.index).or_default();
                if let Some(id) = tc.id
                    && !id.is_empty()
                {
                    entry.0 = id;
                }
                if let Some(func) = tc.function {
                    if let Some(name) = func.name {
                        entry.1.push_str(&name);
                    }
                    if let Some(args) = func.arguments {
                        match args {
                            Value::String(s) => entry.2.push_str(&s),
                            other => {
                                if let Ok(s) = serde_json::to_string(&other) {
                                    entry.2.push_str(&s);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if in_reasoning {
        let _ = tx
            .send(LlmEvent::ReasoningEnd {
                opaque_id: None,
                encrypted_content: None,
            })
            .await;
    }

    if let Some(parser) = atem_parser.as_mut() {
        for parsed in parser.finish() {
            if matches!(parsed, LlmEvent::ToolCall { .. }) {
                saw_tool_call = true;
                finish_reason = "tool-calls".to_string();
            }
            let _ = tx.send(parsed).await;
        }
    }

    let has_pending_tools = !pending_tools.is_empty();
    let complete_tool_turn = finish_reason == "tool_calls"
        || saw_tool_call
        || (saw_finish_reason && has_pending_tools && finish_reason != "error");
    if has_pending_tools && !complete_tool_turn && !saw_finish_reason {
        // The body closed before the finish reason: a partial tool-call stream
        // must fail visibly instead of silently ending the turn.
        let _ = tx
            .send(LlmEvent::Error(
                "stream ended before tool-call arguments completed (no finish_reason)".into(),
            ))
            .await;
        finish_reason = "error".to_string();
    } else if has_pending_tools && finish_reason == "length" && !saw_finish_reason {
        finish_reason = "length".to_string();
    }
    for event in finalize_pending_tools(pending_tools, complete_tool_turn) {
        if matches!(event, LlmEvent::ToolCall { .. }) {
            saw_tool_call = true;
            if finish_reason != "length" {
                finish_reason = "tool-calls".to_string();
            }
        }
        let _ = tx.send(event).await;
    }

    if finish_reason != "length" && (saw_tool_call || finish_reason == "tool_calls") {
        finish_reason = "tool-calls".to_string();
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

fn lower_tools(tools: &[ToolSpec]) -> Vec<Value> {
    let mut sorted: Vec<&ToolSpec> = tools.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    sorted
        .into_iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                }
            })
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
pub struct LowerOptions {
    pub use_atem: bool,
    pub replay_reasoning: bool,
    pub structured_reasoning_replay: bool,
    pub supports_images: bool,
    pub max_images: Option<u32>,
}

impl Default for LowerOptions {
    fn default() -> Self {
        Self {
            use_atem: false,
            replay_reasoning: true,
            structured_reasoning_replay: false,
            supports_images: false,
            max_images: None,
        }
    }
}

pub fn lower_messages(
    system_blocks: &[String],
    messages: &[Message],
    use_atem: bool,
) -> Vec<Value> {
    lower_messages_with_options(
        system_blocks,
        messages,
        &LowerOptions {
            use_atem,
            ..Default::default()
        },
    )
}

pub fn lower_messages_with_options(
    system_blocks: &[String],
    messages: &[Message],
    opts: &LowerOptions,
) -> Vec<Value> {
    let use_atem = opts.use_atem;
    let mut out = Vec::new();
    let combined_system = system_blocks
        .iter()
        .filter(|s| !s.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n\n");
    if !combined_system.is_empty() {
        out.push(json!({ "role": "system", "content": combined_system }));
    }

    for msg in messages {
        match msg.role {
            MessageRole::User => {
                let text = msg
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::Text { text, ignored, .. } if !*ignored => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.is_empty() {
                    out.push(json!({ "role": "user", "content": text }));
                }
            }
            MessageRole::Assistant => {
                let mut text_buf = String::new();
                let mut reasoning_buf = String::new();
                let mut tool_calls = Vec::new();
                let mut atem_calls = Vec::new();
                let mut tool_results: Vec<(String, String, String, Vec<Value>)> = Vec::new();

                for part in &msg.parts {
                    match part {
                        Part::Text { text, ignored, .. } if !*ignored => {
                            text_buf.push_str(text);
                        }
                        Part::Reasoning { text, .. } => {
                            reasoning_buf.push_str(text);
                        }
                        Part::Tool {
                            call_id,
                            tool,
                            state,
                            ..
                        } => {
                            if use_atem {
                                atem_calls.push((tool.clone(), state.input.clone()));
                            } else {
                                let args_str = match &state.input {
                                    Value::String(raw) => raw.clone(),
                                    other => serde_json::to_string(other)
                                        .unwrap_or_else(|_| "{}".to_string()),
                                };
                                tool_calls.push(json!({
                                    "id": call_id,
                                    "type": "function",
                                    "function": { "name": tool, "arguments": args_str }
                                }));
                            }
                            if matches!(
                                state.status,
                                ToolStateKind::Completed | ToolStateKind::Error
                            ) {
                                let content = state
                                    .output
                                    .as_deref()
                                    .or(state.error.as_deref())
                                    .unwrap_or("");
                                let attachments = state
                                    .metadata
                                    .get("attachments")
                                    .and_then(Value::as_array)
                                    .cloned()
                                    .unwrap_or_default();
                                tool_results.push((
                                    call_id.clone(),
                                    tool.clone(),
                                    content.to_string(),
                                    attachments,
                                ));
                            }
                        }
                        _ => {}
                    }
                }

                if use_atem {
                    let mut raw_assistant = String::new();
                    if !reasoning_buf.is_empty() {
                        raw_assistant.push_str(&format!(
                            "<|start|>assistant to=self<|message|>{reasoning_buf}<|eom|>"
                        ));
                    }
                    if !text_buf.is_empty() {
                        raw_assistant.push_str(&format!(
                            "<|start|>assistant to=user<|message|>{text_buf}<|eot|>"
                        ));
                    }
                    if !atem_calls.is_empty() {
                        raw_assistant.push_str(&atem::serialize_tool_calls(&atem_calls));
                    }
                    if !raw_assistant.is_empty() {
                        out.push(json!({ "role": "assistant", "content": raw_assistant }));
                    }
                    for (_, name, content, _) in tool_results {
                        out.push(json!({
                            "role": "user",
                            "content": atem::serialize_tool_observation(&name, &content)
                        }));
                    }
                } else {
                    let mut assistant_obj = Map::new();
                    assistant_obj.insert("role".into(), json!("assistant"));
                    let replay = opts.replay_reasoning && !reasoning_buf.is_empty();
                    if replay && opts.structured_reasoning_replay {
                        let mut chunks = vec![json!({
                            "type": "thinking",
                            "thinking": [{ "type": "text", "text": reasoning_buf }]
                        })];
                        if !text_buf.is_empty() {
                            chunks.push(json!({ "type": "text", "text": text_buf }));
                        }
                        assistant_obj.insert("content".into(), Value::Array(chunks));
                    } else {
                        assistant_obj.insert(
                            "content".into(),
                            if text_buf.is_empty() {
                                Value::Null
                            } else {
                                Value::String(text_buf)
                            },
                        );
                        if replay {
                            assistant_obj.insert("reasoning_content".into(), json!(reasoning_buf));
                        }
                    }
                    if !tool_calls.is_empty() {
                        assistant_obj.insert("tool_calls".into(), Value::Array(tool_calls));
                    }
                    out.push(Value::Object(assistant_obj));

                    for (call_id, _, content, attachments) in tool_results {
                        let content_value = if attachments.is_empty() {
                            Value::String(content)
                        } else if opts.supports_images {
                            let mut parts = vec![json!({ "type": "text", "text": content })];
                            for attachment in &attachments {
                                let mime =
                                    attachment.get("mime").and_then(Value::as_str).unwrap_or("");
                                let url =
                                    attachment.get("url").and_then(Value::as_str).unwrap_or("");
                                if mime.starts_with("image/") && !url.is_empty() {
                                    parts.push(json!({
                                        "type": "image_url",
                                        "image_url": { "url": url }
                                    }));
                                } else if !mime.is_empty() {
                                    parts.push(json!({
                                        "type": "text",
                                        "text": format!("[attachment {mime}]")
                                    }));
                                }
                            }
                            Value::Array(parts)
                        } else {
                            let mut text = content;
                            for attachment in &attachments {
                                let mime =
                                    attachment.get("mime").and_then(Value::as_str).unwrap_or("");
                                if !mime.is_empty() {
                                    text.push_str(&format!(
                                        "\n[Image removed: model does not accept {mime} input]"
                                    ));
                                }
                            }
                            Value::String(text)
                        };
                        out.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": content_value,
                        }));
                    }
                }
            }
        }
    }

    if opts.max_images.is_some() || !opts.supports_images {
        limit_images(&mut out, opts.supports_images, opts.max_images);
    }
    out
}

/// Keep only the newest `max_images` image blocks; older ones become explicit
/// placeholders. Text-only models never receive image data at all.
fn limit_images(messages: &mut [Value], supports_images: bool, max_images: Option<u32>) {
    let keep = if supports_images {
        max_images.map(|n| n as usize)
    } else {
        Some(0)
    };
    let Some(keep) = keep else {
        return;
    };
    let mut positions = Vec::new();
    for (mi, msg) in messages.iter().enumerate() {
        if let Some(parts) = msg.get("content").and_then(Value::as_array) {
            for (pi, part) in parts.iter().enumerate() {
                if part.get("type").and_then(Value::as_str) == Some("image_url") {
                    positions.push((mi, pi));
                }
            }
        }
    }
    let remove = positions.len().saturating_sub(keep);
    let message = if supports_images {
        format!("[Image removed: only the {keep} most recent images are sent]")
    } else {
        "[Image removed: model only accepts text input]".to_string()
    };
    for (mi, pi) in positions.into_iter().take(remove) {
        if let Some(parts) = messages[mi]
            .get_mut("content")
            .and_then(Value::as_array_mut)
            && let Some(slot) = parts.get_mut(pi)
        {
            *slot = json!({ "type": "text", "text": message });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn pending(
        index: usize,
        id: &str,
        name: &str,
        args: &str,
    ) -> BTreeMap<usize, (String, String, String)> {
        let mut map = BTreeMap::new();
        map.insert(index, (id.to_string(), name.to_string(), args.to_string()));
        map
    }

    #[test]
    fn valid_tool_calls_pass_through() {
        let events =
            finalize_pending_tools(pending(0, "call_1", "read", r#"{"filePath":"a.rs"}"#), true);
        assert_eq!(events.len(), 1);
        let LlmEvent::ToolCall {
            id,
            name,
            arguments,
            signature: _,
        } = &events[0]
        else {
            panic!("expected ToolCall");
        };
        assert_eq!(id, "call_1");
        assert_eq!(name, "read");
        assert_eq!(arguments["filePath"], "a.rs");
    }

    #[test]
    fn invalid_json_arguments_are_surfaced_verbatim_not_dropped() {
        // P0-3: the call must reach the engine so it fails with a visible
        // role:"tool" error instead of vanishing from the trajectory.
        let raw = r#"{"filePath": "a.rs" "#; // truncated JSON
        let events = finalize_pending_tools(pending(0, "call_1", "edit", raw), true);
        assert_eq!(events.len(), 1);
        let LlmEvent::ToolCall { arguments, .. } = &events[0] else {
            panic!("expected ToolCall");
        };
        assert_eq!(arguments, &Value::String(raw.to_string()));
    }

    #[test]
    fn unnamed_calls_get_a_synthetic_id_and_stay_visible() {
        let events = finalize_pending_tools(pending(0, "", "", "{}"), true);
        assert_eq!(events.len(), 1);
        let LlmEvent::ToolCall { id, .. } = &events[0] else {
            panic!("expected ToolCall");
        };
        assert!(id.starts_with("tool_"), "synthetic id, got {id}");
    }

    #[test]
    fn chat_content_decodes_string_and_mistral_thinking_chunks() {
        let delta: ChatDelta = serde_json::from_value(json!({
            "content": [
                {"type": "thinking", "thinking": [{"type": "text", "text": "plan"}]},
                {"type": "text", "text": "answer"}
            ]
        }))
        .unwrap();
        let Some(ChatContent::Chunks(chunks)) = delta.content else {
            panic!("expected chunked content");
        };
        assert_eq!(chunk_reasoning(&chunks[0]).as_deref(), Some("plan"));
        assert_eq!(chunk_text(&chunks[1]), Some("answer"));

        let string_delta: ChatDelta = serde_json::from_value(json!({"content": "plain"})).unwrap();
        assert!(matches!(string_delta.content, Some(ChatContent::Text(_))));
        let null_delta: ChatDelta = serde_json::from_value(json!({"content": null})).unwrap();
        assert!(null_delta.content.is_none());
    }

    #[test]
    fn reasoning_replay_is_structured_for_mistral_and_omissible() {
        let msg = Message {
            id: "m".into(),
            session_id: "s".into(),
            role: MessageRole::Assistant,
            parent_id: None,
            agent: None,
            model: None,
            system: None,
            finish_reason: None,
            error: None,
            cost: 0.0,
            tokens: Usage::default(),
            time_created: 0,
            time_completed: None,
            parts: vec![
                Part::Reasoning {
                    id: "r".into(),
                    session_id: "s".into(),
                    message_id: "m".into(),
                    text: "hidden plan".into(),
                    opaque_id: None,
                    encrypted_content: None,
                },
                Part::Text {
                    id: "t".into(),
                    session_id: "s".into(),
                    message_id: "m".into(),
                    text: "visible".into(),
                    synthetic: false,
                    ignored: false,
                },
            ],
        };
        let structured = lower_messages_with_options(
            &[],
            std::slice::from_ref(&msg),
            &LowerOptions {
                replay_reasoning: true,
                structured_reasoning_replay: true,
                ..Default::default()
            },
        );
        assert!(structured[0]["content"].is_array());
        assert!(structured[0].get("reasoning_content").is_none());

        let omitted = lower_messages_with_options(
            &[],
            &[msg],
            &LowerOptions {
                replay_reasoning: false,
                ..Default::default()
            },
        );
        assert!(omitted[0].get("reasoning_content").is_none());
    }

    #[test]
    fn incomplete_turns_emit_nothing() {
        assert!(finalize_pending_tools(pending(0, "call_1", "read", "{}"), false).is_empty());
    }
}
