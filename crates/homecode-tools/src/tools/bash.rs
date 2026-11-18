use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use homecode_core::permission::bash_prefix;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::tool::{Tool, ToolContext, ToolOutput};
use crate::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, truncate_output};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;

#[derive(Debug, Deserialize)]
struct BashArgs {
    command: String,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    workdir: Option<String>,
    description: String,
}

pub struct BashTool;

#[async_trait]
impl Tool for BashTool {
    fn id(&self) -> &'static str {
        "bash"
    }

    fn description(&self) -> String {
        "Execute a shell command in the workspace with timeout, permission checks, and output truncation.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "Shell command to execute" },
                "timeout": { "type": "integer", "minimum": 1, "description": "Optional timeout in milliseconds (default: 120000)" },
                "workdir": { "type": "string", "description": "Optional working directory (defaults to workspace)" },
                "description": { "type": "string", "description": "Short description of what the command does" }
            },
            "required": ["command", "description"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: BashArgs =
            serde_json::from_value(args).map_err(|e| format!("Invalid bash parameters: {e}"))?;

        let cwd = params
            .workdir
            .as_deref()
            .map(|w| ctx.resolve_path(w))
            .unwrap_or_else(|| ctx.workspace_dir.clone());

        if let Err(err) = ctx.assert_in_workspace(&cwd) {
            ctx.ask_permission(
                "external_directory",
                vec![cwd.display().to_string()],
                vec![cwd.display().to_string()],
                json!({ "workdir": cwd.display().to_string(), "reason": err }),
            )
            .await?;
        }

        let tokens: Vec<&str> = params.command.split_whitespace().collect();
        let prefix = bash_prefix(&tokens);
        let always_pattern = if prefix.is_empty() {
            "*".to_string()
        } else {
            format!("{} *", prefix.join(" "))
        };

        ctx.ask_permission(
            "bash",
            vec![params.command.clone()],
            vec![always_pattern],
            json!({ "command": params.command, "description": params.description }),
        )
        .await?;

        let timeout_ms = params.timeout.unwrap_or(DEFAULT_TIMEOUT_MS);
        let shell_bin = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.ends_with("fish") && !s.ends_with("nu") && !s.is_empty())
            .unwrap_or_else(|| {
                if cfg!(windows) {
                    "cmd.exe".to_string()
                } else {
                    "/bin/bash".to_string()
                }
            });

        let mut cmd = Command::new(&shell_bin);
        if cfg!(windows) {
            cmd.args(["/C", &params.command]);
        } else {
            cmd.args(["-c", &params.command]);
        }
        cmd.current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn shell '{shell_bin}': {e}"))?;

        let mut stdout = child.stdout.take();
        let mut stderr = child.stderr.take();

        let read_all = async {
            let mut out_buf = Vec::new();
            let mut err_buf = Vec::new();
            let (r1, r2, status) = tokio::join!(
                async {
                    if let Some(ref mut s) = stdout {
                        let _ = s.read_to_end(&mut out_buf).await;
                    }
                },
                async {
                    if let Some(ref mut s) = stderr {
                        let _ = s.read_to_end(&mut err_buf).await;
                    }
                },
                child.wait()
            );
            let _ = (r1, r2);
            (status, out_buf, err_buf)
        };

        let timed_out;
        let (exit_code, combined) = match tokio::time::timeout(
            Duration::from_millis(timeout_ms),
            read_all,
        )
        .await
        {
            Ok((status_res, out_buf, err_buf)) => {
                timed_out = false;
                let code = status_res
                    .map(|s| s.code().unwrap_or(-1))
                    .unwrap_or(-1);
                let mut text = String::from_utf8_lossy(&out_buf).into_owned();
                let err_text = String::from_utf8_lossy(&err_buf);
                if !err_text.is_empty() {
                    if !text.is_empty() && !text.ends_with('\n') {
                        text.push('\n');
                    }
                    text.push_str(&err_text);
                }
                (Some(code), text)
            }
            Err(_) => {
                timed_out = true;
                let _ = child.kill().await;
                (
                    None,
                    format!("Command timed out after {timeout_ms}ms."),
                )
            }
        };

        let overflow_dir = ctx.paths.data.join("tool-output");
        let trunc = truncate_output(
            &combined,
            &overflow_dir,
            DEFAULT_MAX_LINES,
            DEFAULT_MAX_BYTES,
        );

        let mut metadata = BTreeMap::new();
        metadata.insert("exit".into(), json!(exit_code));
        metadata.insert("timedOut".into(), json!(timed_out));
        metadata.insert("truncated".into(), json!(trunc.truncated));
        if let Some(p) = trunc.output_path {
            metadata.insert("outputPath".into(), json!(p));
        }

        let final_output = match exit_code {
            Some(0) => {
                if trunc.content.is_empty() {
                    "(command completed with exit code 0 and no output)".to_string()
                } else {
                    trunc.content
                }
            }
            Some(code) => format!("{}\n\nExit code: {code}", trunc.content),
            None => trunc.content,
        };

        Ok(ToolOutput {
            title: params.description,
            output: final_output,
            metadata,
            ..Default::default()
        })
    }
}
