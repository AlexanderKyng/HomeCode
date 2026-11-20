use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use dashmap::DashMap;
use homecode_core::bus::BusEvent;
use once_cell::sync::Lazy;
use serde::Deserialize;
use serde_json::{Value, json};
use similar::TextDiff;
use strsim::levenshtein;
use tokio::sync::Mutex;

use crate::hash::{self, hash_line};
use crate::tool::{Tool, ToolContext, ToolOutput};

static FILE_LOCKS: Lazy<DashMap<PathBuf, Arc<Mutex<()>>>> = Lazy::new(DashMap::new);

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HashEdit {
    op: String,
    #[serde(default)]
    line: Option<usize>,
    #[serde(default)]
    hash: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    start_line: Option<usize>,
    #[serde(default)]
    start_hash: Option<String>,
    #[serde(default)]
    end_line: Option<usize>,
    #[serde(default)]
    end_hash: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditArgs {
    file_path: String,
    #[serde(default)]
    old_string: Option<String>,
    #[serde(default)]
    new_string: Option<String>,
    #[serde(default)]
    replace_all: bool,
    #[serde(default)]
    edits: Option<Vec<HashEdit>>,
}

pub struct EditTool;

#[async_trait]
impl Tool for EditTool {
    fn id(&self) -> &'static str {
        "edit"
    }

    fn description(&self) -> String {
        "Modify a file using hash-anchored edits (`edits` array with `replace`, `insert_after`, `delete`, `replace_block`) or legacy `oldString`/`newString` replacement.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "filePath": { "type": "string", "description": "Path to the file to edit" },
                "edits": {
                    "type": "array",
                    "description": "Hash-anchored edit operations",
                    "items": {
                        "type": "object",
                        "properties": {
                            "op": { "type": "string", "enum": ["replace", "insert_after", "delete", "replace_block"] },
                            "line": { "type": "integer" },
                            "hash": { "type": "string" },
                            "content": { "type": "string" },
                            "startLine": { "type": "integer" },
                            "startHash": { "type": "string" },
                            "endLine": { "type": "integer" },
                            "endHash": { "type": "string" }
                        },
                        "required": ["op"]
                    }
                },
                "oldString": { "type": "string", "description": "Legacy text to replace" },
                "newString": { "type": "string", "description": "Legacy replacement text" },
                "replaceAll": { "type": "boolean", "description": "Replace all occurrences in legacy mode" }
            },
            "required": ["filePath"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: EditArgs =
            serde_json::from_value(args).map_err(|e| format!("Invalid edit parameters: {e}"))?;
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

        let lock = FILE_LOCKS
            .entry(target.clone())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let _guard = lock.lock().await;

        let original_raw = fs::read_to_string(&target)
            .map_err(|e| format!("Failed to read '{}': {e}", target.display()))?;
        let uses_crlf = original_raw.contains("\r\n");
        let original = original_raw.replace("\r\n", "\n");

        let (updated_lf, summary_note) = if let Some(edits) = &params.edits {
            apply_hash_edits(&original, edits)?
        } else if let (Some(old_str), Some(new_str)) = (&params.old_string, &params.new_string) {
            let old_lf = old_str.replace("\r\n", "\n");
            let new_lf = new_str.replace("\r\n", "\n");
            let next = replace_fuzzy(&original, &old_lf, &new_lf, params.replace_all)?;
            (next, "Applied replacement.".to_string())
        } else {
            return Err(
                "Provide either `edits` (hash-anchored) or `oldString` + `newString`.".into(),
            );
        };

        let diff = TextDiff::from_lines(&original, &updated_lf)
            .unified_diff()
            .header(&target.display().to_string(), &target.display().to_string())
            .to_string();

        ctx.ask_permission(
            "edit",
            vec![target.display().to_string()],
            vec!["*".to_string()],
            json!({ "filepath": target.display().to_string(), "diff": diff }),
        )
        .await?;

        let final_content = if uses_crlf {
            updated_lf.replace('\n', "\r\n")
        } else {
            updated_lf.clone()
        };
        fs::write(&target, &final_content)
            .map_err(|e| format!("Failed to write '{}': {e}", target.display()))?;

        ctx.bus.publish(BusEvent::FileEdited {
            file: target.display().to_string(),
        });

        let hashed = hash::format_hashed_lines(&updated_lf, 1);
        let mut metadata = BTreeMap::new();
        metadata.insert("diff".into(), json!(diff));

        Ok(ToolOutput {
            title: target.display().to_string(),
            output: format!("{summary_note}\n{}", hashed.output),
            metadata,
            ..Default::default()
        })
    }
}

