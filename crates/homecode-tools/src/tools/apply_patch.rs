use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use async_trait::async_trait;
use homecode_core::bus::BusEvent;
use serde::Deserialize;
use serde_json::{Value, json};
use similar::TextDiff;

use crate::hash;
use crate::tool::{Tool, ToolContext, ToolOutput};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyPatchArgs {
    patch_text: String,
}

#[derive(Debug, PartialEq)]
enum Hunk {
    Add {
        path: String,
        contents: String,
    },
    Delete {
        path: String,
    },
    Update {
        path: String,
        move_path: Option<String>,
        chunks: Vec<UpdateChunk>,
    },
}

#[derive(Debug, PartialEq)]
struct UpdateChunk {
    old_lines: Vec<String>,
    new_lines: Vec<String>,
}

pub struct ApplyPatchTool;

#[async_trait]
impl Tool for ApplyPatchTool {
    fn id(&self) -> &'static str {
        "apply_patch"
    }

    fn description(&self) -> String {
        "Apply a structured multi-file patch (`*** Begin Patch` ... `*** End Patch` with Add/Delete/Update/Move hunks).".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "patchText": { "type": "string", "description": "Full Codex-style patch text starting with `*** Begin Patch` and ending with `*** End Patch`" }
            },
            "required": ["patchText"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: ApplyPatchArgs = serde_json::from_value(args)
            .map_err(|e| format!("Invalid apply_patch parameters: {e}"))?;
        let hunks = parse_patch(&params.patch_text)?;

        struct PreparedWrite {
            src: PathBuf,
            dst: PathBuf,
            delete_only: bool,
            new_content: String,
            diff: String,
        }

        let mut prepared = Vec::new();
        let mut affected_paths = Vec::new();
        let mut combined_diff = String::new();

        for hunk in hunks {
            match hunk {
                Hunk::Add { path, contents } => {
                    let dst = ctx.resolve_path(&path);
                    ctx.assert_yolo_path_allowed(&dst)?;
                    if let Err(err) = ctx.assert_in_workspace(&dst) {
                        ctx.ask_permission(
                            "external_directory",
                            vec![dst.display().to_string()],
                            vec![dst.parent().unwrap_or(&dst).display().to_string()],
                            json!({ "filePath": dst.display().to_string(), "reason": err }),
                        )
                        .await?;
                    }
                    let diff = TextDiff::from_lines("", &contents)
                        .unified_diff()
                        .header("/dev/null", &dst.display().to_string())
                        .to_string();
                    combined_diff.push_str(&diff);
                    affected_paths.push(dst.display().to_string());
                    prepared.push(PreparedWrite {
                        src: dst.clone(),
                        dst,
                        delete_only: false,
                        new_content: contents,
                        diff,
                    });
                }
                Hunk::Delete { path } => {
                    let src = ctx.resolve_path(&path);
                    ctx.assert_yolo_path_allowed(&src)?;
                    let old = fs::read_to_string(&src)
                        .map_err(|e| format!("Cannot delete '{}': {e}", src.display()))?;
                    let diff = TextDiff::from_lines(old.as_str(), "")
                        .unified_diff()
                        .header(&src.display().to_string(), "/dev/null")
                        .to_string();
                    combined_diff.push_str(&diff);
                    affected_paths.push(src.display().to_string());
                    prepared.push(PreparedWrite {
                        src: src.clone(),
                        dst: src,
                        delete_only: true,
                        new_content: String::new(),
                        diff,
                    });
                }
                Hunk::Update {
                    path,
                    move_path,
                    chunks,
                } => {
                    let src = ctx.resolve_path(&path);
                    ctx.assert_yolo_path_allowed(&src)?;
                    let dst = move_path
                        .as_deref()
                        .map(|p| ctx.resolve_path(p))
                        .unwrap_or_else(|| src.clone());
                    ctx.assert_yolo_path_allowed(&dst)?;
                    let old = fs::read_to_string(&src)
                        .map_err(|e| format!("Cannot update '{}': {e}", src.display()))?;
                    let uses_crlf = old.contains("\r\n");
                    let old_lf = old.replace("\r\n", "\n");
                    let next_lf = apply_chunks(&old_lf, &chunks, &src.display().to_string())?;
                    let final_content = if uses_crlf {
                        next_lf.replace('\n', "\r\n")
                    } else {
                        next_lf
                    };
                    let diff = TextDiff::from_lines(&old, &final_content)
                        .unified_diff()
                        .header(&src.display().to_string(), &dst.display().to_string())
                        .to_string();
                    combined_diff.push_str(&diff);
                    affected_paths.push(dst.display().to_string());
                    prepared.push(PreparedWrite {
                        src,
                        dst,
                        delete_only: false,
                        new_content: final_content,
                        diff,
                    });
                }
            }
        }

        ctx.ask_permission(
            "edit",
            affected_paths.clone(),
            vec!["*".to_string()],
            json!({ "files": affected_paths, "diff": combined_diff }),
        )
        .await?;

        let mut summary_lines = Vec::new();
        for item in prepared {
            if item.delete_only {
                fs::remove_file(&item.src)
                    .map_err(|e| format!("Failed to delete '{}': {e}", item.src.display()))?;
                summary_lines.push(format!("D {}", item.src.display()));
            } else {
                if let Some(parent) = item.dst.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("Failed to create dir '{}': {e}", parent.display()))?;
                }
                fs::write(&item.dst, &item.new_content)
                    .map_err(|e| format!("Failed to write '{}': {e}", item.dst.display()))?;
                if item.src != item.dst && item.src.exists() {
                    let _ = fs::remove_file(&item.src);
                }
                ctx.bus.publish(BusEvent::FileEdited {
                    file: item.dst.display().to_string(),
                });
                let hashed = hash::format_hashed_lines(&item.new_content, 1);
                summary_lines.push(format!("M {}\n{}", item.dst.display(), hashed.output));
            }
            let _ = item.diff;
        }

        let mut metadata = BTreeMap::new();
        metadata.insert("diff".into(), json!(combined_diff));
        metadata.insert("files".into(), json!(affected_paths));

        Ok(ToolOutput {
            title: "apply_patch".into(),
            output: summary_lines.join("\n\n"),
            metadata,
            ..Default::default()
        })
    }
}

