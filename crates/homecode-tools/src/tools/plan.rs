use std::collections::BTreeMap;
use std::fs;

use async_trait::async_trait;
use homecode_core::bus::BusEvent;
use homecode_core::ir::{TodoItem, TodoPriority, TodoStatus};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tool::{Tool, ToolContext, ToolOutput};

#[derive(Debug, Deserialize)]
struct PlanExitArgs {
    plan: String,
    summary: Vec<String>,
}

pub struct PlanEnterTool;
pub struct PlanExitTool;

#[async_trait]
impl Tool for PlanEnterTool {
    fn id(&self) -> &'static str {
        "plan_enter"
    }

    fn description(&self) -> String {
        "Switch the active session into read-only Plan mode after user confirmation.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let answer = ctx
            .questions
            .ask(
                &ctx.session_id,
                json!([{
                    "question": "Switch to Plan mode to explore and design a plan before editing?",
                    "header": "Plan mode",
                    "options": [
                        { "label": "Yes", "description": "Switch to read-only plan mode" },
                        { "label": "No", "description": "Stay in build mode" }
                    ]
                }]),
            )
            .await?;

        let mut metadata = BTreeMap::new();
        metadata.insert("switchAgent".into(), json!("plan"));
        metadata.insert("answer".into(), answer);

        Ok(ToolOutput {
            title: "Entered plan mode".into(),
            output: "Switched to plan mode. Explore the codebase and call `plan_exit` when ready."
                .into(),
            metadata,
            ..Default::default()
        })
    }
}

#[async_trait]
impl Tool for PlanExitTool {
    fn id(&self) -> &'static str {
        "plan_exit"
    }

    fn description(&self) -> String {
        "Submit a complete Markdown implementation plan (with `## TODO` checklist) and request user approval to switch back to Build mode.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "plan": { "type": "string", "description": "Markdown plan containing a `## TODO` section with `- [ ] ...` items" },
                "summary": { "type": "array", "items": { "type": "string" }, "description": "Concise summary bullets shown to the user" }
            },
            "required": ["plan", "summary"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: PlanExitArgs = serde_json::from_value(args)
            .map_err(|e| format!("Invalid plan_exit parameters: {e}"))?;

        let todos = parse_todo_items(&params.plan);
        if todos.is_empty() {
            return Err("Plan must include a `## TODO` checklist with at least one `- [ ] ...` item.".into());
        }

        let plan_dir = ctx.paths.data.join("plans");
        let _ = fs::create_dir_all(&plan_dir);
        let plan_file = plan_dir.join(format!("{}.md", ctx.session_id));
        fs::write(&plan_file, &params.plan)
            .map_err(|e| format!("Failed to save plan file: {e}"))?;

        let answer = ctx
            .questions
            .ask(
                &ctx.session_id,
                json!([{
                    "question": format!("Approve plan?\n\n{}", params.summary.iter().map(|s| format!("- {s}")).collect::<Vec<_>>().join("\n")),
                    "header": "Approve plan",
                    "options": [
                        { "label": "Approve", "description": "Switch to build mode and execute" },
                        { "label": "Revise", "description": "Stay in plan mode and refine" }
                    ]
                }]),
            )
            .await?;

        ctx.store
            .replace_todos(&ctx.session_id, &todos)
            .map_err(|e| format!("Failed to save plan TODOs: {e}"))?;
        ctx.bus.publish(BusEvent::TodoUpdated {
            session_id: ctx.session_id.clone(),
            todos: todos.clone(),
        });

        let mut metadata = BTreeMap::new();
        metadata.insert("switchAgent".into(), json!("build"));
        metadata.insert("planFile".into(), json!(plan_file.display().to_string()));
        metadata.insert("answer".into(), answer);

        Ok(ToolOutput {
            title: "Plan approved".into(),
            output: format!(
                "Plan saved to {} with {} TODO item(s). Switched to build mode.",
                plan_file.display(),
                todos.len()
            ),
            metadata,
            ..Default::default()
        })
    }
}

fn parse_todo_items(plan: &str) -> Vec<TodoItem> {
    plan.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let content = trimmed
                .strip_prefix("- [ ] ")
                .or_else(|| trimmed.strip_prefix("* [ ] "))?;
            Some(TodoItem {
                content: content.trim().to_string(),
                status: TodoStatus::Pending,
                priority: TodoPriority::Medium,
            })
        })
        .collect()
}
