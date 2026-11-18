use eventsource_stream::Eventsource;
use futures::StreamExt;
use homecode_core::id::{self, Prefix};
use homecode_core::ir::{Message, MessageRole, Part, ToolStateKind, Usage};
use reqwest::Client;
use serde_json::{Map, Value, json};

use crate::types::{EventSender, LlmError, LlmEvent, LlmRequest, ToolChoice, ToolSpec};

pub async fn stream(http: &Client, req: &LlmRequest, tx: EventSender) -> Result<(), LlmError> {
    let ep = &req.endpoint;
    let api_key = ep
        .api_key
        .as_deref()
        .filter(|k| !k.is_empty())
        .ok_or_else(|| LlmError::Config("Google AI API key is missing".into()))?;

    let mut body = Map::new();
    let system_text = req
        .system_blocks
        .iter()
        .filter(|s| !s.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n\n");
    if !system_text.is_empty() {
        body.insert(
            "systemInstruction".into(),
            json!({ "parts": [{ "text": system_text }] }),
        );
    }

    body.insert(
        "contents".into(),
        Value::Array(lower_contents(&req.messages)),
    );

    if !req.tools.is_empty() {
        body.insert(
            "tools".into(),
            json!([{ "functionDeclarations": lower_tools(&req.tools) }]),
        );
        let mode = match req.tool_choice {
            ToolChoice::Auto => "AUTO",
            ToolChoice::Required => "ANY",
            ToolChoice::None => "NONE",
        };
        body.insert(
            "toolConfig".into(),
            json!({ "functionCallingConfig": { "mode": mode } }),
        );
    }

    let mut gen_cfg = Map::new();
    if let Some(temp) = req.temperature {
        gen_cfg.insert("temperature".into(), json!(temp));
    }
    if let Some(top_p) = req.top_p {
        gen_cfg.insert("topP".into(), json!(top_p));
    }
    if let Some(max_tok) = req.max_output_tokens {
        gen_cfg.insert("maxOutputTokens".into(), json!(max_tok));
    }
    if !gen_cfg.is_empty() {
        body.insert("generationConfig".into(), Value::Object(gen_cfg));
    }

    let url = format!(
        "{}/models/{}:streamGenerateContent?alt=sse",
        ep.base_url.trim_end_matches('/'),
        ep.model_id
    );
    let mut builder = http
        .post(&url)
        .header("x-goog-api-key", api_key)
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
    let mut usage = Usage::default();
    let mut finish_reason = String::from("stop");
    let mut in_reasoning = false;

    while let Some(frame) = sse.next().await {
        let ev = frame.map_err(|e| LlmError::Decode(format!("Gemini SSE error: {e}")))?;
        let data = ev.data.trim();
        if data.is_empty() {
            continue;
        }
        let val: Value = serde_json::from_str(data)
            .map_err(|e| LlmError::Decode(format!("invalid Gemini payload: {e}")))?;

        if let Some(u) = val.get("usageMetadata") {
            let prompt = u
                .get("promptTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cached = u
                .get("cachedContentTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let candidates = u
                .get("candidatesTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let thoughts = u
                .get("thoughtsTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            usage.input = prompt.saturating_sub(cached);
            usage.cache.read = cached;
            usage.output = candidates;
            usage.reasoning = thoughts;
        }

        if let Some(candidate) = val.get("candidates").and_then(|c| c.get(0)) {
            if let Some(parts) = candidate
                .pointer("/content/parts")
                .and_then(Value::as_array)
            {
                for part in parts {
                    let is_thought = part.get("thought").and_then(Value::as_bool) == Some(true);
                    if let Some(text) = part.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        if is_thought {
                            if !in_reasoning {
                                in_reasoning = true;
                                let _ = tx.send(LlmEvent::ReasoningStart).await;
                            }
                            let _ = tx.send(LlmEvent::ReasoningDelta(text.to_string())).await;
                        } else {
                            if in_reasoning {
                                in_reasoning = false;
                                let _ = tx
                                    .send(LlmEvent::ReasoningEnd {
                                        opaque_id: None,
                                        encrypted_content: None,
                                    })
                                    .await;
                            }
                            let _ = tx.send(LlmEvent::TextDelta(text.to_string())).await;
                        }
                    }

                    if let Some(fc) = part.get("functionCall") {
                        if in_reasoning {
                            in_reasoning = false;
                            let _ = tx
                                .send(LlmEvent::ReasoningEnd {
                                    opaque_id: None,
                                    encrypted_content: None,
                                })
                                .await;
                        }
                        let name = fc
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let arguments = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                        finish_reason = "tool-calls".to_string();
                        let _ = tx
                            .send(LlmEvent::ToolCall {
                                id: id::ascending(Prefix::Tool),
                                name,
                                arguments,
                            })
                            .await;
                    }
                }
            }

            if let Some(fr) = candidate.get("finishReason").and_then(Value::as_str)
                && finish_reason != "tool-calls"
            {
                finish_reason = match fr {
                    "MAX_TOKENS" => "length".to_string(),
                    _ => "stop".to_string(),
                };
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
                "name": t.name,
                "description": t.description,
                "parameters": sanitize_gemini_schema(&t.parameters),
            })
        })
        .collect()
}

fn sanitize_gemini_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut clean = Map::new();
            for (k, v) in map {
                if k == "$schema" || k == "additionalProperties" {
                    continue;
                }
                clean.insert(k.clone(), sanitize_gemini_schema(v));
            }
            Value::Object(clean)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sanitize_gemini_schema).collect()),
        other => other.clone(),
    }
}

fn lower_contents(messages: &[Message]) -> Vec<Value> {
    let mut out = Vec::new();
    for msg in messages {
        match msg.role {
            MessageRole::User => {
                let parts: Vec<Value> = msg
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::Text { text, ignored, .. } if !*ignored && !text.is_empty() => {
                            Some(json!({ "text": text }))
                        }
                        _ => None,
                    })
                    .collect();
                if !parts.is_empty() {
                    out.push(json!({ "role": "user", "parts": parts }));
                }
            }
            MessageRole::Assistant => {
                let mut model_parts = Vec::new();
                let mut fn_responses = Vec::new();

                for part in &msg.parts {
                    match part {
                        Part::Text { text, ignored, .. } if !*ignored && !text.is_empty() => {
                            model_parts.push(json!({ "text": text }));
                        }
                        Part::Tool { tool, state, .. } => {
                            model_parts.push(json!({
                                "functionCall": {
                                    "name": tool,
                                    "args": state.input,
                                }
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
                                fn_responses.push(json!({
                                    "functionResponse": {
                                        "name": tool,
                                        "response": { "result": content }
                                    }
                                }));
                            }
                        }
                        _ => {}
                    }
                }

                if !model_parts.is_empty() {
                    out.push(json!({ "role": "model", "parts": model_parts }));
                }
                if !fn_responses.is_empty() {
                    out.push(json!({ "role": "user", "parts": fn_responses }));
                }
            }
        }
    }
    out
}