fn parse_patch(raw: &str) -> Result<Vec<Hunk>, String> {
    let normalized = raw.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let start = lines
        .iter()
        .position(|l| l.trim() == "*** Begin Patch")
        .ok_or_else(|| "Patch must start with '*** Begin Patch'".to_string())?;
    let end = lines
        .iter()
        .rposition(|l| l.trim() == "*** End Patch")
        .ok_or_else(|| "Patch must end with '*** End Patch'".to_string())?;
    if end <= start {
        return Err("Invalid patch boundaries".into());
    }

    let mut hunks = Vec::new();
    let mut i = start + 1;
    while i < end {
        let line = lines[i];
        if let Some(path) = line.strip_prefix("*** Add File: ") {
            i += 1;
            let mut body = Vec::new();
            while i < end && !lines[i].starts_with("*** ") {
                if let Some(added) = lines[i].strip_prefix('+') {
                    body.push(added);
                }
                i += 1;
            }
            hunks.push(Hunk::Add {
                path: path.trim().to_string(),
                contents: body.join("\n"),
            });
        } else if let Some(path) = line.strip_prefix("*** Delete File: ") {
            hunks.push(Hunk::Delete {
                path: path.trim().to_string(),
            });
            i += 1;
        } else if let Some(path) = line.strip_prefix("*** Update File: ") {
            i += 1;
            let move_path = if i < end && lines[i].starts_with("*** Move to: ") {
                let target = lines[i].strip_prefix("*** Move to: ").unwrap_or("").trim();
                i += 1;
                Some(target.to_string())
            } else {
                None
            };

            let mut chunks = Vec::new();
            while i < end && !lines[i].starts_with("*** ") {
                if lines[i].starts_with("@@") {
                    i += 1;
                    let mut old_lines = Vec::new();
                    let mut new_lines = Vec::new();
                    while i < end && !lines[i].starts_with("@@") && !lines[i].starts_with("*** ") {
                        let l = lines[i];
                        if l == "*** End of File" {
                            i += 1;
                            break;
                        }
                        if let Some(rest) = l.strip_prefix(' ') {
                            old_lines.push(rest.to_string());
                            new_lines.push(rest.to_string());
                        } else if let Some(rest) = l.strip_prefix('-') {
                            old_lines.push(rest.to_string());
                        } else if let Some(rest) = l.strip_prefix('+') {
                            new_lines.push(rest.to_string());
                        } else if l.is_empty() {
                            old_lines.push(String::new());
                            new_lines.push(String::new());
                        }
                        i += 1;
                    }
                    chunks.push(UpdateChunk {
                        old_lines,
                        new_lines,
                    });
                } else {
                    i += 1;
                }
            }
            hunks.push(Hunk::Update {
                path: path.trim().to_string(),
                move_path,
                chunks,
            });
        } else {
            i += 1;
        }
    }

    Ok(hunks)
}

