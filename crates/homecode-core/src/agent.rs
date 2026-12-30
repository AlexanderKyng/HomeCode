use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::Config;
use crate::ir::ModelRef;
use crate::permission::{self, Ruleset};
use crate::prompts;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    Primary,
    Subagent,
    All,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentInfo {
    pub name: String,
    pub description: Option<String>,
    pub mode: AgentMode,
    pub native: bool,
    pub hidden: bool,
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    pub color: Option<String>,
    pub permission: Ruleset,
    pub model: Option<ModelRef>,
    pub variant: Option<String>,
    pub prompt: Option<String>,
    pub steps: Option<u32>,
    pub code_mode: bool,
    pub code_mode_exclude: Vec<String>,
    pub options: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default)]
pub struct AgentRegistry {
    agents: BTreeMap<String, AgentInfo>,
}

impl AgentRegistry {
    pub fn build(cfg: &Config, workspace_dir: &Path, config_dirs: &[std::path::PathBuf]) -> Self {
        let defaults = permission::from_config_value(&serde_json::json!({
            "*": "allow",
            "doom_loop": "ask",
            "external_directory": { "*": "ask" },
            "question": "deny",
            "plan_enter": "deny",
            "plan_exit": "deny",
            "repo_clone": "deny",
            "repo_overview": "deny",
            "read": {
                "*": "allow",
                "*.env": "ask",
                "*.env.*": "ask",
                "*.env.example": "allow"
            }
        }));
        let user_perm = cfg
            .permission
            .as_ref()
            .map(permission::from_config_value)
            .unwrap_or_default();

        let mut agents = BTreeMap::new();

        agents.insert(
            "build".to_string(),
            AgentInfo {
                name: "build".to_string(),
                description: Some(
                    "The default agent. Executes tools based on configured permissions."
                        .to_string(),
                ),
                mode: AgentMode::Primary,
                native: true,
                hidden: false,
                temperature: None,
                top_p: None,
                color: None,
                permission: permission::merge(&[
                    &defaults,
                    &permission::from_config_value(&serde_json::json!({
                        "question": "allow",
                        "plan_enter": "allow"
                    })),
                    &user_perm,
                ]),
                model: None,
                variant: None,
                prompt: None,
                steps: None,
                code_mode: false,
                code_mode_exclude: Vec::new(),
                options: BTreeMap::new(),
            },
        );

        agents.insert(
            "plan".to_string(),
            AgentInfo {
                name: "plan".to_string(),
                description: Some("Plan mode. Disallows all edit tools.".to_string()),
                mode: AgentMode::Primary,
                native: true,
                hidden: false,
                temperature: None,
                top_p: None,
                color: None,
                permission: permission::merge(&[
                    &defaults,
                    &permission::from_config_value(&serde_json::json!({
                        "question": "allow",
                        "plan_exit": "allow",
                        "edit": "deny",
                        "write": "deny",
                        "apply_patch": "deny"
                    })),
                    &user_perm,
                ]),
                model: None,
                variant: None,
                prompt: None,
                steps: None,
                code_mode: false,
                code_mode_exclude: Vec::new(),
                options: BTreeMap::new(),
            },
        );

        agents.insert(
            "general".to_string(),
            AgentInfo {
                name: "general".to_string(),
                description: Some(
                    "General-purpose subagent for multi-step research and parallel execution."
                        .to_string(),
                ),
                mode: AgentMode::Subagent,
                native: true,
                hidden: false,
                temperature: None,
                top_p: None,
                color: None,
                permission: permission::merge(&[
                    &defaults,
                    &permission::from_config_value(&serde_json::json!({ "todowrite": "deny" })),
                    &user_perm,
                ]),
                model: None,
                variant: None,
                prompt: None,
                steps: None,
                code_mode: false,
                code_mode_exclude: Vec::new(),
                options: BTreeMap::new(),
            },
        );

        agents.insert(
            "explore".to_string(),
            AgentInfo {
                name: "explore".to_string(),
                description: Some(
                    "Fast read-only agent specialized for codebase exploration.".to_string(),
                ),
                mode: AgentMode::Subagent,
                native: true,
                hidden: false,
                temperature: None,
                top_p: None,
                color: None,
                permission: permission::merge(&[
                    &defaults,
                    &permission::from_config_value(&serde_json::json!({
                        "*": "deny",
                        "grep": "allow",
                        "bash": "allow",
                        "webfetch": "allow",
                        "websearch": "allow",
                        "read": "allow"
                    })),
                    &user_perm,
                ]),
                model: None,
                variant: None,
                prompt: Some(prompts::EXPLORE_PROMPT.to_string()),
                steps: None,
                code_mode: false,
                code_mode_exclude: Vec::new(),
                options: BTreeMap::new(),
            },
        );

        for (hidden_name, prompt) in [
            ("compaction", prompts::COMPACTION_PROMPT),
            ("title", prompts::TITLE_PROMPT),
            ("summary", prompts::SUMMARY_PROMPT),
        ] {
            agents.insert(
                hidden_name.to_string(),
                AgentInfo {
                    name: hidden_name.to_string(),
                    description: None,
                    mode: AgentMode::Primary,
                    native: true,
                    hidden: true,
                    temperature: None,
                    top_p: None,
                    color: None,
                    permission: permission::merge(&[
                        &defaults,
                        &permission::from_config_value(&serde_json::json!({ "*": "deny" })),
                        &user_perm,
                    ]),
                    model: None,
                    variant: None,
                    prompt: Some(prompt.to_string()),
                    steps: None,
                    code_mode: false,
                    code_mode_exclude: Vec::new(),
                    options: BTreeMap::new(),
                },
            );
        }

        // Load markdown-defined agents from `.homecode/agent(s)/*.md` and config dirs.
        let mut search_dirs: Vec<std::path::PathBuf> = config_dirs.to_vec();
        let ws_dot = workspace_dir.join(".homecode");
        if !search_dirs.contains(&ws_dot) && ws_dot.exists() {
            search_dirs.push(ws_dot);
        }
        for base in search_dirs {
            for sub in ["agent", "agents"] {
                let dir = base.join(sub);
                if let Ok(entries) = fs::read_dir(&dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.extension().and_then(|e| e.to_str()) == Some("md")
                            && let Some(parsed) = parse_markdown_agent(&path, &defaults, &user_perm)
                        {
                            agents.insert(parsed.name.clone(), parsed);
                        }
                    }
                }
            }
        }

