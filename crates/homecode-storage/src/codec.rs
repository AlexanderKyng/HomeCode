use std::collections::BTreeMap;

use homecode_core::ir::{
    CacheUsage, Message, MessageRole, ModelRef, Part, ToolState, ToolStateKind, Usage,
};
use serde_json::{Map, Value, json};

use crate::store::StorageError;

#[derive(Debug, Clone)]
pub enum DecodedPart {
    Known(Part),
    PreservedUnsupported {
        id: String,
        session_id: String,
        message_id: String,
        kind: String,
        raw: Value,
    },
}

pub fn decode_session_model(raw: &str) -> Result<ModelRef, StorageError> {
    let val: Value = serde_json::from_str(raw)?;
    let Value::Object(obj) = val else {
        return Err(StorageError::InvalidData(
            "session.model must be a JSON object".into(),
        ));
    };
    let provider_id = obj
        .get("providerID")
        .and_then(Value::as_str)
        .ok_or_else(|| StorageError::InvalidData("session.model missing providerID".into()))?
        .to_string();
    let model_id = obj
        .get("id")
        .or_else(|| obj.get("modelID"))
        .and_then(Value::as_str)
        .ok_or_else(|| StorageError::InvalidData("session.model missing id/modelID".into()))?
        .to_string();
    let variant = obj
        .get("variant")
        .and_then(Value::as_str)
        .map(str::to_string);

    Ok(ModelRef {
        provider_id,
        model_id,
        variant,
    })
}

pub fn encode_session_model(model: &ModelRef) -> Result<String, StorageError> {
    let mut obj = Map::new();
    obj.insert("id".into(), Value::String(model.model_id.clone()));
    obj.insert(
        "providerID".into(),
        Value::String(model.provider_id.clone()),
    );
    if let Some(v) = &model.variant {
        obj.insert("variant".into(), Value::String(v.clone()));
    }
    Ok(serde_json::to_string(&Value::Object(obj))?)
}

