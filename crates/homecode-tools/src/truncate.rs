use std::fs;
use std::path::Path;

use homecode_core::id::{self, Prefix};

pub const DEFAULT_MAX_LINES: usize = 2000;
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;

pub struct TruncateResult {
    pub content: String,
    pub truncated: bool,
    pub output_path: Option<String>,
}

pub fn truncate_output(
    text: &str,
    overflow_dir: &Path,
    max_lines: usize,
    max_bytes: usize,
) -> TruncateResult {
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.len() <= max_lines && text.len() <= max_bytes {
        return TruncateResult {
            content: text.to_string(),
            truncated: false,
            output_path: None,
        };
    }

    // Keep the start and the end of the result, with an explicit omission
    // marker, instead of only the first lines: failures and diagnostics often
    // sit at the end of a command's output.
    let mut head: Vec<&str> = Vec::new();
    let mut tail: Vec<&str> = Vec::new();
    let mut bytes = 0usize;
    let half_bytes = max_bytes / 2;
    for line in lines.iter().take(max_lines) {
        let add = line.len() + usize::from(!head.is_empty());
        if bytes + add > half_bytes && !head.is_empty() {
            break;
        }
        head.push(line);
        bytes += add;
    }
    let mut tail_bytes = 0usize;
    for line in lines.iter().rev().take(max_lines) {
        if head.len() + tail.len() >= max_lines {
            break;
        }
        if tail.iter().any(|existing| std::ptr::eq(*existing, *line)) {
            break;
        }
        let add = line.len() + usize::from(!tail.is_empty());
        if tail_bytes + add > max_bytes.saturating_sub(bytes) {
            break;
        }
        tail.push(line);
        tail_bytes += add;
    }
    tail.reverse();
    let omitted_lines = lines.len().saturating_sub(head.len() + tail.len());

    let overflow_path = if fs::create_dir_all(overflow_dir).is_ok() {
        let file = overflow_dir.join(format!("{}.txt", id::ascending(Prefix::Tool)));
        if fs::write(&file, text).is_ok() {
            Some(file.display().to_string())
        } else {
            None
        }
    } else {
        None
    };

    let preview = if tail.is_empty() {
        head.join("\n")
    } else {
        format!(
            "{}\n[... {omitted_lines} lines omitted ...]\n{}",
            head.join("\n"),
            tail.join("\n")
        )
    };
    let notice = match &overflow_path {
        Some(p) => format!(
            "\n\n[Output truncated: showed {}/{} lines ({} bytes total). Full output saved to {p}]",
            head.len() + tail.len(),
            lines.len(),
            text.len()
        ),
        None => format!(
            "\n\n[Output truncated: showed {}/{} lines ({} bytes total)]",
            head.len() + tail.len(),
            lines.len(),
            text.len()
        ),
    };

    TruncateResult {
        content: format!("{preview}{notice}"),
        truncated: true,
        output_path: overflow_path,
    }
}
