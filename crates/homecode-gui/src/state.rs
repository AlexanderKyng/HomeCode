use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use homecode_core::config::Config;
use homecode_core::ir::{DiffStatus, FileDiff, Message as IrMessage, Part, Session, ToolStateKind};
use homecode_core::paths::AppPaths;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::theme::ColorScheme;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedGuiState {
    #[serde(default)]
    pub scheme: ColorScheme,
    #[serde(default)]
    pub selected_model: Option<String>,
    #[serde(default)]
    pub selected_agent: Option<String>,
    #[serde(default)]
    pub left_open: bool,
    #[serde(default = "default_true")]
    pub right_open: bool,
    #[serde(default = "default_true")]
    pub new_layout_designs: bool,
    #[serde(default = "default_true")]
    pub auto_save: bool,
    #[serde(default = "default_true")]
    pub show_task_progress: bool,
    #[serde(default = "default_true")]
    pub show_reasoning_summaries: bool,
    #[serde(default = "default_true")]
    pub check_updates: bool,
    #[serde(default)]
    pub ui_font: String,
    #[serde(default)]
    pub code_font: String,
}

fn default_true() -> bool {
    true
}

impl Default for PersistedGuiState {
    fn default() -> Self {
        Self {
            scheme: ColorScheme::Light,
            selected_model: None,
            selected_agent: None,
            left_open: false,
            right_open: true,
            new_layout_designs: true,
            auto_save: true,
            show_task_progress: true,
            show_reasoning_summaries: true,
            check_updates: true,
            ui_font: String::new(),
            code_font: String::new(),
        }
    }
}

impl PersistedGuiState {
    pub fn file_path(paths: &AppPaths) -> PathBuf {
        paths.state.join("gui-state.json")
    }

    pub fn load(paths: &AppPaths) -> Self {
        let path = Self::file_path(paths);
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self, paths: &AppPaths) -> Result<(), String> {
        let path = Self::file_path(paths);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create GUI state dir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize GUI state: {e}"))?;
        fs::write(&path, body).map_err(|e| format!("Failed to save GUI state: {e}"))
    }
}

/// Probes local OpenAI-compatible model servers (`llama-server`, `ollama`, configured local URLs)
/// to populate selectable models even when `homecode.jsonc` does not list them explicitly.
pub async fn discover_local_models(config: Config) -> Vec<String> {
    let mut endpoints: Vec<(String, String)> = Vec::new();
    for (pid, pcfg) in &config.provider {
        let url = pcfg.resolved_base_url().unwrap_or(match pid.as_str() {
            "ollama" => "http://127.0.0.1:11434/v1",
            "llama" => "http://127.0.0.1:8080/v1",
            _ => "",
        });
        if is_local_url(url) {
            endpoints.push((pid.clone(), url.trim_end_matches('/').to_string()));
        }
    }
    if !config.provider.contains_key("ollama") {
        endpoints.push((
            "ollama".to_string(),
            "http://127.0.0.1:11434/v1".to_string(),
        ));
    }

    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_millis(450))
        .build()
    else {
        return Vec::new();
    };

    let mut discovered = Vec::new();
    for (pid, base) in endpoints {
        let models_url = format!("{base}/models");
        let Ok(resp) = client.get(&models_url).send().await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(json) = resp.json::<Value>().await else {
            continue;
        };
        if let Some(arr) = json.get("data").and_then(Value::as_array) {
            for item in arr {
                if let Some(id) = item.get("id").and_then(Value::as_str)
                    && !id.is_empty()
                {
                    let candidate = format!("{pid}/{id}");
                    if !discovered.contains(&candidate) {
                        discovered.push(candidate);
                    }
                }
            }
        }
    }
    discovered
}

fn is_local_url(url: &str) -> bool {
    url.starts_with("http://127.0.0.1")
        || url.starts_with("http://localhost")
        || url.starts_with("http://[::1]")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChangeSummary {
    pub path: String,
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    pub patch: Option<String>,
}

pub fn collect_file_changes(
    session: Option<&Session>,
    messages: &[IrMessage],
) -> Vec<FileChangeSummary> {
    let mut map: BTreeMap<String, FileChangeSummary> = BTreeMap::new();
    if let Some(summary) = session.and_then(|s| s.summary.as_ref()) {
        for d in &summary.diffs {
            if let Some(fp) = &d.file {
                map.insert(
                    fp.clone(),
                    FileChangeSummary {
                        path: fp.clone(),
                        status: diff_status_label(d).to_string(),
                        additions: d.additions,
                        deletions: d.deletions,
                        patch: d.patch.clone(),
                    },
                );
            }
        }
    }

    for msg in messages {
        for part in &msg.parts {
            match part {
                Part::Patch { files, .. } => {
                    for f in files {
                        map.entry(f.clone()).or_insert_with(|| FileChangeSummary {
                            path: f.clone(),
                            status: "M".to_string(),
                            additions: 0,
                            deletions: 0,
                            patch: None,
                        });
                    }
                }
                Part::Tool { tool, state, .. }
                    if state.status == ToolStateKind::Completed
                        && matches!(tool.as_str(), "edit" | "write" | "apply_patch") =>
                {
                    let patch = state
                        .metadata
                        .get("diff")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                    let (adds, dels) = patch.as_deref().map(count_diff_lines).unwrap_or((0, 0));

                    if tool == "apply_patch"
                        && let Some(files) = state.metadata.get("files").and_then(Value::as_array)
                    {
                        for fp in files.iter().filter_map(Value::as_str) {
                            merge_tool_file_change(&mut map, fp, "M", adds, dels, patch.as_deref());
                        }
                        continue;
                    }

                    if let Some(fp) = state
                        .input
                        .get("filePath")
                        .or_else(|| state.input.get("path"))
                        .and_then(Value::as_str)
                    {
                        let status = if tool == "write" { "A" } else { "M" };
                        merge_tool_file_change(&mut map, fp, status, adds, dels, patch.as_deref());
                    }
                }
                _ => {}
            }
        }
    }

    map.into_values().collect()
}

fn merge_tool_file_change(
    map: &mut BTreeMap<String, FileChangeSummary>,
    fp: &str,
    status: &str,
    adds: u64,
    dels: u64,
    patch: Option<&str>,
) {
    let entry = map
        .entry(fp.to_string())
        .or_insert_with(|| FileChangeSummary {
            path: fp.to_string(),
            status: status.to_string(),
            additions: adds,
            deletions: dels,
            patch: None,
        });
    if entry.additions == 0 && entry.deletions == 0 {
        entry.additions = adds;
        entry.deletions = dels;
    }
    if entry.patch.is_none()
        && let Some(p) = patch
    {
        entry.patch = Some(p.to_string());
    }
}

pub fn count_diff_lines(diff: &str) -> (u64, u64) {
    let mut adds = 0u64;
    let mut dels = 0u64;
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with('+') {
            adds += 1;
        } else if line.starts_with('-') {
            dels += 1;
        }
    }
    (adds, dels)
}

pub fn diff_status_label(diff: &FileDiff) -> &'static str {
    match diff.status {
        Some(DiffStatus::Added) => "A",
        Some(DiffStatus::Deleted) => "D",
        _ => "M",
    }
}
