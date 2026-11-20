use std::collections::BTreeMap;
use std::fs;

use async_trait::async_trait;
use homecode_core::bus::BusEvent;
use serde::Deserialize;
use serde_json::{Value, json};
use similar::TextDiff;

use crate::hash;
use crate::tool::{Tool, ToolContext, ToolOutput};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteArgs {
    file_path: String,
    content: String,
}

pub struct WriteTool;

#[async_trait]
impl Tool for WriteTool {
    fn id(&self) -> &'static str {
        "write"
    }

    fn description(&self) -> String {
        "Create a new file or overwrite an existing file with the provided content. Returns updated FNV-1a hashed lines for immediate follow-up `edit` calls.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "filePath": { "type": "string", "description": "Absolute or workspace-relative path to write" },
                "content": { "type": "string", "description": "Full file content to write" }
            },
            "required": ["filePath", "content"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: WriteArgs =
            serde_json::from_value(args).map_err(|e| format!("Invalid write parameters: {e}"))?;
        let target = ctx.resolve_path(&params.file_path);
        ctx.assert_yolo_path_allowed(&target)?;

        if let Err(err) = ctx.assert_in_workspace(&target) {
            ctx.ask_permission(
                "external_directory",
                vec![target.display().to_string()],
                vec![target.parent().unwrap_or(&target).display().to_string()],
                json!({ "filePath": target.display().to_string(), "reason": err }),
            )
            .await?;
        }

        let old_content = fs::read_to_string(&target).unwrap_or_default();
        let diff = TextDiff::from_lines(&old_content, &params.content)
            .unified_diff()
            .header(&target.display().to_string(), &target.display().to_string())
            .to_string();

        ctx.ask_permission(
            "edit",
            vec![target.display().to_string()],
            vec!["*".to_string()],
            json!({ "filepath": target.display().to_string(), "diff": diff }),
        )
        .await?;

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create parent dir '{}': {e}", parent.display()))?;
        }

        fs::write(&target, &params.content)
            .map_err(|e| format!("Failed to write '{}': {e}", target.display()))?;

        ctx.bus.publish(BusEvent::FileEdited {
            file: target.display().to_string(),
        });

        let hashed = hash::format_hashed_lines(&params.content, 1);
        let mut metadata = BTreeMap::new();
        metadata.insert("diff".into(), json!(diff));

        Ok(ToolOutput {
            title: target.display().to_string(),
            output: format!(
                "Wrote {} bytes to {}.\n{}",
                params.content.len(),
                target.display(),
                hashed.output
            ),
            metadata,
            ..Default::default()
        })
    }
}
