use async_trait::async_trait;
use ignore::WalkBuilder;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tool::{Tool, ToolContext, ToolOutput};

#[derive(Debug, Deserialize)]
struct SkillArgs {
    name: String,
}

pub struct SkillTool;

#[async_trait]
impl Tool for SkillTool {
    fn id(&self) -> &'static str {
        "skill"
    }

    fn description(&self) -> String {
        "Load a specialized skill's full instructions and bundled file list by name. Call it only with a name listed in the available skills catalog. If a request matches a skill description, load that skill before using related tools.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Name of the skill to load" }
            },
            "required": ["name"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: SkillArgs =
            serde_json::from_value(args).map_err(|e| format!("Invalid skill parameters: {e}"))?;

        let skill = ctx
            .skills
            .get(&params.name)
            .ok_or_else(|| format!("Skill '{}' not found", params.name))?;

        let mut files = Vec::new();
        if let Some(dir) = skill.location.parent() {
            for entry in WalkBuilder::new(dir).max_depth(Some(3)).build().flatten() {
                if entry.path().is_file() && entry.path() != skill.location {
                    files.push(entry.path().display().to_string());
                    if files.len() >= 10 {
                        break;
                    }
                }
            }
        }

        let file_block = if files.is_empty() {
            String::new()
        } else {
            format!("\n<skill_files>\n{}\n</skill_files>", files.join("\n"))
        };

        let output = format!(
            "<skill_content name=\"{}\">\n# Skill: {}\n\n{}\n{}\n</skill_content>",
            skill.name, skill.name, skill.content, file_block
        );

        Ok(ToolOutput {
            title: format!("Loaded skill: {}", skill.name),
            output,
            ..Default::default()
        })
    }
}