fn apply_hash_edits(original: &str, edits: &[HashEdit]) -> Result<(String, String), String> {
    let mut lines: Vec<String> = original.split('\n').map(str::to_string).collect();
    let mut errors = Vec::new();

    #[derive(Clone)]
    struct Planned {
        start_idx: usize,
        end_idx: usize,
        replacement: Vec<String>,
    }

    let mut planned = Vec::new();
    for (idx, edit) in edits.iter().enumerate() {
        match edit.op.as_str() {
            "replace" => {
                let (Some(line_no), Some(expected_hash), Some(content)) =
                    (edit.line, edit.hash.as_deref(), edit.content.as_deref())
                else {
                    errors.push(format!("edit[{idx}] replace requires line, hash, content"));
                    continue;
                };
                if line_no == 0 || line_no > lines.len() {
                    errors.push(format!(
                        "edit[{idx}] line {line_no} out of range (1..={})",
                        lines.len()
                    ));
                    continue;
                }
                let actual = hash_line(&lines[line_no - 1]);
                if actual != expected_hash {
                    errors.push(format!(
                        "edit[{idx}] hash mismatch at line {line_no}: expected {expected_hash}, got {actual}"
                    ));
                    continue;
                }
                planned.push(Planned {
                    start_idx: line_no - 1,
                    end_idx: line_no,
                    replacement: content.split('\n').map(str::to_string).collect(),
                });
            }
            "insert_after" => {
                let (Some(line_no), Some(expected_hash), Some(content)) =
                    (edit.line, edit.hash.as_deref(), edit.content.as_deref())
                else {
                    errors.push(format!(
                        "edit[{idx}] insert_after requires line, hash, content"
                    ));
                    continue;
                };
                if line_no == 0 || line_no > lines.len() {
                    errors.push(format!("edit[{idx}] line {line_no} out of range"));
                    continue;
                }
                let actual = hash_line(&lines[line_no - 1]);
                if actual != expected_hash {
                    errors.push(format!(
                        "edit[{idx}] hash mismatch at line {line_no}: expected {expected_hash}, got {actual}"
                    ));
                    continue;
                }
                planned.push(Planned {
                    start_idx: line_no,
                    end_idx: line_no,
                    replacement: content.split('\n').map(str::to_string).collect(),
                });
            }
            "delete" => {
                let (Some(line_no), Some(expected_hash)) = (edit.line, edit.hash.as_deref()) else {
                    errors.push(format!("edit[{idx}] delete requires line, hash"));
                    continue;
                };
                if line_no == 0 || line_no > lines.len() {
                    errors.push(format!("edit[{idx}] line {line_no} out of range"));
                    continue;
                }
                let actual = hash_line(&lines[line_no - 1]);
                if actual != expected_hash {
                    errors.push(format!(
                        "edit[{idx}] hash mismatch at line {line_no}: expected {expected_hash}, got {actual}"
                    ));
                    continue;
                }
                planned.push(Planned {
                    start_idx: line_no - 1,
                    end_idx: line_no,
                    replacement: Vec::new(),
                });
            }
            "replace_block" => {
                let (Some(s_line), Some(s_hash), Some(e_line), Some(e_hash), Some(content)) = (
                    edit.start_line,
                    edit.start_hash.as_deref(),
                    edit.end_line,
                    edit.end_hash.as_deref(),
                    edit.content.as_deref(),
                ) else {
                    errors.push(format!(
                        "edit[{idx}] replace_block requires startLine, startHash, endLine, endHash, content"
                    ));
                    continue;
                };
                if s_line == 0 || e_line < s_line || e_line > lines.len() {
                    errors.push(format!(
                        "edit[{idx}] invalid range {s_line}..={e_line} (1..={})",
                        lines.len()
                    ));
                    continue;
                }
                let actual_s = hash_line(&lines[s_line - 1]);
                let actual_e = hash_line(&lines[e_line - 1]);
                if actual_s != s_hash || actual_e != e_hash {
                    errors.push(format!(
                        "edit[{idx}] block hash mismatch: start {actual_s}!={s_hash} or end {actual_e}!={e_hash}"
                    ));
                    continue;
                }
                planned.push(Planned {
                    start_idx: s_line - 1,
                    end_idx: e_line,
                    replacement: content.split('\n').map(str::to_string).collect(),
                });
            }
            other => {
                errors.push(format!("edit[{idx}] unknown op '{other}'"));
            }
        }
    }

    if !errors.is_empty() && planned.is_empty() {
        return Err(errors.join("\n"));
    }

    // Apply from bottom to top so earlier line indices remain valid.
    planned.sort_by(|a, b| {
        b.start_idx
            .cmp(&a.start_idx)
            .then(b.end_idx.cmp(&a.end_idx))
    });
    let applied = planned.len();
    for p in planned {
        lines.splice(p.start_idx..p.end_idx, p.replacement);
    }

    let note = if errors.is_empty() {
        format!("Applied {applied} hash-anchored edit(s).")
    } else {
        format!(
            "Applied {applied} edit(s); {} skipped:\n{}",
            errors.len(),
            errors.join("\n")
        )
    };
    Ok((lines.join("\n"), note))
}

