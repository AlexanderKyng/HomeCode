//! Recovery helpers for cut-off completions and tool calls written as text.
//! Ported from Mistral Vibe's `output_limit_recovery.rs` and
//! `text_tool_call_recovery.rs` (Apache-2.0/MIT project; behavioural port).

use std::collections::BTreeSet;

use crate::config::{OutputLimitRecoveryConfig, TextToolCallRecoveryConfig};
use crate::ir::Part;

pub const MAX_OUTPUT_LIMIT_RETRIES: u32 = 6;
pub const MAX_TEXT_TOOL_CALL_RETRIES: u32 = 3;

const CUT_OFF: &str =
    "Your previous response was discarded because it reached the output token limit";
const AFTER_REASONING: &str = "Use what you already have. Choose one concrete next step, a tool call or your answer, and do not restart the analysis.";
const AFTER_TOOL_CALL: &str = "Split long content or edits into several smaller tool calls.";
const AFTER_ANSWER: &str =
    "Give a shorter answer; put long content in a file with a tool call if needed.";
const DISCARDED: &str = "Your previous response was discarded because it contained ";

pub fn output_limit_allows_retry(cfg: &OutputLimitRecoveryConfig, retries: u32) -> bool {
    cfg.enabled && cfg.max_retries > 0 && retries < cfg.max_retries
}

