use std::collections::BTreeMap;
use std::path::Path;

use async_trait::async_trait;
use globset::{Glob, GlobSetBuilder};
use grep_searcher::Searcher;
use grep_searcher::sinks::UTF8;
use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tool::{Tool, ToolContext, ToolOutput};

#[derive(Debug, Deserialize)]
struct GrepArgs {
    query: String,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    include: Option<Vec<String>>,
    #[serde(default)]
    limit: Option<usize>,
}

pub struct GrepTool;

#[async_trait]
impl Tool for GrepTool {
    fn id(&self) -> &'static str {
        "grep"
    }

    fn description(&self) -> String {
        "Search workspace files. Uses native HomeGrep hybrid/Tree-Sitter search when the HomeGrep companion is installed, and fast built-in exact regex/literal search (`mode: \"exact\"`) always available.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Conceptual query (hybrid) or literal/regex pattern (exact)" },
                "mode": { "type": "string", "enum": ["hybrid", "exact"], "description": "Search mode (default: hybrid if HomeGrep is detected, else exact)" },
                "include": { "type": "array", "items": { "type": "string" }, "description": "Optional glob filters (e.g. **/*.rs)" },
                "limit": { "type": "integer", "minimum": 1, "description": "Maximum number of results (default: 50)" }
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: GrepArgs =
            serde_json::from_value(args).map_err(|e| format!("Invalid grep parameters: {e}"))?;

        ctx.ask_permission(
            "grep",
            vec![params.query.clone()],
            vec!["*".to_string()],
            json!({ "mode": params.mode, "include": params.include, "limit": params.limit }),
        )
        .await?;

        let has_homegrep = ctx.companions.homegrep.is_available();
        let requested_mode = params.mode.as_deref().unwrap_or(if has_homegrep {
            "hybrid"
        } else {
            "exact"
        });
        let limit = params.limit.unwrap_or(50).min(500);

        if requested_mode == "hybrid" {
            if !has_homegrep {
                return exact_search(&ctx.workspace_dir, &params.query, params.include.as_deref(), limit)
                    .map(|mut out| {
                        out.output = format!(
                            "[HomeGrep companion not detected on host; fell back to built-in exact search]\n{}",
                            out.output
                        );
                        out
                    });
            }

            let res = ctx
                .companions
                .homegrep
                .request(
                    "search.hybrid",
                    json!({
                        "root": ctx.workspace_dir.display().to_string(),
                        "query": params.query,
                        "globs": params.include,
                        "limit": limit,
                    }),
                )
                .await;

            match res {
                Ok(val) => {
                    let formatted = format_homegrep_result(&val);
                    let mut metadata = BTreeMap::new();
                    metadata.insert("mode".into(), json!("hybrid"));
                    metadata.insert("companion".into(), json!("homegrep"));
                    return Ok(ToolOutput {
                        title: format!("HomeGrep: {}", params.query),
                        output: formatted,
                        metadata,
                        ..Default::default()
                    });
                }
                Err(err) => {
                    let mut fallback = exact_search(
                        &ctx.workspace_dir,
                        &params.query,
                        params.include.as_deref(),
                        limit,
                    )?;
                    fallback.output = format!(
                        "[HomeGrep hybrid query failed ({err}); exact search fallback]\n{}",
                        fallback.output
                    );
                    return Ok(fallback);
                }
            }
        }

        exact_search(
            &ctx.workspace_dir,
            &params.query,
            params.include.as_deref(),
            limit,
        )
    }
}

fn exact_search(
    root: &Path,
    pattern: &str,
    includes: Option<&[String]>,
    limit: usize,
) -> Result<ToolOutput, String> {
    let matcher = grep_regex::RegexMatcher::new(pattern)
        .or_else(|_| grep_regex::RegexMatcher::new(&regex::escape(pattern)))
        .map_err(|e| format!("Invalid grep pattern '{pattern}': {e}"))?;

    let glob_set = if let Some(globs) = includes.filter(|g| !g.is_empty()) {
        let mut builder = GlobSetBuilder::new();
        for g in globs {
            if let Ok(parsed) = Glob::new(g) {
                builder.add(parsed);
            }
        }
        builder.build().ok()
    } else {
        None
    };

    let mut matches = Vec::new();
    let mut searcher = Searcher::new();
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .build();

    for entry in walker.flatten() {
        if matches.len() >= limit {
            break;
        }
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let rel = path.strip_prefix(root).unwrap_or(path);
        if let Some(ref set) = glob_set
            && !set.is_match(rel)
        {
            continue;
        }

        let rel_display = rel.display().to_string();
        let remaining = limit - matches.len();
        let mut file_hits = Vec::new();
        let _ = searcher.search_path(
            &matcher,
            path,
            UTF8(|line_num, line| {
                if file_hits.len() < remaining {
                    file_hits.push(format!(
                        "{rel_display}:{line_num}:{}",
                        line.trim_end_matches(['\r', '\n'])
                    ));
                }
                Ok(file_hits.len() < remaining)
            }),
        );
        matches.extend(file_hits);
    }

    let _ = RegexBuilder::new("");
    let count = matches.len();
    let mut metadata = BTreeMap::new();
    metadata.insert("mode".into(), json!("exact"));
    metadata.insert("count".into(), json!(count));

    Ok(ToolOutput {
        title: format!("Exact search: {pattern}"),
        output: if matches.is_empty() {
            "No exact matches found.".to_string()
        } else {
            matches.join("\n")
        },
        metadata,
        ..Default::default()
    })
}

fn format_homegrep_result(val: &Value) -> String {
    if let Some(items) = val.get("items").and_then(Value::as_array) {
        if items.is_empty() {
            return "No matches found.".to_string();
        }
        return items
            .iter()
            .map(|item| {
                let path = item.get("path").and_then(Value::as_str).unwrap_or("?");
                let start = item.get("startLine").and_then(Value::as_u64).unwrap_or(1);
                let end = item.get("endLine").and_then(Value::as_u64).unwrap_or(start);
                let snippet = item.get("content").and_then(Value::as_str).unwrap_or("");
                format!("## {path}:{start}-{end}\n{snippet}")
            })
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string())
}