pub fn decode_message_row(
    id: String,
    session_id: String,
    col_time_created: i64,
    data_raw: &str,
) -> Result<Message, StorageError> {
    let val: Value = serde_json::from_str(data_raw)?;
    let Value::Object(obj) = val else {
        return Err(StorageError::InvalidData(format!(
            "message {id} data is not a JSON object"
        )));
    };

    let role = match obj.get("role").and_then(Value::as_str) {
        Some("user") => MessageRole::User,
        Some("assistant") => MessageRole::Assistant,
        other => {
            return Err(StorageError::InvalidData(format!(
                "message {id} has invalid role {other:?}"
            )));
        }
    };

    let parent_id = obj
        .get("parentID")
        .and_then(Value::as_str)
        .map(str::to_string);
    let agent = obj.get("agent").and_then(Value::as_str).map(str::to_string);

    let model = if let Some(m) = obj.get("model").filter(|v| !v.is_null()) {
        Some(decode_model_value(m)?)
    } else if let (Some(pid), Some(mid)) = (
        obj.get("providerID").and_then(Value::as_str),
        obj.get("modelID").and_then(Value::as_str),
    ) {
        Some(ModelRef {
            provider_id: pid.to_string(),
            model_id: mid.to_string(),
            variant: obj
                .get("variant")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    } else {
        None
    };

    let system = obj
        .get("system")
        .and_then(Value::as_str)
        .map(str::to_string);
    let finish_reason = obj
        .get("finish")
        .or_else(|| obj.get("finishReason"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let error = match obj.get("error") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Object(err_obj)) => Some(format_ts_message_error(err_obj)),
        Some(other) => Some(other.to_string()),
    };

    let cost = obj.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
    let tokens = obj
        .get("tokens")
        .map(decode_usage)
        .transpose()?
        .unwrap_or_default();

    let time_created = obj
        .get("time")
        .and_then(|t| t.get("created"))
        .and_then(Value::as_i64)
        .unwrap_or(col_time_created);
    let time_completed = obj
        .get("time")
        .and_then(|t| t.get("completed"))
        .and_then(Value::as_i64)
        .or_else(|| obj.get("timeCompleted").and_then(Value::as_i64));

    Ok(Message {
        id,
        session_id,
        role,
        parent_id,
        agent,
        model,
        system,
        finish_reason,
        error,
        cost,
        tokens,
        time_created,
        time_completed,
        parts: Vec::new(),
    })
}

pub fn encode_message_payload(
    msg: &Message,
    existing_raw: Option<&str>,
) -> Result<String, StorageError> {
    let mut base = match existing_raw {
        Some(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        },
        None => Map::new(),
    };

    let mut time_obj = base
        .get("time")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    time_obj.insert("created".into(), json!(msg.time_created));
    if let Some(done) = msg.time_completed {
        time_obj.insert("completed".into(), json!(done));
    }
    base.insert("time".into(), Value::Object(time_obj));

    match msg.role {
        MessageRole::User => {
            base.insert("role".into(), json!("user"));
            if let Some(agent) = &msg.agent {
                base.insert("agent".into(), json!(agent));
            }
            if let Some(model) = &msg.model {
                let mut m = Map::new();
                m.insert("providerID".into(), json!(model.provider_id));
                m.insert("modelID".into(), json!(model.model_id));
                if let Some(v) = &model.variant {
                    m.insert("variant".into(), json!(v));
                }
                base.insert("model".into(), Value::Object(m));
            }
            if let Some(sys) = &msg.system {
                base.insert("system".into(), json!(sys));
            }
        }
        MessageRole::Assistant => {
            base.insert("role".into(), json!("assistant"));
            if let Some(pid) = &msg.parent_id {
                base.insert("parentID".into(), json!(pid));
            }
            if let Some(agent) = &msg.agent {
                base.insert("agent".into(), json!(agent));
                base.entry("mode").or_insert_with(|| json!(agent));
            }
            if let Some(model) = &msg.model {
                base.insert("providerID".into(), json!(model.provider_id));
                base.insert("modelID".into(), json!(model.model_id));
                if let Some(v) = &model.variant {
                    base.insert("variant".into(), json!(v));
                }
            }
            if let Some(sys) = &msg.system {
                base.insert("system".into(), json!(sys));
            }
            if let Some(finish) = &msg.finish_reason {
                base.insert("finish".into(), json!(finish));
            }
            base.insert("cost".into(), json!(msg.cost));
            base.insert("tokens".into(), encode_usage(&msg.tokens));
            if let Some(err) = &msg.error {
                // Keep structured TS error intact if message text still matches an existing structured error.
                let keep_existing = base
                    .get("error")
                    .and_then(Value::as_object)
                    .is_some_and(|eobj| format_ts_message_error(eobj) == *err);
                if !keep_existing {
                    base.insert(
                        "error".into(),
                        json!({
                            "name": "UnknownError",
                            "data": { "message": err }
                        }),
                    );
                }
            }
        }
    }

    Ok(serde_json::to_string(&Value::Object(base))?)
}

pub fn decode_part_row(
    id: String,
    session_id: String,
    message_id: String,
    data_raw: &str,
) -> Result<DecodedPart, StorageError> {
    let val: Value = serde_json::from_str(data_raw)?;
    let Value::Object(obj) = val else {
        return Err(StorageError::InvalidData(format!(
            "part {id} data is not a JSON object"
        )));
    };
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| StorageError::InvalidData(format!("part {id} missing type")))?
        .to_string();

    let part = match kind.as_str() {
        "text" => Part::Text {
            id,
            session_id,
            message_id,
            text: obj
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| StorageError::InvalidData("text part missing text".into()))?
                .to_string(),
            synthetic: obj
                .get("synthetic")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            ignored: obj.get("ignored").and_then(Value::as_bool).unwrap_or(false),
        },
        "reasoning" => {
            let meta = obj.get("metadata").and_then(Value::as_object);
            let opaque_id = obj
                .get("opaque_id")
                .or_else(|| obj.get("opaqueId"))
                .or_else(|| meta.and_then(|m| m.get("opaque_id").or_else(|| m.get("id"))))
                .and_then(Value::as_str)
                .map(str::to_string);
            let encrypted_content = obj
                .get("encrypted_content")
                .or_else(|| obj.get("encryptedContent"))
                .or_else(|| meta.and_then(|m| m.get("encrypted_content")))
                .and_then(Value::as_str)
                .map(str::to_string);
            Part::Reasoning {
                id,
                session_id,
                message_id,
                text: obj
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                opaque_id,
                encrypted_content,
            }
        }
        "tool" => {
            let call_id = obj
                .get("callID")
                .and_then(Value::as_str)
                .ok_or_else(|| StorageError::InvalidData("tool part missing callID".into()))?
                .to_string();
            let tool = obj
                .get("tool")
                .and_then(Value::as_str)
                .ok_or_else(|| StorageError::InvalidData("tool part missing tool".into()))?
                .to_string();
            let state_val = obj
                .get("state")
                .ok_or_else(|| StorageError::InvalidData("tool part missing state".into()))?;
            let state = decode_tool_state(state_val)?;
            Part::Tool {
                id,
                session_id,
                message_id,
                call_id,
                tool,
                state,
            }
        }
        "file" => Part::File {
            id,
            session_id,
            message_id,
            mime: obj
                .get("mime")
                .and_then(Value::as_str)
                .ok_or_else(|| StorageError::InvalidData("file part missing mime".into()))?
                .to_string(),
            url: obj
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| StorageError::InvalidData("file part missing url".into()))?
                .to_string(),
            filename: obj
                .get("filename")
                .and_then(Value::as_str)
                .map(str::to_string),
        },
        "compaction" => Part::Compaction {
            id,
            session_id,
            message_id,
            auto: obj.get("auto").and_then(Value::as_bool).unwrap_or(false),
        },
        "patch" => Part::Patch {
            id,
            session_id,
            message_id,
            hash: obj
                .get("hash")
                .and_then(Value::as_str)
                .ok_or_else(|| StorageError::InvalidData("patch part missing hash".into()))?
                .to_string(),
            files: obj
                .get("files")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
        },
        "step-start" => Part::StepStart {
            id,
            session_id,
            message_id,
            snapshot: obj
                .get("snapshot")
                .and_then(Value::as_str)
                .map(str::to_string),
        },
        "step-finish" => Part::StepFinish {
            id,
            session_id,
            message_id,
            reason: obj
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("stop")
                .to_string(),
            snapshot: obj
                .get("snapshot")
                .and_then(Value::as_str)
                .map(str::to_string),
            cost: obj.get("cost").and_then(Value::as_f64).unwrap_or(0.0),
            tokens: obj
                .get("tokens")
                .map(decode_usage)
                .transpose()?
                .unwrap_or_default(),
        },
        "subtask" => Part::Subtask {
            id,
            session_id,
            message_id,
            prompt: obj
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            description: obj
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            agent: obj
                .get("agent")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        },
        _ => {
            return Ok(DecodedPart::PreservedUnsupported {
                id,
                session_id,
                message_id,
                kind,
                raw: Value::Object(obj),
            });
        }
    };

    Ok(DecodedPart::Known(part))
}

