use std::path::Path;

use async_trait::async_trait;
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::hash::{self, hash_line};
use crate::tool::{Tool, ToolAttachment, ToolContext, ToolOutput};

const DEFAULT_READ_LIMIT: usize = 2000;
const SAMPLE_BYTES: usize = 4096;
const MAX_BYTES: usize = 50 * 1024;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadArgs {
    file_path: String,
    #[serde(default = "default_offset")]
    offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default = "default_true")]
    hash_lines: bool,
    #[serde(default)]
    anchor_hash: Option<String>,
}

fn default_offset() -> usize {
    1
}
fn default_limit() -> usize {
    DEFAULT_READ_LIMIT
}
fn default_true() -> bool {
    true
}

pub struct ReadTool;

#[async_trait]
impl Tool for ReadTool {
    fn id(&self) -> &'static str {
        "read"
    }

    fn description(&self) -> String {
        "Read a file or list a directory. Outputs line numbers and FNV-1a hashes (`line|hash| content`) for conflict-free `edit` calls, or detects images/PDFs as attachments.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "filePath": { "type": "string", "description": "Absolute or workspace-relative path to the file or directory" },
                "offset": { "type": "integer", "minimum": 1, "description": "1-based line number to start reading from (default: 1)" },
                "limit": { "type": "integer", "minimum": 1, "description": "Maximum number of lines to read (default: 2000)" },
                "hashLines": { "type": "boolean", "description": "Include line|hash| prefixes (default: true)" },
                "anchorHash": { "type": "string", "description": "Optional hash anchor to center reading around after a hash mismatch" }
            },
            "required": ["filePath"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: ReadArgs =
            serde_json::from_value(args).map_err(|e| format!("Invalid read parameters: {e}"))?;
        let target = ctx.resolve_path(&params.file_path);
        ctx.assert_yolo_path_allowed(&target)?;

        if let Err(err) = ctx.assert_in_workspace(&target) {
            ctx.ask_permission(
                "external_directory",
                vec![target.display().to_string()],
                vec![target.parent().unwrap_or(&target).display().to_string()],
                json!({ "filePath": target.display().to_string(), "reason": err }),
            )
            .await?;
        }

        ctx.ask_permission(
            "read",
            vec![target.display().to_string()],
            vec!["*".to_string()],
            json!({ "filePath": target.display().to_string() }),
        )
        .await?;

        let meta = match tokio::fs::metadata(&target).await {
            Ok(m) => Some(m),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(format!("Cannot read '{}': {e}", target.display()));
            }
        };

        let Some(meta) = meta else {
            return Err(miss_suggestion(&target).await);
        };

        if meta.is_dir() {
            return read_directory(&target, params.offset, params.limit).await;
        }

        if let Some(mime) = detect_media_mime(&target) {
            let bytes = tokio::fs::read(&target)
                .await
                .map_err(|e| format!("Failed to read media '{}': {e}", target.display()))?;
            if mime.starts_with("image/") {
                let max_bytes = ctx.config.vision.max_image_bytes.max(1) as usize;
                if bytes.len() > max_bytes {
                    return Err(format!(
                        "Image '{}' is too large ({} bytes; limit {max_bytes}). Resize or compress it before reading, or raise vision.max_image_bytes.",
                        target.display(),
                        bytes.len()
                    ));
                }
            }
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let url = format!("data:{mime};base64,{b64}");
            let name = target.file_name().map(|s| s.to_string_lossy().to_string());
            return Ok(ToolOutput {
                title: target.display().to_string(),
                output: format!("Read media file ({mime}, {} bytes).", bytes.len()),
                metadata: Default::default(),
                attachments: vec![ToolAttachment {
                    mime: mime.to_string(),
                    url,
                    filename: name,
                }],
            });
        }

        let raw_bytes = tokio::fs::read(&target)
            .await
            .map_err(|e| format!("Failed to read '{}': {e}", target.display()))?;
        if is_binary_file(&target, &raw_bytes[..raw_bytes.len().min(SAMPLE_BYTES)]) {
            return Err(format!("Cannot read binary file '{}'", target.display()));
        }

        let content = String::from_utf8_lossy(&raw_bytes).into_owned();
        // Split like TS `split(/\r?\n/)`: LF or CRLF terminated lines.
        let all_lines: Vec<&str> = content.split('\n').collect();
        let all_lines: Vec<&str> = all_lines
            .into_iter()
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect();

        // Resolve anchorHash to a line number if provided (TS parity: error
        // with nearby candidate hashes when the anchor is not found).
        let resolved_offset = if let Some(anchor) = &params.anchor_hash {
            let mut candidates: Vec<(usize, String)> = Vec::new();
            let mut found = None;
            for (i, l) in all_lines.iter().enumerate() {
                let h = hash_line(l);
                if h == *anchor {
                    found = Some(i + 1);
                    break;
                }
                candidates.push((i + 1, h));
                if candidates.len() > 20 {
                    candidates.remove(0);
                }
            }
            match found {
                Some(line) => line,
                None => {
                    let nearby = candidates
                        .iter()
                        .rev()
                        .take(5)
                        .map(|(line, h)| format!("  Line {line}: {h}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    return Err(format!(
                        "Hash \"{anchor}\" not found in file. Last scanned lines:\n{nearby}"
                    ));
                }
            }
        } else {
            params.offset.max(1)
        };

        let total = all_lines.len();
        if resolved_offset > total && !(total == 0 && resolved_offset == 1) {
            return Err(format!(
                "Offset {resolved_offset} is out of range for this file ({total} lines)"
            ));
        }

        // Mirror TS `lines()`: per-line UTF-16 truncation, limit and 50 KB cap
        // applied in BOTH hash and plain modes.
        let start_idx = resolved_offset.saturating_sub(1);
        let mut raw: Vec<String> = Vec::new();
        let mut bytes = 0usize;
        let mut cut = false;
        let mut more = false;
        for line in all_lines.iter().skip(start_idx) {
            if raw.len() >= params.limit.max(1) {
                more = true;
                continue;
            }
            let (display, _) = hash::truncate_line_utf16(line, hash::MAX_LINE_LENGTH);
            let size = display.len() + usize::from(!raw.is_empty());
            if bytes + size > MAX_BYTES {
                cut = true;
                more = true;
                break;
            }
            bytes += size;
            raw.push(display);
        }

        let mut output = String::from("<content>\n");
        if params.anchor_hash.is_some() {
            output.push_str(&format!(
                "(Reading from hash \"{}\" at line {})\n",
                params.anchor_hash.as_deref().unwrap_or(""),
                resolved_offset
            ));
        }
        for (i, line) in raw.iter().enumerate() {
            let line_number = resolved_offset + i;
            if params.hash_lines {
                let clean = line
                    .strip_suffix(hash::MAX_LINE_SUFFIX)
                    .unwrap_or(line.as_str());
                let hash = hash_line(clean);
                output.push_str(&format!("{line_number}|{hash}| {line}"));
            } else {
                output.push_str(&format!("{line_number}: {line}"));
            }
            if i + 1 < raw.len() {
                output.push('\n');
            }
        }
        let last = if raw.is_empty() {
            resolved_offset.saturating_sub(1)
        } else {
            resolved_offset + raw.len() - 1
        };
        let next = last + 1;
        if cut {
            output.push_str(&format!(
                "\n\n(Output capped at 50 KB. Showing lines {resolved_offset}-{last}. Use offset={next} to continue.)"
            ));
        } else if more {
            output.push_str(&format!(
                "\n\n(Showing lines {resolved_offset}-{last} of {total}. Use offset={next} to continue.)"
            ));
        } else {
            output.push_str(&format!("\n\n(End of file - total {total} lines)"));
        }
        output.push_str("\n</content>");

        Ok(ToolOutput {
            title: target.display().to_string(),
            output,
            ..Default::default()
        })
    }
}

