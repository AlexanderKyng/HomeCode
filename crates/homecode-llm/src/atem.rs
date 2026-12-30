use std::collections::BTreeSet;

use homecode_core::config::ToolFormat;
use homecode_core::id::{self, Prefix};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::types::{LlmEvent, ToolSpec};

static ATEM_MODEL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(glimmer|homeagent|muse)").expect("valid regex"));
static ATEM_INVOKE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<atem:invoke\s+name="([^"]+)"\s*>(.*?)</atem:invoke>"#).expect("valid regex")
});
static ATEM_PARAM_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<atem:parameter\s+name="([^"]+)"\s*>(.*?)</atem:parameter>"#)
        .expect("valid regex")
});
static ATEM_BLOCK_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?s)(?:<atem:function_calls>|\[atem:function_calls\])(.*?)(?:</atem:function_calls>|\[/atem:function_calls\])",
    )
    .expect("valid regex")
});

pub fn is_atem_model(provider_id: &str, model_id: &str, configured: &ToolFormat) -> bool {
    match configured {
        ToolFormat::Atem => true,
        ToolFormat::Hermes | ToolFormat::Json | ToolFormat::Xml => false,
        ToolFormat::Auto => ATEM_MODEL_RE.is_match(provider_id) || ATEM_MODEL_RE.is_match(model_id),
    }
}