pub fn text_tool_call_allows_retry(cfg: &TextToolCallRecoveryConfig, retries: u32) -> bool {
    cfg.enabled && cfg.max_retries > 0 && retries < cfg.max_retries
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutOffAt<'a> {
    Reasoning,
    ToolCall(&'a str),
    Answer,
}

impl<'a> CutOffAt<'a> {
    pub fn of(parts: &'a [Part]) -> Self {
        let mut has_text = false;
        let mut last_tool = None;
        for part in parts {
            match part {
                Part::Tool { tool, .. } => last_tool = Some(tool.as_str()),
                Part::Text { text, ignored, .. } if !*ignored => {
                    has_text |= !text.trim().is_empty();
                }
                Part::Text { .. } => {}
                Part::File { .. } => has_text = true,
                Part::Reasoning { .. }
                | Part::Compaction { .. }
                | Part::Patch { .. }
                | Part::StepStart { .. }
                | Part::StepFinish { .. }
                | Part::Subtask { .. } => {}
            }
        }
        match (last_tool, has_text) {
            (Some(name), _) => Self::ToolCall(name),
            (None, true) => Self::Answer,
            (None, false) => Self::Reasoning,
        }
    }
}

pub fn output_limit_feedback(cut_off_at: CutOffAt<'_>, output_tokens: Option<u64>) -> String {
    let mut text = CUT_OFF.to_string();
    if let Some(tokens) = output_tokens.filter(|tokens| *tokens > 0) {
        text.push_str(&format!(" after {tokens} tokens"));
    }
    text.push_str(". ");
    match cut_off_at {
        CutOffAt::Reasoning => text.push_str(AFTER_REASONING),
        CutOffAt::ToolCall(name) => {
            text.push_str(&format!(
                "It stopped inside the arguments of a `{}` call, so no tool ran. ",
                echoed_tool_name(name)
            ));
            text.push_str(AFTER_TOOL_CALL);
        }
        CutOffAt::Answer => text.push_str(AFTER_ANSWER),
    }
    text
}

fn echoed_tool_name(name: &str) -> String {
    if name.chars().count() <= 64 {
        name.to_string()
    } else {
        let prefix: String = name.chars().take(64).collect();
        format!("{prefix}...")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextToolCall {
    Named(String),
    Unnamed,
}

const TOOL_CALL_MARKERS: &[&str] = &[
    "<tool_call>",
    "</tool_call>",
    "<function=",
    "[TOOL_CALLS]",
    "<|tool_call",
    "<\u{ff5c}tool\u{2581}calls\u{2581}begin\u{ff5c}>",
    "<\u{ff5c}tool\u{2581}call\u{2581}begin\u{ff5c}>",
    "<function_calls>",
    "<invoke name=",
];

/// Detect a tool call written as visible text when the reply has no structured
/// tool call. Never executes or rewrites prose.
pub fn find_text_tool_call<'a>(
    parts: &'a [Part],
    has_structured_call: bool,
    tool_names: impl IntoIterator<Item = &'a str>,
) -> Option<TextToolCall> {
    if has_structured_call {
        return None;
    }
    let text = prose(parts);
    if text.is_empty() {
        return None;
    }
    let tool_names: BTreeSet<&str> = tool_names
        .into_iter()
        .filter(|name| !name.is_empty())
        .collect();
    if tool_names.is_empty() {
        return None;
    }
    if let Some(name) = json_named_tool(&text, &tool_names)
        .or_else(|| tool_name_before_arguments(&text, &tool_names))
    {
        return Some(TextToolCall::Named(name.to_string()));
    }
    TOOL_CALL_MARKERS
        .iter()
        .any(|marker| text.contains(marker))
        .then_some(TextToolCall::Unnamed)
}

pub fn text_tool_call_feedback(found: &TextToolCall) -> String {
    let call = match found {
        TextToolCall::Named(name) => format!("a `{}` tool call", echoed_tool_name(name)),
        TextToolCall::Unnamed => "a tool call".to_string(),
    };
    format!(
        "{DISCARDED}{call} written as text, which could not be read, so no tool ran. If you meant to call a tool, call it with its arguments as one valid JSON object that matches its input schema. If you meant to show tool-call syntax, put it in a code block."
    )
}

fn prose(parts: &[Part]) -> String {
    let mut text = String::new();
    for part in parts {
        if let Part::Text {
            text: block,
            ignored: false,
            ..
        } = part
        {
            text.push_str(block);
        }
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut kept_from = 0;
    let mut at = 0;
    let mut line_start = true;
    while at < bytes.len() {
        let code_end = match bytes[at] {
            b'`' => {
                let run = run_length(bytes, at, b'`');
                if line_start && run >= 3 && !rest_of_line(bytes, at + run).contains(&b'`') {
                    Some(closing_fence(bytes, at + run, b'`', run).unwrap_or(bytes.len()))
                } else if let Some(end) = closing_backticks(bytes, at + run, run) {
                    Some(end)
                } else {
                    at += run;
                    line_start = false;
                    continue;
                }
            }
            b'~' if line_start && run_length(bytes, at, b'~') >= 3 => {
                let run = run_length(bytes, at, b'~');
                Some(closing_fence(bytes, at + run, b'~', run).unwrap_or(bytes.len()))
            }
            _ => None,
        };
        match code_end {
            Some(end) => {
                out.push_str(&text[kept_from..at]);
                at = end;
                kept_from = end;
                line_start = false;
            }
            None => {
                line_start = bytes[at] == b'\n' || (line_start && bytes[at] == b' ');
                at += 1;
            }
        }
    }
    out.push_str(&text[kept_from..]);
    out
}

fn run_length(bytes: &[u8], from: usize, byte: u8) -> usize {
    bytes[from..]
        .iter()
        .take_while(|&&next| next == byte)
        .count()
}

fn closing_backticks(bytes: &[u8], from: usize, length: usize) -> Option<usize> {
    let mut at = from;
    while at < bytes.len() {
        if bytes[at] != b'`' {
            at += 1;
            continue;
        }
        let run = run_length(bytes, at, b'`');
        if run == length {
            return Some(at + run);
        }
        at += run;
    }
    None
}

fn closing_fence(bytes: &[u8], from: usize, fence: u8, length: usize) -> Option<usize> {
    let mut at = from;
    while let Some(line_break) = bytes[at..].iter().position(|&byte| byte == b'\n') {
        let line = at + line_break + 1;
        let indent = run_length(bytes, line, b' ');
        let run = run_length(bytes, line + indent, fence);
        let rest = rest_of_line(bytes, line + indent + run);
        if run >= length && rest.iter().all(u8::is_ascii_whitespace) {
            return Some(line + indent + run + rest.len());
        }
        at = line;
    }
    None
}

fn rest_of_line(bytes: &[u8], from: usize) -> &[u8] {
    let rest = &bytes[from..];
    &rest[..rest
        .iter()
        .position(|&byte| byte == b'\n')
        .unwrap_or(rest.len())]
}

fn json_named_tool<'n>(text: &str, tool_names: &BTreeSet<&'n str>) -> Option<&'n str> {
    text.match_indices("\"name\"").find_map(|(at, key)| {
        let value = json_value_after(&text[at + key.len()..])?.strip_prefix('"')?;
        let name = tool_names.get(&value[..value.find('"')?]).copied()?;
        let start = object_start(text.as_bytes(), at)?;
        object_has_arguments(text, start).then_some(name)
    })
}

fn json_value_after(after_key: &str) -> Option<&str> {
    Some(after_key.trim_start().strip_prefix(':')?.trim_start())
}

fn object_start(bytes: &[u8], at: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut index = at;
    while index > 0 {
        index -= 1;
        match bytes[index] {
            b'"' if !is_escaped(bytes, index) => {
                index = (0..index)
                    .rev()
                    .find(|&quote| bytes[quote] == b'"' && !is_escaped(bytes, quote))?;
            }
            b'}' => depth += 1,
            b'{' if depth == 0 => return Some(index),
            b'{' => depth -= 1,
            _ => {}
        }
    }
    None
}

fn is_escaped(bytes: &[u8], at: usize) -> bool {
    bytes[..at]
        .iter()
        .rev()
        .take_while(|&&byte| byte == b'\\')
        .count()
        % 2
        == 1
}

fn object_has_arguments(text: &str, start: usize) -> bool {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut at = start + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'"' => {
                let is_arguments_key = ["\"arguments\"", "\"parameters\""].iter().any(|key| {
                    text[at..].starts_with(key)
                        && json_value_after(&text[at + key.len()..]).is_some()
                });
                if depth == 0 && is_arguments_key {
                    return true;
                }
                at = string_end(bytes, at);
                continue;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' if depth == 0 => return false,
            b'}' | b']' => depth -= 1,
            _ => {}
        }
        at += 1;
    }
    false
}

