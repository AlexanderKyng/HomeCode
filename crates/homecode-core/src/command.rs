use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agent::split_frontmatter;
use crate::config::Config;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandDef {
    pub name: String,
    pub description: Option<String>,
    pub template: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub subtask: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CommandRegistry {
    commands: BTreeMap<String, CommandDef>,
}

impl CommandRegistry {
    pub fn build(cfg: &Config, workspace_dir: &Path, config_dirs: &[PathBuf]) -> Self {
        let mut commands = BTreeMap::new();

        commands.insert(
            "init".to_string(),
            CommandDef {
                name: "init".to_string(),
                description: Some("Create or update AGENTS.md for this repository".to_string()),
                template: "Analyze this repository structure, build/test commands, and conventions, then create or update `AGENTS.md` concisely.".to_string(),
                agent: None,
                model: None,
                subtask: false,
            },
        );
        commands.insert(
            "review".to_string(),
            CommandDef {
                name: "review".to_string(),
                description: Some("Review uncommitted changes or a branch/commit".to_string()),
                template: "Review the current changes (`git status` / `git diff` or $ARGUMENTS) for correctness, regressions, edge cases, and missing tests.".to_string(),
                agent: None,
                model: None,
                subtask: false,
            },
        );

        let mut search_dirs = config_dirs.to_vec();
        let ws_dot = workspace_dir.join(".homecode");
        if !search_dirs.contains(&ws_dot) && ws_dot.exists() {
            search_dirs.push(ws_dot);
        }
        for base in search_dirs {
            for sub in ["command", "commands"] {
                let dir = base.join(sub);
                if let Ok(entries) = fs::read_dir(&dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.extension().and_then(|e| e.to_str()) == Some("md")
                            && let Some(cmd) = parse_command_md(&path)
                        {
                            commands.insert(cmd.name.clone(), cmd);
                        }
                    }
                }
            }
        }

        for (name, val) in &cfg.command {
            if let Some(template) = val.get("template").and_then(|v| v.as_str()) {
                commands.insert(
                    name.clone(),
                    CommandDef {
                        name: name.clone(),
                        description: val
                            .get("description")
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                        template: template.to_string(),
                        agent: val
                            .get("agent")
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                        model: val
                            .get("model")
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                        subtask: val
                            .get("subtask")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                    },
                );
            }
        }

        Self { commands }
    }

    pub fn get(&self, name: &str) -> Option<&CommandDef> {
        self.commands.get(name)
    }

    pub fn list(&self) -> Vec<&CommandDef> {
        self.commands.values().collect()
    }
}

fn parse_command_md(path: &Path) -> Option<CommandDef> {
    let raw = fs::read_to_string(path).ok()?;
    let (meta, body) = split_frontmatter(&raw)?;
    let name = path.file_stem()?.to_str()?.to_string();
    Some(CommandDef {
        name,
        description: meta
            .get("description")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        template: body.to_string(),
        agent: meta
            .get("agent")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        model: meta
            .get("model")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        subtask: meta
            .get("subtask")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    })
}