fn replace_fuzzy(
    content: &str,
    old_str: &str,
    new_str: &str,
    replace_all: bool,
) -> Result<String, String> {
    if old_str == new_str {
        return Err("oldString and newString must be different.".into());
    }
    if old_str.is_empty() {
        return Err("oldString must not be empty.".into());
    }

    if replace_all {
        if !content.contains(old_str) {
            return Err("oldString not found in file.".into());
        }
        return Ok(content.replace(old_str, new_str));
    }

    // Tier 1: exact single/unique match.
    let matches: Vec<_> = content.match_indices(old_str).collect();
    if matches.len() == 1 {
        let idx = matches[0].0;
        let mut out = String::with_capacity(content.len() + new_str.len());
        out.push_str(&content[..idx]);
        out.push_str(new_str);
        out.push_str(&content[idx + old_str.len()..]);
        return Ok(out);
    }
    if matches.len() > 1 {
        return Err("Found multiple matches for oldString. Provide more surrounding context or use replaceAll.".into());
    }

    // Tier 2: line-trimmed block match.
    let content_lines: Vec<&str> = content.split('\n').collect();
    let search_lines: Vec<&str> = old_str.split('\n').collect();
    if !search_lines.is_empty() && search_lines.len() <= content_lines.len() {
        let mut found_idx = None;
        let mut multi = false;
        for start in 0..=content_lines.len() - search_lines.len() {
            let eq = search_lines
                .iter()
                .enumerate()
                .all(|(i, s)| content_lines[start + i].trim() == s.trim());
            if eq {
                if found_idx.is_some() {
                    multi = true;
                    break;
                }
                found_idx = Some(start);
            }
        }
        if !multi && let Some(start) = found_idx {
            let mut next: Vec<String> = content_lines[..start]
                .iter()
                .map(|s| s.to_string())
                .collect();
            next.extend(new_str.split('\n').map(str::to_string));
            next.extend(
                content_lines[start + search_lines.len()..]
                    .iter()
                    .map(|s| s.to_string()),
            );
            return Ok(next.join("\n"));
        }
    }

    // Tier 3: Levenshtein similarity block anchor for multi-line snippets (>= 3 lines).
    if search_lines.len() >= 3 && content_lines.len() >= search_lines.len() {
        let first_s = search_lines[0].trim();
        let last_s = search_lines[search_lines.len() - 1].trim();
        let mut best: Option<(usize, f64)> = None;

        for start in 0..=content_lines.len() - search_lines.len() {
            if content_lines[start].trim() == first_s
                && content_lines[start + search_lines.len() - 1].trim() == last_s
            {
                let mid_total = search_lines.len() - 2;
                let mut sim_sum = 0.0;
                for i in 1..search_lines.len() - 1 {
                    let a = content_lines[start + i].trim();
                    let b = search_lines[i].trim();
                    let max_len = a.len().max(b.len()).max(1);
                    let dist = levenshtein(a, b);
                    sim_sum += 1.0 - (dist as f64 / max_len as f64);
                }
                let avg = if mid_total == 0 {
                    1.0
                } else {
                    sim_sum / mid_total as f64
                };
                if avg >= 0.6 && best.is_none_or(|(_, b_avg)| avg > b_avg) {
                    best = Some((start, avg));
                }
            }
        }

        if let Some((start, _)) = best {
            let mut next: Vec<String> = content_lines[..start]
                .iter()
                .map(|s| s.to_string())
                .collect();
            next.extend(new_str.split('\n').map(str::to_string));
            next.extend(
                content_lines[start + search_lines.len()..]
                    .iter()
                    .map(|s| s.to_string()),
            );
            return Ok(next.join("\n"));
        }
    }

    Err("oldString not found in file.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_edits_apply_multiple_non_contiguous_changes() {
        let src = "line one\nline two\nline three\nline four";
        let h2 = hash_line("line two");
        let h4 = hash_line("line four");
        let edits = vec![
            HashEdit {
                op: "replace".into(),
                line: Some(2),
                hash: Some(h2),
                content: Some("LINE TWO".into()),
                start_line: None,
                start_hash: None,
                end_line: None,
                end_hash: None,
            },
            HashEdit {
                op: "delete".into(),
                line: Some(4),
                hash: Some(h4),
                content: None,
                start_line: None,
                start_hash: None,
                end_line: None,
                end_hash: None,
            },
        ];
        let (out, _) = apply_hash_edits(src, &edits).unwrap();
        assert_eq!(out, "line one\nLINE TWO\nline three");
    }

    #[test]
    fn fuzzy_replace_handles_whitespace_differences() {
        let src = "fn demo() {\n    let x = 1;\n}";
        let out = replace_fuzzy(src, "  let x = 1;", "    let x = 2;", false).unwrap();
        assert!(out.contains("let x = 2;"));
    }
}
