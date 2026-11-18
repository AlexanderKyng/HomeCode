use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tool::{Tool, ToolContext, ToolOutput};

#[derive(Debug, Deserialize)]
struct TaskArgs {
    description: String,
    prompt: String,
    subagent_type: String,
    #[serde(default)]
    task_id: Option<String>,
}

pub struct TaskTool;

#[async_trait]
impl Tool for TaskTool {
    fn id(&self) -> &'static str {
        "task"
    }

    fn description(&self) -> String {
        "Launch or resume a subagent task in an isolated child session for exploration or parallel sub-problems.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "description": { "type": "string", "description": "Short 3-5 word summary of the task" },
                "prompt": { "type": "string", "description": "Detailed task instructions for the subagent" },
                "subagent_type": { "type": "string", "description": "Subagent name (e.g. explore, general)" },
                "task_id": { "type": "string", "description": "Optional existing subagent session ID to resume" }
            },
            "required": ["description", "prompt", "subagent_type"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: TaskArgs =
            serde_json::from_value(args).map_err(|e| format!("Invalid task parameters: {e}"))?;

        ctx.ask_permission(
            "task",
            vec![params.subagent_type.clone()],
            vec!["*".to_string()],
            json!({ "description": params.description, "subagent_type": params.subagent_type }),
        )
        .await?;

        let runner = ctx
            .task_runner
            .as_ref()
            .ok_or_else(|| "Subagent runner is not wired into this context".to_string())?;

        let result = runner
            .run_subtask(
                &ctx.session_id,
                &params.subagent_type,
                &params.description,
                &params.prompt,
                params.task_id.as_deref(),
            )
            .await?;

        Ok(ToolOutput {
            title: params.description,
            output: result,
            ..Default::default()
        })
    }
}
