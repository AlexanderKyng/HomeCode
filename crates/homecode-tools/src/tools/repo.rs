use std::path::PathBuf;
use std::process::Stdio;

use async_trait::async_trait;
use ignore::WalkBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::process::Command;

use crate::tool::{Tool, ToolContext, ToolOutput};

#[derive(Debug, Deserialize)]
struct RepoCloneArgs {
    repository: String,
    #[serde(default)]
    refresh: bool,
    #[serde(default)]
    branch: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RepoOverviewArgs {
    #[serde(default)]
    path: Option<String>,
    #[serde(default = "default_depth")]
    depth: usize,
}

fn default_depth() -> usize {
    3
}

pub struct RepoCloneTool;
pub struct RepoOverviewTool;

#[async_trait]
impl Tool for RepoCloneTool {
    fn id(&self) -> &'static str {
        "repo_clone"
    }

    fn description(&self) -> String {
        "Clone or refresh a remote Git repository into HomeCode's read-only reference cache."
            .to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "repository": { "type": "string", "description": "Git URL or owner/repo shorthand" },
                "refresh": { "type": "boolean" },
                "branch": { "type": "string" }
            },
            "required": ["repository"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: RepoCloneArgs = serde_json::from_value(args)
            .map_err(|e| format!("Invalid repo_clone parameters: {e}"))?;
        homecode_core::privacy::check_network_tool(&ctx.config.privacy, "repo_clone")?;

        let url = if params.repository.contains("://") || params.repository.starts_with("git@") {
            params.repository.clone()
        } else {
            format!("https://github.com/{}.git", params.repository)
        };

        let mut hasher = Sha256::new();
        hasher.update(url.as_bytes());
        let slug = format!("{:x}", hasher.finalize());
        let dest = ctx.paths.repos.join(&slug[..16]);

        if dest.exists() {
            if params.refresh {
                let mut cmd = Command::new("git");
                cmd.args(["-C", &dest.display().to_string(), "fetch", "--depth=1"]);
                let out = cmd.output().await.map_err(|e| e.to_string())?;
                if !out.status.success() {
                    return Err(String::from_utf8_lossy(&out.stderr).into_owned());
                }
            }
        } else {
            if let Some(parent) = dest.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let mut cmd = Command::new("git");
            cmd.args(["clone", "--depth=1"]);
            if let Some(b) = &params.branch {
                cmd.args(["--branch", b]);
            }
            cmd.arg(&url).arg(&dest).stdin(Stdio::null());
            let out = cmd.output().await.map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).into_owned());
            }
        }

        Ok(ToolOutput {
            title: format!("Cloned {}", params.repository),
            output: format!("Repository cached at {}", dest.display()),
            ..Default::default()
        })
    }
}

#[async_trait]
impl Tool for RepoOverviewTool {
    fn id(&self) -> &'static str {
        "repo_overview"
    }

    fn description(&self) -> String {
        "Inspect the directory tree, git branch/HEAD, and manifest files of a repository."
            .to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "depth": { "type": "integer", "minimum": 1, "maximum": 6 }
            }
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: RepoOverviewArgs = serde_json::from_value(args)
            .map_err(|e| format!("Invalid repo_overview parameters: {e}"))?;

        let target = params
            .path
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| ctx.worktree.clone());

        let depth = params.depth.clamp(1, 6);
        let mut lines = Vec::new();
        for entry in WalkBuilder::new(&target)
            .max_depth(Some(depth))
            .build()
            .flatten()
        {
            let p = entry.path();
            if p == target {
                continue;
            }
            let rel = p.strip_prefix(&target).unwrap_or(p);
            let suffix = if p.is_dir() { "/" } else { "" };
            lines.push(format!("{}{suffix}", rel.display()));
            if lines.len() >= 200 {
                break;
            }
        }

        Ok(ToolOutput {
            title: target.display().to_string(),
            output: lines.join("\n"),
            ..Default::default()
        })
    }
}
