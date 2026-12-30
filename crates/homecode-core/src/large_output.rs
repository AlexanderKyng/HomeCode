//! Head + tail preservation and filesystem spill for oversized tool results.
//! Ported from Mistral Vibe's `large_output` policy (4,000-token trigger,
//! 2,000-token visible excerpt, full output saved for retrieval).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use serde_json::Value;

use crate::config::LargeOutputConfig;

const CHARACTERS_PER_TOKEN: usize = 4;
const HARD_INLINE_TOKEN_LIMIT: usize = 25_000;

pub const SAVED_TO: &str = "Remember: The full content was saved to ";
pub const SAVED_OPENING: &str = "The tool output is large. To preserve your context window, it was saved to the file system under ";
const FAILED_SAVE_TO: &str = ", but saving it to ";
const FAILED_SAVE_END: &str = " failed.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LargeOutputOutcome {
    pub output: String,
    pub truncated: bool,
    pub saved_path: Option<String>,
    pub omitted_chars: usize,
}

pub fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

pub fn estimate_tokens(text: &str) -> u64 {
    (utf16_len(text) as u64).div_ceil(CHARACTERS_PER_TOKEN as u64)
}

pub fn max_chars(cfg: &LargeOutputConfig) -> usize {
    (cfg.max_output_tokens.max(1) as usize).saturating_mul(CHARACTERS_PER_TOKEN)
}

pub fn visible_chars(cfg: &LargeOutputConfig) -> usize {
    (cfg.model_visible_output_tokens.max(1) as usize)
        .min(cfg.max_output_tokens.max(1) as usize)
        .saturating_mul(CHARACTERS_PER_TOKEN)
}

fn hard_limit_chars(cfg: &LargeOutputConfig) -> usize {
    (cfg.hard_inline_tokens
        .min(HARD_INLINE_TOKEN_LIMIT as u32)
        .max(1) as usize)
        .saturating_mul(CHARACTERS_PER_TOKEN)
}

/// Apply the large-output policy to one tool result.
///
/// `session_dir` is a private per-session directory; the saved file is written
/// with owner-only permissions on Unix and capped by `max_saved_bytes`.
pub fn apply_large_output(
    text: &str,
    tool_name: &str,
    call_id: &str,
    session_dir: &Path,
    cfg: &LargeOutputConfig,
) -> LargeOutputOutcome {
    if !cfg.enabled {
        return LargeOutputOutcome {
            output: text.to_string(),
            truncated: false,
            saved_path: None,
            omitted_chars: 0,
        };
    }
    let length = utf16_len(text);
    let max = max_chars(cfg);
    if length <= max {
        return LargeOutputOutcome {
            output: text.to_string(),
            truncated: false,
            saved_path: None,
            omitted_chars: 0,
        };
    }

    let relative = format!(
        "tool-results/{}-{}.txt",
        encode_path_segment(tool_name),
        encode_path_segment(call_id)
    );
    let absolute = session_dir.join(&relative);
    let saved = save_private(&absolute, text, cfg.max_saved_bytes);
    match saved {
        Ok(()) => {
            let visible = visible_chars(cfg);
            let excerpt = excerpt(text, visible);
            let omitted = length.saturating_sub(utf16_len(&excerpt));
            let path = absolute.display().to_string();
            let message = [
                format!(
                    "<system>{SAVED_OPENING}{path}.\nOutput size: {length} characters\nMax size before saving: {max} characters\nThe excerpt below keeps about {visible} characters of the tool response: the start and end of each long text field, or of the whole response, with the middle omitted.</system>"
                ),
                format!("<truncated-output>\n{excerpt}\n</truncated-output>"),
                format!(
                    "<system>{SAVED_TO}{path}.\nTo see an omitted part, extract the field you need with `jq` and search or slice it with `grep`, or page through the file with `read` using `offset` and `limit`.</system>"
                ),
            ]
            .join("\n");
            LargeOutputOutcome {
                output: message,
                truncated: true,
                saved_path: Some(path),
                omitted_chars: omitted,
            }
        }
        Err(err) => {
            let hard = hard_limit_chars(cfg);
            if length <= hard {
                return LargeOutputOutcome {
                    output: text.to_string(),
                    truncated: false,
                    saved_path: None,
                    omitted_chars: 0,
                };
            }
            let excerpt = excerpt(text, hard);
            let omitted = length.saturating_sub(utf16_len(&excerpt));
            let message = [
                format!(
                    "<system>The {tool_name} tool output was too large ({length} characters, filesystem threshold is {max}), but saving it to {} failed ({err}).\nThe output also exceeds the hard inline safety limit of {hard} characters. The excerpt below keeps about {hard} characters, with the middle omitted.</system>",
                    absolute.display()
                ),
                format!("<truncated-output>\n{excerpt}\n</truncated-output>"),
                "<system>Recovery: Retry the tool with narrower parameters, or ask for a summarized/filtered result. The full content was not saved.</system>"
                    .to_string(),
            ]
            .join("\n");
            LargeOutputOutcome {
                output: message,
                truncated: true,
                saved_path: None,
                omitted_chars: omitted,
            }
        }
    }
}