        // Apply config.agent overrides.
        for (key, ov) in &cfg.agent {
            if ov.disable == Some(true) {
                agents.remove(key);
                continue;
            }
            let entry = agents.entry(key.clone()).or_insert_with(|| AgentInfo {
                name: key.clone(),
                description: None,
                mode: AgentMode::All,
                native: false,
                hidden: false,
                temperature: None,
                top_p: None,
                color: None,
                permission: permission::merge(&[&defaults, &user_perm]),
                model: None,
                variant: None,
                prompt: None,
                steps: None,
                code_mode: false,
                code_mode_exclude: Vec::new(),
                options: BTreeMap::new(),
            });

            if let Some(m) = &ov.model
                && let Some(parsed) = parse_model_ref(m)
            {
                entry.model = Some(parsed);
            }
            if ov.variant.is_some() {
                entry.variant = ov.variant.clone();
            }
            if ov.prompt.is_some() {
                entry.prompt = ov.prompt.clone();
            }
            if ov.description.is_some() {
                entry.description = ov.description.clone();
            }
            if ov.temperature.is_some() {
                entry.temperature = ov.temperature;
            }
            if ov.top_p.is_some() {
                entry.top_p = ov.top_p;
            }
            if let Some(mode) = &ov.mode {
                entry.mode = match mode.as_str() {
                    "primary" => AgentMode::Primary,
                    "subagent" => AgentMode::Subagent,
                    _ => AgentMode::All,
                };
            }
            if ov.color.is_some() {
                entry.color = ov.color.clone();
            }
            if let Some(hidden) = ov.hidden {
                entry.hidden = hidden;
            }
            if ov.steps.is_some() {
                entry.steps = ov.steps;
            }
            if let Some(cm) = ov.code_mode {
                entry.code_mode = cm;
            }
            if let Some(ex) = &ov.code_mode_exclude {
                entry.code_mode_exclude = ex.clone();
            }
            if let Some(p) = &ov.permission {
                let extra = permission::from_config_value(p);
                entry.permission = permission::merge(&[&entry.permission, &extra]);
            }
            for (k, v) in &ov.options {
                entry.options.insert(k.clone(), v.clone());
            }
        }

