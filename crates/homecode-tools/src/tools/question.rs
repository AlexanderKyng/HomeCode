use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tool::{Tool, ToolContext, ToolOutput};

#[derive(Debug, Deserialize)]
struct QuestionArgs {
    questions: Value,
}

pub struct QuestionTool;

#[async_trait]
impl Tool for QuestionTool {
    fn id(&self) -> &'static str {
        "question"
    }

    fn description(&self) -> String {
        "Ask the user one or more structured questions and wait for their answers.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": { "type": "string" },
                            "header": { "type": "string" },
                            "options": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "label": { "type": "string" },
                                        "description": { "type": "string" }
                                    },
                                    "required": ["label"]
                                }
                            },
                            "multiple": { "type": "boolean" }
                        },
                        "required": ["question", "options"]
                    }
                }
            },
            "required": ["questions"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: QuestionArgs = serde_json::from_value(args)
            .map_err(|e| format!("Invalid question parameters: {e}"))?;

        let answers = ctx
            .questions
            .ask(&ctx.session_id, params.questions)
            .await?;

        Ok(ToolOutput {
            title: "User answered".into(),
            output: serde_json::to_string_pretty(&answers).unwrap_or_else(|_| answers.to_string()),
            ..Default::default()
        })
    }
}