/// TS `ReadTool.miss`: suggest similarly-named entries in the parent dir.
async fn miss_suggestion(target: &Path) -> String {
    let dir = target
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| Path::new(".").to_path_buf());
    let base = target
        .file_name()
        .map(|b| b.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut items: Vec<String> = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.contains(&base) || base.contains(&name) {
                items.push(entry.path().display().to_string());
            }
            if items.len() >= 3 {
                break;
            }
        }
    }
    if items.is_empty() {
        format!("File not found: {}", target.display())
    } else {
        format!(
            "File not found: {}\n\nDid you mean one of these?\n{}",
            target.display(),
            items.join("\n")
        )
    }
}

async fn read_directory(dir: &Path, offset: usize, limit: usize) -> Result<ToolOutput, String> {
    let mut rd = tokio::fs::read_dir(dir)
        .await
        .map_err(|e| format!("Failed to read dir '{}': {e}", dir.display()))?;
    let mut entries = Vec::new();
    while let Some(entry) = rd
        .next_entry()
        .await
        .map_err(|e| format!("Failed to read dir '{}': {e}", dir.display()))?
    {
        let name = entry.file_name().to_string_lossy().to_string();
        // TS resolves symlinks: a link to a directory is shown with a slash.
        let is_dir = match tokio::fs::metadata(entry.path()).await {
            Ok(m) => m.is_dir(),
            Err(_) => entry.path().is_dir(),
        };
        entries.push(if is_dir { format!("{name}/") } else { name });
    }
    entries.sort();
    let total = entries.len();
    let start = offset.saturating_sub(1).min(total);
    let end = (start + limit.max(1)).min(total);
    let sliced = &entries[start..end];
    let truncated = start + sliced.len() < total;
    let mut output = if sliced.is_empty() {
        "(empty directory)".to_string()
    } else {
        sliced.join("\n")
    };
    if truncated {
        output.push_str(&format!(
            "\n(Showing {} of {total} entries. Use 'offset' parameter to read beyond entry {})",
            sliced.len(),
            offset + sliced.len()
        ));
    } else {
        output.push_str(&format!("\n({total} entries)"));
    }
    Ok(ToolOutput {
        title: dir.display().to_string(),
        output,
        ..Default::default()
    })
}

/// TS `isBinaryFile`: extension blacklist, then NUL or >30% non-printable
/// bytes in the sample.
fn is_binary_file(path: &Path, sample: &[u8]) -> bool {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(
        ext.as_str(),
        "zip"
            | "tar"
            | "gz"
            | "exe"
            | "dll"
            | "so"
            | "class"
            | "jar"
            | "war"
            | "7z"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "bin"
            | "dat"
            | "obj"
            | "o"
            | "a"
            | "lib"
            | "wasm"
            | "pyc"
            | "pyo"
    ) {
        return true;
    }
    if sample.is_empty() {
        return false;
    }
    let mut non_printable = 0usize;
    for &b in sample {
        if b == 0 {
            return true;
        }
        if b < 9 || (b > 13 && b < 32) {
            non_printable += 1;
        }
    }
    non_printable as f64 / sample.len() as f64 > 0.3
}

fn detect_media_mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "pdf" => Some("application/pdf"),
        _ => None,
    }
}