fn apply_chunks(
    original: &str,
    chunks: &[UpdateChunk],
    path_label: &str,
) -> Result<String, String> {
    let mut lines: Vec<String> = original.split('\n').map(str::to_string).collect();
    let mut cursor = 0usize;

    for chunk in chunks {
        if chunk.old_lines.is_empty() {
            let insert_at = lines.len();
            lines.splice(insert_at..insert_at, chunk.new_lines.clone());
            cursor = insert_at + chunk.new_lines.len();
            continue;
        }

        let pos = seek_sequence(&lines, &chunk.old_lines, cursor)
            .or_else(|| seek_sequence(&lines, &chunk.old_lines, 0))
            .ok_or_else(|| {
                format!(
                    "Failed to locate patch chunk in {path_label}:\n{}",
                    chunk.old_lines.join("\n")
                )
            })?;
        lines.splice(pos..pos + chunk.old_lines.len(), chunk.new_lines.clone());
        cursor = pos + chunk.new_lines.len();
    }

    Ok(lines.join("\n"))
}

fn seek_sequence(lines: &[String], pattern: &[String], start: usize) -> Option<usize> {
    if pattern.is_empty() || pattern.len() > lines.len() || start > lines.len() - pattern.len() {
        return None;
    }
    let max_start = lines.len() - pattern.len();

    // Tier 1: exact
    for i in start..=max_start {
        if lines[i..i + pattern.len()] == pattern[..] {
            return Some(i);
        }
    }
    // Tier 2: trim_end
    for i in start..=max_start {
        if (0..pattern.len()).all(|j| lines[i + j].trim_end() == pattern[j].trim_end()) {
            return Some(i);
        }
    }
    // Tier 3: trim
    for i in start..=max_start {
        if (0..pattern.len()).all(|j| lines[i + j].trim() == pattern[j].trim()) {
            return Some(i);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_applies_update_hunk() {
        let patch = "*** Begin Patch\n*** Update File: demo.txt\n@@\n line 1\n-line 2\n+line TWO\n line 3\n*** End Patch";
        let hunks = parse_patch(patch).unwrap();
        assert_eq!(hunks.len(), 1);
        if let Hunk::Update { chunks, .. } = &hunks[0] {
            let updated = apply_chunks("line 1\nline 2\nline 3", chunks, "demo.txt").unwrap();
            assert_eq!(updated, "line 1\nline TWO\nline 3");
        } else {
            panic!("expected update hunk");
        }
    }
}
