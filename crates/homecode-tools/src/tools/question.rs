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
        "Ask the user questions with structured options and wait for their answers. Put every blocking decision in this call, one question per decision. A decision is blocking when only the user can settle it (not the request, the code, or the project's conventions) and its answer changes what you do next; settle the rest yourself. The user may not have read your tool output, so make each item self-contained: write a short, direct question naming the subject, and put supporting background (status, findings, links, why you ask) in `context`. When you have a clear recommendation, put that option first and set `recommended: true` on it instead of writing \"(Recommended)\" in the label.".to_string()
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
                            "context": { "type": "string", "description": "Self-contained background: status, findings, links, why the decision is needed" },
                            "options": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "label": { "type": "string" },
                                        "description": { "type": "string" },
                                        "recommended": { "type": "boolean", "description": "Set true on the single recommended option, which must be listed first" }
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

        let answers = ctx.questions.ask(&ctx.session_id, params.questions).await?;

        Ok(ToolOutput {
            title: "User answered".into(),
            output: serde_json::to_string_pretty(&answers).unwrap_or_else(|_| answers.to_string()),
            ..Default::default()
        })
    }
}
