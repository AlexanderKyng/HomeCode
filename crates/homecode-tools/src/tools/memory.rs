use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tool::{Tool, ToolContext, ToolOutput};

#[derive(Debug, Deserialize)]
struct MemoryArgs {
    subtool: String,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    wing: Option<String>,
    #[serde(default)]
    topic: Option<String>,
    #[serde(default)]
    room: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    agent_name: Option<String>,
    #[serde(default)]
    last_n: Option<usize>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    tool_name: Option<String>,
    #[serde(default)]
    context: Option<String>,
}

pub struct MemoryTool;

#[async_trait]
impl Tool for MemoryTool {
    fn id(&self) -> &'static str {
        "memory"
    }

    fn description(&self) -> String {
        "Native HomeMem companion tool (`search`, `write`, `read`, `status`, `policy_list`, `policy_check`, `skill_list`). Delegates directly to the background `homemem` companion daemon/CLI when installed.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "subtool": {
                    "type": "string",
                    "enum": ["search", "write", "read", "status", "policy_list", "policy_check", "skill_list"]
                },
                "query": { "type": "string" },
                "scope": { "type": "string", "description": "Memory scope (alias: wing)" },
                "wing": { "type": "string", "description": "Legacy alias for scope" },
                "topic": { "type": "string", "description": "Memory topic (alias: room)" },
                "room": { "type": "string", "description": "Legacy alias for topic" },
                "limit": { "type": "integer" },
                "content": { "type": "string" },
                "author": { "type": "string" },
                "agent_name": { "type": "string" },
                "last_n": { "type": "integer" },
                "command": { "type": "string", "description": "Shell command for policy_check" },
                "tool_name": { "type": "string", "description": "Tool name for policy_check" },
                "context": { "type": "string", "description": "Extra context for policy_check" }
            },
            "required": ["subtool"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: MemoryArgs =
            serde_json::from_value(args).map_err(|e| format!("Invalid memory parameters: {e}"))?;

        if !ctx.companions.homemem.is_available() {
            return Ok(ToolOutput {
                title: "HomeMem unavailable".into(),
                output: "HomeMem companion binary was not detected on this system.".into(),
                ..Default::default()
            });
        }

        let default_scope = ctx
            .worktree
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "default".to_string());
        let explicit_scope = params.scope.clone().or_else(|| params.wing.clone());
        let scope = explicit_scope.clone().unwrap_or(default_scope);
        let topic = params.topic.clone().or_else(|| params.room.clone());
        let author = params
            .author
            .as_deref()
            .or(params.agent_name.as_deref())
            .unwrap_or(&ctx.agent);

        let payload = match params.subtool.as_str() {
            "search" => {
                let query = params
                    .query
                    .as_deref()
                    .filter(|q| !q.trim().is_empty())
                    .ok_or_else(|| "'query' is required for memory search".to_string())?;
                json!({
                    "query": query,
                    "scope": scope,
                    "topic": topic,
                    "limit": params.limit.unwrap_or(5).clamp(1, 10),
                })
            }
            "write" => {
                let content = params
                    .content
                    .as_deref()
                    .filter(|c| !c.trim().is_empty())
                    .ok_or_else(|| "'content' is required for memory write".to_string())?;
                json!({
                    "content": content,
                    "scope": scope,
                    "topic": topic.as_deref().unwrap_or("general"),
                    "author": author,
                    "session_id": ctx.session_id,
                    "producer": "homecode-rust",
                    "workspace_id": ctx.worktree.display().to_string(),
                })
            }
            "read" => {
                json!({
                    "scope": explicit_scope,
                    "limit": params.last_n.or(params.limit).unwrap_or(10).clamp(1, 100),
                })
            }
            "policy_list" => {
                json!({
                    "scope": explicit_scope.as_deref().unwrap_or("shared"),
                })
            }
            "policy_check" => {
                json!({
                    "scope": explicit_scope.as_deref().unwrap_or("shared"),
                    "command": params.command,
                    "tool_name": params.tool_name,
                    "context": params.context.or(params.content).or(params.query).unwrap_or_default(),
                })
            }
            "skill_list" => {
                json!({
                    "scope": explicit_scope.as_deref().unwrap_or("shared"),
                })
            }
            "status" => json!({}),
            other => return Err(format!("Unsupported memory subtool '{other}'")),
        };

        let result = ctx
            .companions
            .homemem
            .request(&params.subtool, payload)
            .await?;

        let mut metadata = BTreeMap::new();
        metadata.insert("subtool".into(), json!(params.subtool));
        metadata.insert("scope".into(), json!(scope));

        Ok(ToolOutput {
            title: format!("memory.{}", params.subtool),
            output: serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string()),
            metadata,
            ..Default::default()
        })
    }
}
