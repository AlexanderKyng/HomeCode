use std::fs;
use std::path::Path;

use async_trait::async_trait;
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::hash::{self, hash_line};
use crate::tool::{Tool, ToolAttachment, ToolContext, ToolOutput};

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
    2000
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

        let meta = fs::metadata(&target)
            .map_err(|e| format!("Cannot read '{}': {e}", target.display()))?;

        if meta.is_dir() {
            return read_directory(&target, params.offset, params.limit);
        }

        if let Some(mime) = detect_media_mime(&target) {
            let bytes = fs::read(&target)
                .map_err(|e| format!("Failed to read media '{}': {e}", target.display()))?;
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let url = format!("data:{mime};base64,{b64}");
            let name = target
                .file_name()
                .map(|s| s.to_string_lossy().to_string());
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

        let raw_bytes = fs::read(&target)
            .map_err(|e| format!("Failed to read '{}': {e}", target.display()))?;
        if raw_bytes.iter().take(8192).any(|&b| b == 0) {
            return Err(format!("Cannot read binary file '{}'", target.display()));
        }

        let content = String::from_utf8_lossy(&raw_bytes);
        let all_lines: Vec<&str> = content.split('\n').collect();

        let start_line = if let Some(anchor) = &params.anchor_hash {
            all_lines
                .iter()
                .position(|l| hash_line(l) == *anchor)
                .map(|idx| idx.saturating_sub(10) + 1)
                .unwrap_or(params.offset.max(1))
        } else {
            params.offset.max(1)
        };

        let start_idx = start_line.saturating_sub(1).min(all_lines.len());
        let end_idx = (start_idx + params.limit.max(1)).min(all_lines.len());
        let slice = all_lines[start_idx..end_idx].join("\n");

        let output = if params.hash_lines {
            hash::format_hashed_lines(&slice, start_line).output
        } else {
            let numbered: Vec<String> = all_lines[start_idx..end_idx]
                .iter()
                .enumerate()
                .map(|(i, l)| format!("{}: {}", start_line + i, l.strip_suffix('\r').unwrap_or(l)))
                .collect();
            format!("<content>\n{}\n</content>", numbered.join("\n"))
        };

        Ok(ToolOutput {
            title: target.display().to_string(),
            output,
            ..Default::default()
        })
    }
}

fn read_directory(dir: &Path, offset: usize, limit: usize) -> Result<ToolOutput, String> {
    let mut entries = Vec::new();
    let rd = fs::read_dir(dir).map_err(|e| format!("Failed to read dir '{}': {e}", dir.display()))?;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let suffix = if entry.path().is_dir() { "/" } else { "" };
        entries.push(format!("{name}{suffix}"));
    }
    entries.sort();
    let start = offset.saturating_sub(1).min(entries.len());
    let end = (start + limit.max(1)).min(entries.len());
    let output = entries[start..end].join("\n");
    Ok(ToolOutput {
        title: dir.display().to_string(),
        output: if output.is_empty() {
            "(empty directory)".to_string()
        } else {
            output
        },
        ..Default::default()
    })
}

fn detect_media_mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        "pdf" => Some("application/pdf"),
        _ => None,
    }
}