pub fn encode_part_payload(
    part: &Part,
    existing_raw: Option<&str>,
) -> Result<String, StorageError> {
    let mut base = match existing_raw {
        Some(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(mut m)) => {
                // Strip redundant keys so TS `PartData = Omit<Part, "id" | "sessionID" | "messageID">` stays clean.
                m.remove("id");
                m.remove("sessionID");
                m.remove("messageID");
                m
            }
            _ => Map::new(),
        },
        None => Map::new(),
    };

    match part {
        Part::Text {
            text,
            synthetic,
            ignored,
            ..
        } => {
            base.insert("type".into(), json!("text"));
            base.insert("text".into(), json!(text));
            if *synthetic {
                base.insert("synthetic".into(), json!(true));
            } else {
                base.remove("synthetic");
            }
            if *ignored {
                base.insert("ignored".into(), json!(true));
            } else {
                base.remove("ignored");
            }
        }
        Part::Reasoning {
            text,
            opaque_id,
            encrypted_content,
            ..
        } => {
            base.insert("type".into(), json!("reasoning"));
            base.insert("text".into(), json!(text));
            if let Some(oid) = opaque_id {
                base.insert("opaque_id".into(), json!(oid));
            }
            if let Some(enc) = encrypted_content {
                base.insert("encrypted_content".into(), json!(enc));
            }
            if !base.contains_key("time") {
                base.insert("time".into(), json!({ "start": 0 }));
            }
        }
        Part::Tool {
            call_id,
            tool,
            state,
            ..
        } => {
            base.insert("type".into(), json!("tool"));
            base.insert("callID".into(), json!(call_id));
            base.insert("tool".into(), json!(tool));
            let existing_state = base.get("state").and_then(Value::as_object);
            base.insert("state".into(), encode_tool_state(state, existing_state));
        }
        Part::File {
            mime,
            url,
            filename,
            ..
        } => {
            base.insert("type".into(), json!("file"));
            base.insert("mime".into(), json!(mime));
            base.insert("url".into(), json!(url));
            if let Some(name) = filename {
                base.insert("filename".into(), json!(name));
            }
        }
        Part::Compaction { auto, .. } => {
            base.insert("type".into(), json!("compaction"));
            base.insert("auto".into(), json!(auto));
        }
        Part::Patch { hash, files, .. } => {
            base.insert("type".into(), json!("patch"));
            base.insert("hash".into(), json!(hash));
            base.insert("files".into(), json!(files));
        }
        Part::StepStart { snapshot, .. } => {
            base.insert("type".into(), json!("step-start"));
            if let Some(s) = snapshot {
                base.insert("snapshot".into(), json!(s));
            }
        }
        Part::StepFinish {
            reason,
            snapshot,
            cost,
            tokens,
            ..
        } => {
            base.insert("type".into(), json!("step-finish"));
            base.insert("reason".into(), json!(reason));
            if let Some(s) = snapshot {
                base.insert("snapshot".into(), json!(s));
            }
            base.insert("cost".into(), json!(cost));
            base.insert("tokens".into(), encode_usage(tokens));
        }
        Part::Subtask {
            prompt,
            description,
            agent,
            ..
        } => {
            base.insert("type".into(), json!("subtask"));
            base.insert("prompt".into(), json!(prompt));
            base.insert("description".into(), json!(description));
            base.insert("agent".into(), json!(agent));
        }
    }

    Ok(serde_json::to_string(&Value::Object(base))?)
}