/// Prune an old tool result while keeping its start, end, and saved-file
/// reference. Used instead of dropping diagnostics and failure details.
pub fn prune_tool_output(text: &str, keep_tokens: u32) -> String {
    let len = utf16_len(text);
    let cap = (keep_tokens.max(64) as usize).saturating_mul(CHARACTERS_PER_TOKEN);
    if len <= cap {
        return text.to_string();
    }
    let cut = excerpt(text, cap);
    let omitted = len.saturating_sub(utf16_len(&cut));
    format!("{cut}\n[pruned {omitted} characters from earlier step; start and end kept]")
}

fn save_private(path: &Path, text: &str, max_bytes: u64) -> Result<(), String> {
    if text.len() as u64 > max_bytes {
        return Err(format!(
            "output size {} bytes exceeds the storage limit of {max_bytes} bytes",
            text.len()
        ));
    }
    let parent = path.parent().ok_or("invalid output path")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        if let Some(grand) = parent.parent() {
            let _ = fs::set_permissions(grand, fs::Permissions::from_mode(0o700));
        }
    }
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| e.to_string())?;
    file.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn encode_path_segment(value: &str) -> String {
    let mut result = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            result.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            write!(&mut result, "%{byte:02X}").expect("writing to a String cannot fail");
        }
    }
    result
}

/// The file a saved tool output was written to, read back from the receipt.
pub fn saved_output_path(text: &str) -> Option<&str> {
    let start = text.rfind(SAVED_TO)? + SAVED_TO.len();
    let length = text[start..].find(".\n")?;
    Some(&text[start..start + length]).filter(|path| !path.is_empty())
}

fn receipt_path(text: &str) -> Option<&str> {
    let first_line = text.strip_prefix("<system>")?.split('\n').next()?;
    let path = match first_line.strip_prefix(SAVED_OPENING) {
        Some(rest) => rest.strip_suffix('.')?,
        None => first_line
            .split_once(FAILED_SAVE_TO)?
            .1
            .strip_suffix(FAILED_SAVE_END)?,
    };
    Some(path).filter(|path| !path.is_empty())
}

/// Whether two tool results read the same to the model. Saved receipts differ
/// only by their own file path and still compare equal.
pub fn same_for_the_model(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (Some(a_path), Some(b_path)) = (receipt_path(a), receipt_path(b)) else {
        return false;
    };
    a.split(a_path).eq(b.split(b_path))
}

/// Shortens text to about `limit` UTF-16 units, keeping head and tail. Long
/// string fields of a JSON document are cut first so short fields stay whole.
pub fn excerpt(serialized: &str, limit: usize) -> String {
    let length = utf16_len(serialized);
    if length <= limit {
        return serialized.to_string();
    }
    serde_json::from_str::<Value>(serialized)
        .ok()
        .and_then(|value| excerpt_string_values(&value, limit))
        .unwrap_or_else(|| cut_middle(serialized, length, limit))
}

fn excerpt_string_values(value: &Value, limit: usize) -> Option<String> {
    let mut lengths = Vec::new();
    collect_string_lengths(value, &mut lengths);
    let longest = lengths.iter().copied().max()?;
    let render = |cap: usize| {
        serde_json::to_string_pretty(&cap_string_values(value, &lengths, cap, &mut 0))
            .expect("JSON values serialize")
    };
    let mut fitting = render(0);
    if utf16_len(&fitting) > limit {
        return None;
    }
    let (mut low, mut high) = (0, longest);
    while low < high {
        let cap = low + (high - low).div_ceil(2);
        let candidate = render(cap);
        if utf16_len(&candidate) <= limit {
            low = cap;
            fitting = candidate;
        } else {
            high = cap - 1;
        }
    }
    Some(fitting)
}

fn collect_string_lengths(value: &Value, lengths: &mut Vec<usize>) {
    match value {
        Value::String(text) => lengths.push(utf16_len(text)),
        Value::Array(values) => values
            .iter()
            .for_each(|value| collect_string_lengths(value, lengths)),
        Value::Object(fields) => fields
            .values()
            .for_each(|value| collect_string_lengths(value, lengths)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn cap_string_values(value: &Value, lengths: &[usize], cap: usize, next: &mut usize) -> Value {
    match value {
        Value::String(text) => {
            let length = lengths[*next];
            *next += 1;
            Value::String(cut_middle(text, length, cap))
        }
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|value| cap_string_values(value, lengths, cap, next))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), cap_string_values(value, lengths, cap, next)))
                .collect(),
        ),
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
    }
}