pub fn render_system_prompt(tools: &[ToolSpec], reasoning_effort: Option<&str>) -> String {
    let mut sorted: Vec<&ToolSpec> = tools.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));

    let namespaces: BTreeSet<&str> = sorted
        .iter()
        .map(|t| t.name.split('.').next().unwrap_or(t.name.as_str()))
        .collect();

    let metadata = namespaces
        .iter()
        .map(|name| serde_json::json!({ "name": name, "description": "" }).to_string())
        .collect::<Vec<_>>()
        .join("\n");

    let schemas = sorted
        .iter()
        .map(|t| {
            serde_json::json!({
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters,
            })
            .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");

    let mut recipients = vec!["\"self\"".to_string()];
    for ns in &namespaces {
        recipients.push(format!("\"{ns}.*\""));
    }
    recipients.push("\"user\"".to_string());

    let strength = reasoning_effort.unwrap_or("high");
    format!(
        "Reasoning strength: {strength}.\n\nIn this environment you have access to a set of tools you can use to answer the user's question.\n\nYou can invoke a function by writing a \"<atem:function_calls>\" block:\n<atem:function_calls>\n<atem:invoke name=\"$FUNCTION_NAME\">\n<atem:parameter name=\"$PARAMETER_NAME\">$PARAMETER_VALUE</atem:parameter>\n</atem:invoke>\n</atem:function_calls>\n\nString and scalar parameters are written as-is; lists and objects use JSON. Here are the functions available in JSONSchema format:\n// Tool metadata\n{metadata}\n// Function schemas\n{schemas}\n\n# Valid recipients: {}.",
        recipients.join(", ")
    )
}

pub fn serialize_tool_observation(tool_name: &str, output: &str) -> String {
    let escaped = tool_name.replace('&', "&amp;").replace('"', "&quot;");
    format!(
        "<|start|>tool {tool_name}<|message|><tool_output name=\"{escaped}\">\n{output}\n</tool_output><|eot|>"
    )
}

pub fn serialize_tool_calls(calls: &[(String, Value)]) -> String {
    if calls.is_empty() {
        return String::new();
    }
    let mut out = String::from("<atem:function_calls>\n");
    for (name, args) in calls {
        out.push_str(&format!("<atem:invoke name=\"{name}\">\n"));
        if let Value::Object(map) = args {
            for (k, v) in map {
                let rendered = match v {
                    Value::String(s) => s.clone(),
                    other => serde_json::to_string(other).unwrap_or_default(),
                };
                out.push_str(&format!(
                    "<atem:parameter name=\"{k}\">{rendered}</atem:parameter>\n"
                ));
            }
        }
        out.push_str("</atem:invoke>\n");
    }
    out.push_str("</atem:function_calls>");
    out
}

/// Incremental streaming ATEM parser that emits visible text immediately when safe,
/// routes `<|start|>assistant to=self<|message|>` to ReasoningDelta, and extracts
/// `<atem:function_calls>` blocks into live ToolCall events before StepFinish.
#[derive(Debug, Default)]
pub struct AtemStreamParser {
    buffer: String,
    mode: StreamMode,
    in_reasoning: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum StreamMode {
    #[default]
    Visible,
    Reasoning,
    ToolCallBlock,
}

impl AtemStreamParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &str) -> Vec<LlmEvent> {
        self.buffer.push_str(chunk);
        self.drain(false)
    }

    pub fn finish(&mut self) -> Vec<LlmEvent> {
        self.drain(true)
    }

    fn drain(&mut self, eof: bool) -> Vec<LlmEvent> {
        let mut events = Vec::new();

        loop {
            match self.mode {
                StreamMode::Visible => {
                    if let Some(pos) = find_next_control_start(&self.buffer) {
                        if pos > 0 {
                            let safe = self.buffer.drain(..pos).collect::<String>();
                            let cleaned = strip_trailing_channel_markers(&safe);
                            if !cleaned.is_empty() {
                                events.push(LlmEvent::TextDelta(cleaned));
                            }
                        }

                        if self
                            .buffer
                            .starts_with("<|start|>assistant to=self<|message|>")
                        {
                            self.buffer
                                .drain(..("<|start|>assistant to=self<|message|>".len()));
                            self.mode = StreamMode::Reasoning;
                            if !self.in_reasoning {
                                self.in_reasoning = true;
                                events.push(LlmEvent::ReasoningStart);
                            }
                            continue;
                        }
                        if self
                            .buffer
                            .starts_with("<|start|>assistant to=user<|message|>")
                        {
                            self.buffer
                                .drain(..("<|start|>assistant to=user<|message|>".len()));
                            continue;
                        }
                        if self.buffer.starts_with("<|start|>assistant<|message|>") {
                            self.buffer.drain(..("<|start|>assistant<|message|>".len()));
                            continue;
                        }
                        if self.buffer.starts_with("<|start|>assistant to=")
                            && let Some(msg_idx) = self.buffer.find("<|message|>")
                        {
                            let target = self.buffer["<|start|>assistant to=".len()..msg_idx]
                                .trim()
                                .to_string();
                            if !target.is_empty() && target != "self" && target != "user" {
                                let after_msg = msg_idx + "<|message|>".len();
                                if let Some(end_rel) = self.buffer[after_msg..]
                                    .find("<|eom|>")
                                    .or_else(|| self.buffer[after_msg..].find("<|eot|>"))
                                {
                                    let raw_json = self.buffer[after_msg..after_msg + end_rel]
                                        .trim()
                                        .to_string();
                                    self.buffer.drain(..after_msg + end_rel + 7);
                                    let arguments = if raw_json.is_empty() {
                                        json!({})
                                    } else {
                                        serde_json::from_str::<Value>(&raw_json)
                                            .unwrap_or(Value::String(raw_json))
                                    };
                                    events.push(LlmEvent::ToolCall {
                                        id: id::ascending(Prefix::Tool),
                                        name: target,
                                        arguments,
                                        signature: None,
                                    });
                                    continue;
                                }
                                if !eof {
                                    break;
                                }
                            }
                        }
                        if self.buffer.starts_with("<atem:function_calls>")
                            || self.buffer.starts_with("[atem:function_calls]")
                        {
                            self.mode = StreamMode::ToolCallBlock;
                            continue;
                        }
                        if self.buffer.starts_with("<|eom|>") || self.buffer.starts_with("<|eot|>")
                        {
                            self.buffer.drain(..7);
                            continue;
                        }

                        // Partial prefix at the end of buffer: wait for more bytes unless EOF.
                        if !eof {
                            break;
                        }
                        let rest = std::mem::take(&mut self.buffer);
                        if !rest.is_empty() {
                            events.push(LlmEvent::TextDelta(rest));
                        }
                        break;
                    } else if eof {
                        let rest = std::mem::take(&mut self.buffer);
                        let cleaned = strip_trailing_channel_markers(&rest);
                        if !cleaned.is_empty() {
                            events.push(LlmEvent::TextDelta(cleaned));
                        }
                        break;
                    } else {
                        // Keep a small lookback window in case a control tag straddles chunks.
                        const LOOKBACK: usize = 42;
                        if self.buffer.len() > LOOKBACK {
                            let mut split_at = self.buffer.len() - LOOKBACK;
                            while !self.buffer.is_char_boundary(split_at) {
                                split_at -= 1;
                            }
                            if split_at > 0 {
                                let safe = self.buffer.drain(..split_at).collect::<String>();
                                events.push(LlmEvent::TextDelta(safe));
                            }
                        }
                        break;
                    }
                }
                StreamMode::Reasoning => {
                    if let Some(end_pos) = self
                        .buffer
                        .find("<|eom|>")
                        .or_else(|| self.buffer.find("<|eot|>"))
                    {
                        if end_pos > 0 {
                            let r = self.buffer.drain(..end_pos).collect::<String>();
                            events.push(LlmEvent::ReasoningDelta(r));
                        }
                        self.buffer.drain(..7);
                        self.mode = StreamMode::Visible;
                        if self.in_reasoning {
                            self.in_reasoning = false;
                            events.push(LlmEvent::ReasoningEnd {
                                opaque_id: None,
                                encrypted_content: None,
                            });
                        }
                        continue;
                    } else if eof {
                        let rest = std::mem::take(&mut self.buffer);
                        if !rest.is_empty() {
                            events.push(LlmEvent::ReasoningDelta(rest));
                        }
                        if self.in_reasoning {
                            self.in_reasoning = false;
                            events.push(LlmEvent::ReasoningEnd {
                                opaque_id: None,
                                encrypted_content: None,
                            });
                        }
                        self.mode = StreamMode::Visible;
                        break;
                    } else {
                        const LOOKBACK: usize = 8;
                        if self.buffer.len() > LOOKBACK {
                            let mut split_at = self.buffer.len() - LOOKBACK;
                            while !self.buffer.is_char_boundary(split_at) {
                                split_at -= 1;
                            }
                            if split_at > 0 {
                                let safe = self.buffer.drain(..split_at).collect::<String>();
                                events.push(LlmEvent::ReasoningDelta(safe));
                            }
                        }
                        break;
                    }
                }
                StreamMode::ToolCallBlock => {
                    let close_info = self
                        .buffer
                        .find("</atem:function_calls>")
                        .map(|i| (i, "</atem:function_calls>".len()))
                        .or_else(|| {
                            self.buffer
                                .find("[/atem:function_calls]")
                                .map(|i| (i, "[/atem:function_calls]".len()))
                        });

                    if let Some((end_idx, close_len)) = close_info {
                        let full_block =
                            self.buffer.drain(..end_idx + close_len).collect::<String>();
                        events.extend(parse_tool_blocks(&full_block));
                        self.mode = StreamMode::Visible;
                        continue;
                    } else if eof {
                        let rest = std::mem::take(&mut self.buffer);
                        let parsed = parse_invocations(&rest);
                        if parsed.is_empty() && !rest.trim().is_empty() {
                            events.push(LlmEvent::Error(
                                "ATEM function_calls block missing closing tag".into(),
                            ));
                        } else {
                            events.extend(parsed);
                        }
                        self.mode = StreamMode::Visible;
                        break;
                    } else {
                        break;
                    }
                }
            }
        }

        events
    }
}

