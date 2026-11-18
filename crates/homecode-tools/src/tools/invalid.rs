use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tool::{Tool, ToolContext, ToolOutput};

#[derive(Debug, Deserialize)]
struct InvalidArgs {
    tool: String,
    error: String,
}

pub struct InvalidTool;

#[async_trait]
impl Tool for InvalidTool {
    fn id(&self) -> &'static str {
        "invalid"
    }

    fn description(&self) -> String {
        "Internal tool used when tool call arguments fail validation.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "tool": { "type": "string" },
                "error": { "type": "string" }
            },
            "required": ["tool", "error"]
        })
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: InvalidArgs = serde_json::from_value(args)
            .unwrap_or(InvalidArgs {
                tool: "unknown".into(),
                error: "invalid arguments".into(),
            });
        Err(format!(
            "The arguments provided to tool `{}` are invalid: {}",
            params.tool, params.error
        ))
    }
}