        Self { agents }
    }

    pub fn get(&self, name: &str) -> Option<&AgentInfo> {
        self.agents.get(name)
    }

    pub fn list(&self) -> Vec<&AgentInfo> {
        self.agents.values().collect()
    }

    pub fn default_agent<'a>(&'a self, cfg: &'a Config) -> &'a str {
        if let Some(name) = &cfg.default_agent
            && self.agents.contains_key(name)
        {
            return name;
        }
        "build"
    }
}

/// Parse `provider/model` with an optional `@variant` reasoning effort
/// (for example `mistral/mistral-5-nano@max`).
pub fn parse_model_ref(raw: &str) -> Option<ModelRef> {
    let raw = raw.trim();
    let (base, variant) = match raw.rsplit_once('@') {
        Some((base, variant)) if !variant.is_empty() && !base.ends_with('/') => {
            (base, Some(variant.to_string()))
        }
        _ => (raw, None),
    };
    let (provider, model) = base.split_once('/')?;
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    Some(ModelRef {
        provider_id: provider.to_string(),
        model_id: model.to_string(),
        variant,
    })
}

pub fn split_frontmatter(raw: &str) -> Option<(Value, &str)> {
    let trimmed = raw
        .strip_prefix("---\n")
        .or_else(|| raw.strip_prefix("---\r\n"))?;
    let end = trimmed.find("\n---")?;
    let yaml_src = &trimmed[..end];
    let body = &trimmed[end + 4..].trim_start_matches(['\r', '\n']);
    let val: Value = serde_yaml::from_str(yaml_src).ok()?;
    Some((val, body))
}

fn parse_markdown_agent(
    path: &Path,
    defaults: &[permission::Rule],
    user_perm: &[permission::Rule],
) -> Option<AgentInfo> {
    let raw = fs::read_to_string(path).ok()?;
    let (meta, body) = split_frontmatter(&raw)?;
    let name = meta
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string)
        })?;

    let mode = match meta.get("mode").and_then(|v| v.as_str()) {
        Some("primary") => AgentMode::Primary,
        Some("subagent") => AgentMode::Subagent,
        _ => AgentMode::All,
    };
    let perm = meta
        .get("permission")
        .map(permission::from_config_value)
        .unwrap_or_default();

    Some(AgentInfo {
        name,
        description: meta
            .get("description")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        mode,
        native: false,
        hidden: meta
            .get("hidden")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        temperature: meta
            .get("temperature")
            .and_then(|v| v.as_f64())
            .map(|f| f as f32),
        top_p: meta.get("top_p").and_then(|v| v.as_f64()).map(|f| f as f32),
        color: meta
            .get("color")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        permission: permission::merge(&[defaults, user_perm, &perm]),
        model: meta
            .get("model")
            .and_then(|v| v.as_str())
            .and_then(parse_model_ref),
        variant: meta
            .get("variant")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        prompt: if body.trim().is_empty() {
            None
        } else {
            Some(body.to_string())
        },
        steps: meta.get("steps").and_then(|v| v.as_u64()).map(|u| u as u32),
        code_mode: meta
            .get("codeMode")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        code_mode_exclude: Vec::new(),
        options: BTreeMap::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_model_ref_with_reasoning_variant() {
        let m = parse_model_ref("mistral/mistral-5-nano@max").unwrap();
        assert_eq!(m.provider_id, "mistral");
        assert_eq!(m.model_id, "mistral-5-nano");
        assert_eq!(m.variant.as_deref(), Some("max"));
        let plain = parse_model_ref("llama/glimmer").unwrap();
        assert!(plain.variant.is_none());
    }
}