fn string_end(bytes: &[u8], at: usize) -> usize {
    let mut index = at + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'"' => return index + 1,
            _ => index += 1,
        }
    }
    bytes.len()
}

fn tool_name_before_arguments<'n>(text: &str, tool_names: &BTreeSet<&'n str>) -> Option<&'n str> {
    tool_names.iter().copied().find(|name| {
        text.match_indices(name).any(|(at, _)| {
            let starts_name = text[..at]
                .chars()
                .next_back()
                .is_none_or(|before| !is_name_char(before));
            let after = &text[at + name.len()..];
            let after = after.strip_prefix("[ARGS]").unwrap_or(after);
            starts_name
                && after
                    .strip_prefix('{')
                    .is_some_and(|object| object.trim_start().starts_with('"'))
        })
    })
}

fn is_name_char(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{self, Prefix};

    fn text_part(text: &str) -> Part {
        Part::Text {
            id: id::ascending(Prefix::Part),
            session_id: "s".into(),
            message_id: "m".into(),
            text: text.into(),
            synthetic: false,
            ignored: false,
        }
    }

    fn tool_part(name: &str) -> Part {
        Part::Tool {
            id: id::ascending(Prefix::Part),
            session_id: "s".into(),
            message_id: "m".into(),
            call_id: "c".into(),
            tool: name.into(),
            state: crate::ir::ToolState {
                status: crate::ir::ToolStateKind::Pending,
                input: serde_json::json!({}),
                title: None,
                output: None,
                error: None,
                metadata: Default::default(),
                time_start: None,
                time_end: None,
            },
        }
    }

    #[test]
    fn output_limit_classifies_each_cut_place() {
        let reasoning = vec![text_part(" ")];
        assert_eq!(CutOffAt::of(&reasoning), CutOffAt::Reasoning);
        let answer = vec![text_part("The report starts with")];
        assert_eq!(CutOffAt::of(&answer), CutOffAt::Answer);
        let call = vec![tool_part("write")];
        assert_eq!(CutOffAt::of(&call), CutOffAt::ToolCall("write"));
        assert_eq!(
            output_limit_feedback(CutOffAt::ToolCall("write"), Some(8192)),
            "Your previous response was discarded because it reached the output token limit after 8192 tokens. It stopped inside the arguments of a `write` call, so no tool ran. Split long content or edits into several smaller tool calls."
        );
    }

    #[test]
    fn output_limit_retry_is_bounded_and_configurable() {
        let cfg = OutputLimitRecoveryConfig::default();
        assert!(output_limit_allows_retry(&cfg, 0));
        assert!(output_limit_allows_retry(&cfg, 5));
        assert!(!output_limit_allows_retry(&cfg, 6));
        assert!(!output_limit_allows_retry(
            &OutputLimitRecoveryConfig {
                enabled: false,
                max_retries: 6
            },
            0
        ));
    }

    const TOOLS: [&str; 3] = ["todo", "bash", "read_file"];

    fn found_text(text: &str) -> Option<TextToolCall> {
        find_text_tool_call(&[text_part(text)], false, TOOLS)
    }

    #[test]
    fn text_call_tags_json_and_glued_names_are_detected() {
        assert_eq!(
            found_text(
                "Let me set up a task list.\n<tool_call>\n{\"name\": \"todo\", \"arguments\": {\"todos\": []}}\n</tool_call>"
            ),
            Some(TextToolCall::Named("todo".into()))
        );
        assert_eq!(
            found_text(
                "<tool_call>\n{\"name\": \"ls /app/src\", \"workdir\": \"/app\"}}\n</tool_call>"
            ),
            Some(TextToolCall::Unnamed)
        );
        assert_eq!(found_text("[TOOL_CALLS]"), Some(TextToolCall::Unnamed));
        assert_eq!(
            found_text("Let me look.bash{\"command\": \"ls /app\"}"),
            Some(TextToolCall::Named("bash".into()))
        );
        assert_eq!(
            found_text("read_file[ARGS]{ \"path\": \"a.txt\"}"),
            Some(TextToolCall::Named("read_file".into()))
        );
        assert_eq!(
            found_text("{\"name\": \"bash\", \"parameters\": {\"command\": \"ls\"}}"),
            Some(TextToolCall::Named("bash".into()))
        );
        assert_eq!(found_text("Use my_bash{\"command\": \"ls\"}"), None);
        assert_eq!(
            found_text("The record is {\"name\": \"bash\", \"size\": 3}."),
            None
        );
    }

    #[test]
    fn code_examples_and_reasoning_are_excluded() {
        let call = "{\"name\": \"bash\", \"arguments\": {}}";
        for text in [
            "Wrap calls as `<tool_call>` tags.".to_string(),
            "Use ``<tool_call>`` tags.".to_string(),
            format!("Example:\n```json\n{call}\n```\nDone."),
            format!("Example:\n~~~json\n{call}\n~~~\nDone."),
            format!("````md\n```json\n{call}\n```\n````"),
            "Unclosed:\n```\n<tool_call>".to_string(),
        ] {
            assert_eq!(found_text(&text), None, "{text}");
        }
        let reasoning_only = [
            Part::Reasoning {
                id: id::ascending(Prefix::Part),
                session_id: "s".into(),
                message_id: "m".into(),
                text: "<tool_call>{\"name\": \"bash\"}".into(),
                opaque_id: None,
                encrypted_content: None,
            },
            text_part("All tests pass."),
        ];
        assert_eq!(find_text_tool_call(&reasoning_only, false, TOOLS), None);
    }

    #[test]
    fn structured_calls_or_no_tools_suppress_text_detection() {
        assert_eq!(
            find_text_tool_call(&[text_part("<tool_call>{\"name\": \"bash\"}")], true, TOOLS),
            None
        );
        assert_eq!(
            find_text_tool_call(&[text_part("Templates use <tool_call> tags.")], false, []),
            None
        );
        assert!(text_tool_call_feedback(&TextToolCall::Unnamed).starts_with(
            "Your previous response was discarded because it contained a tool call written as text"
        ));
    }
}