pub fn cut_middle(text: &str, length: usize, cap: usize) -> String {
    if length <= cap {
        return text.to_string();
    }
    let head = take_utf16_prefix(text, cap.div_ceil(2));
    let tail = take_utf16_suffix(text, cap - utf16_len(head));
    let omitted = length - utf16_len(head) - utf16_len(tail);
    let marker = format!("\n[... {omitted} characters omitted ...]\n");
    if cap + utf16_len(&marker) >= length {
        return text.to_string();
    }
    format!("{head}{marker}{tail}")
}

fn take_utf16_prefix(value: &str, limit: usize) -> &str {
    if utf16_len(value) <= limit {
        return value;
    }
    let mut used = 0;
    let mut end = 0;
    for (index, character) in value.char_indices() {
        let next = character.len_utf16();
        if used + next > limit {
            break;
        }
        used += next;
        end = index + character.len_utf8();
    }
    &value[..end]
}

fn take_utf16_suffix(value: &str, limit: usize) -> &str {
    let mut used = 0;
    let mut start = value.len();
    for (index, character) in value.char_indices().rev() {
        let next = character.len_utf16();
        if used + next > limit {
            break;
        }
        used += next;
        start = index;
    }
    &value[start..]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn excerpt_keeps_head_and_tail_of_long_text_and_unicode() {
        let text = format!(
            "{}{}{}",
            "a".repeat(5000),
            "#".repeat(5000),
            "z".repeat(5000)
        );
        let cut = excerpt(&text, 2000);
        assert!(utf16_len(&cut) <= 2000 + 64);
        assert!(cut.starts_with("aaaa"));
        assert!(cut.ends_with("zzzz"));
        assert!(cut.contains("characters omitted"));

        let emoji = "😀".repeat(1000);
        let cut = cut_middle(&emoji, utf16_len(&emoji), 100);
        assert!(cut.starts_with('😀'));
        assert!(cut.ends_with('😀'));
        assert!(!cut.contains('\u{FFFD}'));
    }

    #[test]
    fn excerpt_cuts_long_json_string_fields_first() {
        let serialized = serde_json::to_string_pretty(&json!({
            "command": "make test",
            "stdout": format!("{}{}{}", "a".repeat(5000), "#".repeat(5000), "z".repeat(5000)),
            "returncode": 2,
            "was_truncated": false,
        }))
        .unwrap();
        let cut = excerpt(&serialized, 2000);
        let value: Value = serde_json::from_str(&cut).unwrap();
        assert_eq!(value["command"], "make test");
        assert_eq!(value["returncode"], 2);
        assert_eq!(value["was_truncated"], false);
        let stdout = value["stdout"].as_str().unwrap();
        assert!(stdout.starts_with("aaaa"));
        assert!(stdout.ends_with("zzzz"));
    }

    #[test]
    fn large_output_saves_full_text_and_references_it() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = LargeOutputConfig {
            max_output_tokens: 4_000,
            model_visible_output_tokens: 2_000,
            ..Default::default()
        };
        let text = format!("start\n{}\nend-failure", "x".repeat(100_000));
        let out = apply_large_output(&text, "bash", "call_1", dir.path(), &cfg);
        assert!(out.truncated);
        let path = out.saved_path.unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert!(out.output.contains("start"));
        assert!(out.output.contains("end-failure"));
        assert!(out.output.contains("characters omitted"));
        assert!(out.output.contains(&path));
        assert_eq!(saved_output_path(&out.output), Some(path.as_str()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn prune_keeps_start_end_and_saved_file_reference() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = LargeOutputConfig::default();
        let text = format!("FIRST-LINE\n{}\nFINAL ERROR: boom", "x".repeat(40_000));
        let out = apply_large_output(&text, "bash", "c1", dir.path(), &cfg);
        let pruned = prune_tool_output(&out.output, 500);
        assert!(pruned.contains("FIRST-LINE"));
        assert!(pruned.contains("FINAL ERROR: boom"));
        assert!(pruned.contains(&out.saved_path.unwrap()));
        assert!(pruned.contains("pruned"));
    }

    #[test]
    fn storage_limit_failure_is_reported_without_dropping_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = LargeOutputConfig {
            max_output_tokens: 100,
            model_visible_output_tokens: 50,
            max_saved_bytes: 1000,
            hard_inline_tokens: 50,
            ..Default::default()
        };
        let text = format!("begin-{}---end", "y".repeat(5000));
        let out = apply_large_output(&text, "bash", "c2", dir.path(), &cfg);
        assert!(out.truncated);
        assert!(out.saved_path.is_none());
        assert!(out.output.contains("failed"));
        assert!(out.output.contains("begin-"));
        assert!(out.output.contains("---end"));
    }

    #[test]
    fn receipts_compare_without_their_own_path() {
        let a = "<system>The tool output is large. To preserve your context window, it was saved to the file system under /a/x.txt.\nOutput size: 2\nx</system>";
        let b = "<system>The tool output is large. To preserve your context window, it was saved to the file system under /b/y.txt.\nOutput size: 2\nx</system>";
        assert!(same_for_the_model(a, b));
        assert!(!same_for_the_model(a, "other"));
    }
}
