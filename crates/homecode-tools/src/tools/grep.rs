use std::collections::BTreeMap;
use std::path::Path;

use async_trait::async_trait;
use globset::{Glob, GlobSetBuilder};
use grep_searcher::Searcher;
use grep_searcher::sinks::UTF8;
use ignore::WalkBuilder;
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
    #[serde(default)]
    path: Option<String>,
}

pub struct GrepTool;

#[async_trait]
impl Tool for GrepTool {
    fn id(&self) -> &'static str {
        "grep"
    }

    fn description(&self) -> String {
        "Search workspace files. Uses native HomeGrep search (`mode: \"hybrid\") when the "
            .to_string()
            + "HomeGrep companion (`homegrep-mcp` or `homegrep`) is installed, and fast built-in "
            + "exact regex/literal search (`mode: \"exact\") always available. `mode: \"symbols\"`"
            + " requires a companion that exposes symbol inspection (not homegrep-mcp)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Conceptual query (hybrid), symbol query (symbols), or literal/regex pattern (exact)" },
                "mode": { "type": "string", "enum": ["hybrid", "exact", "symbols"], "description": "Search mode (default: hybrid if HomeGrep is detected, else exact)" },
                "path": { "type": "string", "description": "Optional repository-relative file path when mode=\"symbols\"" },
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
        // YOLO no longer forces exact mode: hybrid HomeGrep search is
        // explicitly authorized for autonomous rollouts (user decision
        // 2026-12-07). Isolation is unaffected — the grep permission ask is
        // still auto-allowed by yolo_action, the bash sandbox, external
        // directory denial and sensitive-path guards are untouched, and an
        // unavailable companion still falls back to built-in exact search.
        let requested_mode =
            params
                .mode
                .as_deref()
                .unwrap_or(if has_homegrep { "hybrid" } else { "exact" });
        let limit = params.limit.unwrap_or(50).clamp(1, 500);

        if requested_mode == "symbols" {
            if !has_homegrep {
                return Err("HomeGrep companion is required for mode=\"symbols\"".to_string());
            }
            let path = params
                .path
                .as_deref()
                .ok_or_else(|| "'path' is required for mode=\"symbols\"".to_string())?;
            let inspect_mode = if params.query.trim().is_empty() {
                "inventory"
            } else {
                "ranked"
            };
            let val = ctx
                .companions
                .homegrep
                .request(
                    "inspect.symbols",
                    json!({
                        "path": path,
                        "mode": inspect_mode,
                        "query": (!params.query.trim().is_empty()).then_some(params.query.as_str()),
                        "page_size": limit.clamp(1, 100),
                    }),
                )
                .await?;
            let mut metadata = BTreeMap::new();
            metadata.insert("mode".into(), json!("symbols"));
            metadata.insert("companion".into(), json!("homegrep"));
            return Ok(ToolOutput {
                title: format!("HomeGrep symbols: {path}"),
                output: format_homegrep_result(&val),
                metadata,
                ..Default::default()
            });
        }

        if requested_mode == "hybrid" {
            if !has_homegrep {
                if !ctx.companions.homegrep.is_enabled() {
                    return exact_search(
                        &ctx.workspace_dir,
                        &params.query,
                        params.include.as_deref(),
                        limit,
                    );
                }
                return exact_search(&ctx.workspace_dir, &params.query, params.include.as_deref(), limit)
                    .map(|mut out| {
                        out.output = format!(
                            "[HomeGrep companion not detected on host; fell back to built-in exact search]\n{}",
                            out.output
                        );
                        out
                    });
            }

            let val = ctx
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
                .await
                .map_err(|err| format!("HomeGrep hybrid search failed: {err}"))?;

            let mut metadata = BTreeMap::new();
            metadata.insert("mode".into(), json!("hybrid"));
            metadata.insert("companion".into(), json!("homegrep"));
            return Ok(ToolOutput {
                title: format!("HomeGrep: {}", params.query),
                output: format_homegrep_result(&val),
                metadata,
                ..Default::default()
            });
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
        .filter_entry(|entry| {
            !homecode_core::permission::is_sensitive_path(&entry.path().to_string_lossy())
        })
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
    // Format 1: NDJSON daemon (`items: [{ path, startLine, endLine, content }]`)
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

    // Format 2: `homegrep-mcp` `search` tool
    // (`results: [{ path, symbol, kind, start_line, end_line, excerpt, exact_match }]`)
    if let Some(results) = val.get("results").and_then(Value::as_array) {
        if results.is_empty() {
            return "No matches found.".to_string();
        }
        return results
            .iter()
            .map(|hit| {
                let path = hit.get("path").and_then(Value::as_str).unwrap_or("?");
                let start = hit.get("start_line").and_then(Value::as_u64).unwrap_or(1);
                let end = hit.get("end_line").and_then(Value::as_u64).unwrap_or(start);
                let symbol = hit.get("symbol").and_then(Value::as_str).unwrap_or("");
                let kind = hit.get("kind").and_then(Value::as_str).unwrap_or("");
                let excerpt = hit.get("excerpt").and_then(Value::as_str).unwrap_or("");
                let header = if symbol.is_empty() {
                    format!("## {path}:{start}-{end}")
                } else {
                    format!("## {path}:{start}-{end} — {symbol} ({kind})")
                };
                format!("{header}\n{excerpt}")
            })
            .collect::<Vec<_>>()
            .join("\n\n");
    }

    // Format 3: `homegrep-mcp` `search_files` (`files: [{ path, score, rank, analysis_status, content_indexed }]`)
    if let Some(files) = val.get("files").and_then(Value::as_array) {
        if files.is_empty() {
            return "No files matched.".to_string();
        }
        return files
            .iter()
            .map(|f| {
                let rank = f.get("rank").and_then(Value::as_u64).unwrap_or(0);
                let path = f.get("path").and_then(Value::as_str).unwrap_or("?");
                let score = f.get("score").and_then(Value::as_f64).unwrap_or(0.0);
                let status = f
                    .get("analysis_status")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                format!("#{rank} {path} (score={score:.3}, analysis={status})")
            })
            .collect::<Vec<_>>()
            .join("\n");
    }

    // Format 4: `homegrep-mcp` `inspect_file_symbols` (`symbols: [{ name, qualified_name, category, start_line, end_line, score }]`)
    if let Some(symbols) = val.get("symbols").and_then(Value::as_array) {
        if symbols.is_empty() {
            return "No symbols found.".to_string();
        }
        return symbols
            .iter()
            .map(|s| {
                let name = s
                    .get("qualified_name")
                    .and_then(Value::as_str)
                    .or_else(|| s.get("name").and_then(Value::as_str))
                    .unwrap_or("?");
                let cat = s
                    .get("category")
                    .and_then(Value::as_str)
                    .unwrap_or("symbol");
                let start = s.get("start_line").and_then(Value::as_u64).unwrap_or(1);
                let end = s.get("end_line").and_then(Value::as_u64).unwrap_or(start);
                format!("- [{cat}] {name} (L{start}-L{end})")
            })
            .collect::<Vec<_>>()
            .join("\n");
    }

    serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string())
}