fn decode_model_value(val: &Value) -> Result<ModelRef, StorageError> {
    let Value::Object(obj) = val else {
        return Err(StorageError::InvalidData(
            "model must be JSON object".into(),
        ));
    };
    let provider_id = obj
        .get("providerID")
        .and_then(Value::as_str)
        .ok_or_else(|| StorageError::InvalidData("model missing providerID".into()))?
        .to_string();
    let model_id = obj
        .get("modelID")
        .or_else(|| obj.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| StorageError::InvalidData("model missing modelID/id".into()))?
        .to_string();
    let variant = obj
        .get("variant")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(ModelRef {
        provider_id,
        model_id,
        variant,
    })
}

pub fn decode_usage(val: &Value) -> Result<Usage, StorageError> {
    let Some(obj) = val.as_object() else {
        return Ok(Usage::default());
    };
    let cache_obj = obj.get("cache").and_then(Value::as_object);
    Ok(Usage {
        input: obj.get("input").and_then(Value::as_u64).unwrap_or(0),
        output: obj.get("output").and_then(Value::as_u64).unwrap_or(0),
        reasoning: obj.get("reasoning").and_then(Value::as_u64).unwrap_or(0),
        cache: CacheUsage {
            read: cache_obj
                .and_then(|c| c.get("read"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            write: cache_obj
                .and_then(|c| c.get("write"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
        },
    })
}

fn encode_usage(usage: &Usage) -> Value {
    json!({
        "input": usage.input,
        "output": usage.output,
        "reasoning": usage.reasoning,
        "cache": {
            "read": usage.cache.read,
            "write": usage.cache.write,
        }
    })
}

fn decode_tool_state(val: &Value) -> Result<ToolState, StorageError> {
    let Value::Object(obj) = val else {
        return Err(StorageError::InvalidData(
            "tool state must be a JSON object".into(),
        ));
    };
    let status = match obj.get("status").and_then(Value::as_str) {
        Some("pending") => ToolStateKind::Pending,
        Some("running") => ToolStateKind::Running,
        Some("completed") => ToolStateKind::Completed,
        Some("error") => ToolStateKind::Error,
        other => {
            return Err(StorageError::InvalidData(format!(
                "unknown tool state status {other:?}"
            )));
        }
    };
    let input = obj.get("input").cloned().unwrap_or(Value::Null);
    let title = obj.get("title").and_then(Value::as_str).map(str::to_string);
    let output = obj
        .get("output")
        .and_then(Value::as_str)
        .map(str::to_string);
    let error = obj.get("error").and_then(Value::as_str).map(str::to_string);
    let metadata: BTreeMap<String, Value> = obj
        .get("metadata")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();

    let time_obj = obj.get("time").and_then(Value::as_object);
    let time_start = time_obj
        .and_then(|t| t.get("start"))
        .and_then(Value::as_i64)
        .or_else(|| obj.get("timeStart").and_then(Value::as_i64));
    let time_end = time_obj
        .and_then(|t| t.get("end"))
        .and_then(Value::as_i64)
        .or_else(|| obj.get("timeEnd").and_then(Value::as_i64));

    Ok(ToolState {
        status,
        input,
        title,
        output,
        error,
        metadata,
        time_start,
        time_end,
    })
}

fn encode_tool_state(state: &ToolState, existing_state: Option<&Map<String, Value>>) -> Value {
    let mut obj = existing_state.cloned().unwrap_or_default();
    obj.remove("timeStart");
    obj.remove("timeEnd");

    let status_str = match state.status {
        ToolStateKind::Pending => "pending",
        ToolStateKind::Running => "running",
        ToolStateKind::Completed => "completed",
        ToolStateKind::Error => "error",
    };
    obj.insert("status".into(), json!(status_str));
    obj.insert("input".into(), state.input.clone());

    if let Some(title) = &state.title {
        obj.insert("title".into(), json!(title));
    }
    if let Some(out) = &state.output {
        obj.insert("output".into(), json!(out));
    }
    if let Some(err) = &state.error {
        obj.insert("error".into(), json!(err));
    }
    if !state.metadata.is_empty() || state.status == ToolStateKind::Completed {
        let meta: Map<String, Value> = state
            .metadata
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        obj.insert("metadata".into(), Value::Object(meta));
    }

    if state.status == ToolStateKind::Pending {
        obj.entry("raw").or_insert_with(|| json!(""));
    } else if state.time_start.is_some() || state.time_end.is_some() {
        let mut time_obj = obj
            .get("time")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(s) = state.time_start {
            time_obj.insert("start".into(), json!(s));
        }
        if let Some(e) = state.time_end {
            time_obj.insert("end".into(), json!(e));
        }
        obj.insert("time".into(), Value::Object(time_obj));
    }

    Value::Object(obj)
}

fn format_ts_message_error(err_obj: &Map<String, Value>) -> String {
    let name = err_obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Error");
    let msg = err_obj
        .get("data")
        .and_then(|d| d.get("message"))
        .and_then(Value::as_str);
    match msg {
        Some(m) if name == "UnknownError" => m.to_string(),
        Some(m) => format!("{name}: {m}"),
        None => name.to_string(),
    }
}
