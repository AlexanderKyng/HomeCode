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

    let mut kept = Vec::new();
    let mut bytes = 0usize;
    for line in lines.iter().take(max_lines) {
        let add = line.len() + usize::from(!kept.is_empty());
        if bytes + add > max_bytes && !kept.is_empty() {
            break;
        }
        kept.push(*line);
        bytes += add;
    }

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

    let preview = kept.join("\n");
    let notice = match &overflow_path {
        Some(p) => format!(
            "\n\n[Output truncated: showed {}/{} lines ({} bytes total). Full output saved to {p}]",
            kept.len(),
            lines.len(),
            text.len()
        ),
        None => format!(
            "\n\n[Output truncated: showed {}/{} lines ({} bytes total)]",
            kept.len(),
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