fn find_next_control_start(s: &str) -> Option<usize> {
    let markers = [
        "<|start|>assistant",
        "<atem:function_calls>",
        "[atem:function_calls]",
        "<|eom|>",
        "<|eot|>",
    ];
    let mut earliest: Option<usize> = None;
    for marker in markers {
        if let Some(idx) = s.find(marker) {
            earliest = Some(earliest.map_or(idx, |cur| cur.min(idx)));
        }
    }
    if earliest.is_some() {
        return earliest;
    }

    // Check if trailing bytes of `s` could be the start of any marker.
    for (idx, _) in s.char_indices() {
        let tail = &s[idx..];
        if (tail.starts_with('<') || tail.starts_with('['))
            && markers.iter().any(|m| m.starts_with(tail))
        {
            return Some(idx);
        }
    }
    None
}

fn strip_trailing_channel_markers(s: &str) -> String {
    s.replace("<|eom|>", "").replace("<|eot|>", "")
}

fn parse_tool_blocks(input: &str) -> Vec<LlmEvent> {
    let mut events = Vec::new();
    for cap in ATEM_BLOCK_RE.captures_iter(input) {
        if let Some(body) = cap.get(1) {
            events.extend(parse_invocations(body.as_str()));
        }
    }
    events
}

fn parse_invocations(input: &str) -> Vec<LlmEvent> {
    let mut events = Vec::new();
    for cap in ATEM_INVOKE_RE.captures_iter(input) {
        let Some(name) = cap.get(1).map(|m| m.as_str()) else {
            continue;
        };
        let body = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        let mut args = Map::new();
        for pcap in ATEM_PARAM_RE.captures_iter(body) {
            if let (Some(k), Some(v)) = (pcap.get(1), pcap.get(2)) {
                args.insert(k.as_str().to_string(), decode_param_value(v.as_str()));
            }
        }
        events.push(LlmEvent::ToolCall {
            id: id::ascending(Prefix::Tool),
            name: name.to_string(),
            arguments: Value::Object(args),
            signature: None,
        });
    }
    events
}

