use std::collections::BTreeMap;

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

        let answers = ctx
            .questions
            .ask(&ctx.session_id, params.questions.clone())
            .await?;
        let formatted = params
            .questions
            .as_array()
            .into_iter()
            .flat_map(|items| items.iter())
            .enumerate()
            .map(|(index, item)| {
                let question = item.get("question").and_then(Value::as_str).unwrap_or("");
                let answer = answers
                    .get(index)
                    .and_then(Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "Unanswered".to_string());
                format!("\"{question}\"=\"{answer}\"")
            })
            .collect::<Vec<_>>()
            .join(", ");
        let count = params
            .questions
            .as_array()
            .map(Vec::len)
            .unwrap_or_default();

        Ok(ToolOutput {
            title: format!(
                "Asked {count} question{}",
                if count == 1 { "" } else { "s" }
            ),
            output: format!(
                "User has answered your questions: {formatted}. You can now continue with the user's answers in mind."
            ),
            metadata: BTreeMap::from([("answers".to_string(), answers)]),
            ..Default::default()
        })
    }
}
