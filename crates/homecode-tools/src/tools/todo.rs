use async_trait::async_trait;
use homecode_core::bus::BusEvent;
use homecode_core::ir::TodoItem;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tool::{Tool, ToolContext, ToolOutput};

#[derive(Debug, Deserialize)]
struct TodoArgs {
    todos: Vec<TodoItem>,
}

pub struct TodoWriteTool;

#[async_trait]
impl Tool for TodoWriteTool {
    fn id(&self) -> &'static str {
        "todowrite"
    }

    fn description(&self) -> String {
        "Track tasks for the current session. Use for multi-step work, such as a task with three or more distinct steps. Write the list as soon as the steps are known, then keep it current as work progresses: keep exactly one item in_progress, and after each step finishes, mark it completed and the next one in_progress — never save updates for the end. `todos` replaces the full list — include every item you want to keep.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "todos": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "content": { "type": "string" },
                            "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "cancelled"] },
                            "priority": { "type": "string", "enum": ["low", "medium", "high"] }
                        },
                        "required": ["content", "status", "priority"]
                    }
                }
            },
            "required": ["todos"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: TodoArgs = serde_json::from_value(args)
            .map_err(|e| format!("Invalid todowrite parameters: {e}"))?;

        ctx.store
            .replace_todos(&ctx.session_id, &params.todos)
            .map_err(|e| format!("Failed to persist todos: {e}"))?;

        ctx.bus.publish(BusEvent::TodoUpdated {
            session_id: ctx.session_id.clone(),
            todos: params.todos.clone(),
        });

        Ok(ToolOutput {
            title: format!("Updated {} todo item(s)", params.todos.len()),
            output: serde_json::to_string_pretty(&params.todos).unwrap_or_default(),
            ..Default::default()
        })
    }
}
