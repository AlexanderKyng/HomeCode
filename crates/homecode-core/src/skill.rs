use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agent::split_frontmatter;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub location: PathBuf,
    pub content: String,
}

#[derive(Debug, Clone, Default)]
pub struct SkillRegistry {
    skills: BTreeMap<String, SkillInfo>,
}

impl SkillRegistry {
    pub fn discover(workspace_dir: &Path, config_dirs: &[PathBuf]) -> Self {
        let mut skills = BTreeMap::new();
        let mut roots = Vec::new();

        for base in config_dirs {
            roots.push(base.join("skill"));
            roots.push(base.join("skills"));
        }
        for rel in [
            ".homecode/skill",
            ".homecode/skills",
            ".agents/skills",
            ".claude/skills",
        ] {
            let candidate = workspace_dir.join(rel);
            if !roots.contains(&candidate) {
                roots.push(candidate);
            }
        }

        for root in roots {
            if !root.exists() {
                continue;
            }
            scan_skill_dir(&root, &mut skills);
        }

        Self { skills }
    }

    pub fn get(&self, name: &str) -> Option<&SkillInfo> {
        self.skills.get(name)
    }

    pub fn list(&self) -> Vec<&SkillInfo> {
        self.skills.values().collect()
    }

    pub fn format_for_prompt(&self, verbose: bool) -> String {
        if self.skills.is_empty() {
            return String::new();
        }
        let mut lines = Vec::new();
        if verbose {
            lines.push("<available_skills>".to_string());
            for skill in self.skills.values() {
                lines.push(format!(
                    "  <skill>\n    <name>{}</name>\n    <description>{}</description>\n    <location>{}</location>\n  </skill>",
                    skill.name,
                    skill.description,
                    skill.location.display()
                ));
            }
            lines.push("</available_skills>".to_string());
        } else {
            for skill in self.skills.values() {
                lines.push(format!("- **{}**: {}", skill.name, skill.description));
            }
        }
        lines.join("\n")
    }
}

fn scan_skill_dir(dir: &Path, out: &mut BTreeMap<String, SkillInfo>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let skill_md = path.join("SKILL.md");
            if skill_md.is_file() {
                if let Some(info) = parse_skill(&skill_md) {
                    out.insert(info.name.clone(), info);
                }
            } else {
                scan_skill_dir(&path, out);
            }
        }
    }
}

fn parse_skill(path: &Path) -> Option<SkillInfo> {
    let raw = fs::read_to_string(path).ok()?;
    let (meta, body) = split_frontmatter(&raw)?;
    let name = meta
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| {
            path.parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .map(str::to_string)
        })?;
    let description = meta
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Some(SkillInfo {
        name,
        description,
        location: path.to_path_buf(),
        content: body.to_string(),
    })
}
