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
    wing: Option<String>,
    #[serde(default)]
    room: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    agent_name: Option<String>,
    #[serde(default)]
    last_n: Option<usize>,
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
                "wing": { "type": "string" },
                "room": { "type": "string" },
                "limit": { "type": "integer" },
                "content": { "type": "string" },
                "agent_name": { "type": "string" },
                "last_n": { "type": "integer" }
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

        let default_wing = ctx
            .worktree
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "default".to_string());
        let wing = params.wing.clone().unwrap_or(default_wing);

        let payload = match params.subtool.as_str() {
            "search" => {
                let query = params
                    .query
                    .as_deref()
                    .filter(|q| !q.trim().is_empty())
                    .ok_or_else(|| "'query' is required for memory search".to_string())?;
                json!({
                    "query": query,
                    "wing": wing,
                    "room": params.room,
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
                    "wing": wing,
                    "room": params.room.as_deref().unwrap_or("general"),
                    "author": params.agent_name.as_deref().unwrap_or(&ctx.agent),
                    "session_id": ctx.session_id,
                    "producer": "homecode-rust",
                    "workspace_id": ctx.worktree.display().to_string(),
                })
            }
            "read" => {
                json!({
                    "wing": params.wing,
                    "author": params.agent_name,
                    "limit": params.last_n.or(params.limit).unwrap_or(10).clamp(1, 100),
                })
            }
            "policy_list" | "policy_check" | "skill_list" => {
                json!({
                    "scope": wing,
                    "query": params.query,
                    "content": params.content,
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
        metadata.insert("wing".into(), json!(wing));

        Ok(ToolOutput {
            title: format!("memory.{}", params.subtool),
            output: serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string()),
            metadata,
            ..Default::default()
        })
    }
}