fn decode_param_value(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed == "true" {
        return Value::Bool(true);
    }
    if trimmed == "false" {
        return Value::Bool(false);
    }
    if trimmed == "null" {
        return Value::Null;
    }
    if ((trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        || (trimmed.starts_with('"') && trimmed.ends_with('"')))
        && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
    {
        return parsed;
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        return Value::Number(n.into());
    }
    if let Ok(f) = trimmed.parse::<f64>()
        && f.is_finite()
        && let Some(num) = serde_json::Number::from_f64(f)
    {
        return Value::Number(num);
    }
    Value::String(raw.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_reasoning_visible_text_and_tool_calls_incrementally() {
        let mut parser = AtemStreamParser::new();
        let mut all = Vec::new();

        let chunks = [
            "<|start|>assistant to=self<|message|>Thinking ",
            "about file<|eom|><|start|>assistant to=user<|message|>Let me check ",
            "that.<atem:function_calls><atem:invoke name=\"read\">",
            "<atem:parameter name=\"filePath\">src/main.rs</atem:parameter>",
            "<atem:parameter name=\"limit\">50</atem:parameter>",
            "</atem:invoke></atem:function_calls>",
        ];

        for c in chunks {
            all.extend(parser.push(c));
        }
        all.extend(parser.finish());

        let reasoning: String = all
            .iter()
            .filter_map(|e| match e {
                LlmEvent::ReasoningDelta(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(reasoning, "Thinking about file");

        let text: String = all
            .iter()
            .filter_map(|e| match e {
                LlmEvent::TextDelta(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Let me check that.");

        let calls: Vec<_> = all
            .iter()
            .filter_map(|e| match e {
                LlmEvent::ToolCall {
                    name, arguments, ..
                } => Some((name.as_str(), arguments)),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "read");
        assert_eq!(calls[0].1["filePath"], "src/main.rs");
        assert_eq!(calls[0].1["limit"], 50);
    }
}
