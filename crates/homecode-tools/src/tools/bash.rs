use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use homecode_core::bus::BusEvent;
use homecode_core::id::{self, Prefix};
use homecode_core::permission::bash_prefix;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::tool::{Tool, ToolContext, ToolOutput};
use crate::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, truncate_output};

fn default_timeout_ms() -> u64 {
    std::env::var("HOMECODE_BASH_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(300_000)
}

#[derive(Debug, Deserialize)]
struct BashArgs {
    command: String,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    workdir: Option<String>,
    description: String,
    #[serde(default)]
    background: bool,
}

pub struct BashTool;

#[async_trait]
impl Tool for BashTool {
    fn id(&self) -> &'static str {
        "bash"
    }

    fn description(&self) -> String {
        "Execute a shell command in the workspace. Linux commands run in a filesystem, process, network, and syscall sandbox. Prefer absolute paths: shell state (working directory, environment variables, functions) does not persist between calls. Prefer dedicated tools over shell utilities; use bash only when a dedicated tool cannot do the task. Set background=true for long-running work that should continue after this tool returns. Commands run under a permission model (allow/deny/ask); a denied command means the user declined it — adjust your approach, don't retry it verbatim.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "Shell command to execute" },
                "timeout": { "type": "integer", "minimum": 1, "description": "Optional foreground timeout in milliseconds (default: 300000, configurable with HOMECODE_BASH_TIMEOUT_MS)" },
                "workdir": { "type": "string", "description": "Optional working directory (defaults to workspace)" },
                "description": { "type": "string", "description": "Short description of what the command does" },
                "background": { "type": "boolean", "description": "Run independently and resume the agent automatically when complete" }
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

        #[cfg(target_os = "linux")]
        {
            let root = std::fs::canonicalize(&ctx.worktree)
                .map_err(|error| format!("Cannot resolve sandbox workspace: {error}"))?;
            let resolved_cwd = std::fs::canonicalize(&cwd)
                .map_err(|error| format!("Cannot resolve Bash working directory: {error}"))?;
            if !resolved_cwd.starts_with(&root) {
                return Err("Linux Bash sandbox only permits working directories inside the project worktree".into());
            }
        }

        if let Err(err) = ctx.assert_in_workspace(&cwd) {
            ctx.ask_permission(
                "external_directory",
                vec![cwd.display().to_string()],
                vec![cwd.display().to_string()],
                json!({ "workdir": cwd.display().to_string(), "reason": err }),
            )
            .await?;
        }

        let subcommands = split_shell_subcommands(&params.command);
        let mut always_patterns = Vec::new();
        for sub in &subcommands {
            let tokens: Vec<&str> = sub.split_whitespace().collect();
            for tok in tokens.iter().skip(1) {
                let cleaned = tok.trim_matches(|c| c == '"' || c == '\'');
                if (cleaned.starts_with('/') && !cleaned.starts_with("/dev/"))
                    || cleaned.starts_with("..")
                {
                    let resolved = if std::path::Path::new(cleaned).is_absolute() {
                        std::path::PathBuf::from(cleaned)
                    } else {
                        cwd.join(cleaned)
                    };
                    ctx.assert_in_workspace(&resolved)?;
                }
            }
            let prefix = bash_prefix(&tokens);
            let pat = if prefix.is_empty() {
                "*".to_string()
            } else {
                format!("{} *", prefix.join(" "))
            };
            if !always_patterns.contains(&pat) {
                always_patterns.push(pat);
            }
        }
        if always_patterns.is_empty() {
            always_patterns.push("*".to_string());
        }

        ctx.ask_permission(
            "bash",
            vec![params.command.clone()],
            always_patterns,
            json!({ "command": params.command, "description": params.description }),
        )
        .await?;

        let background_log = if params.background {
            let directory = ctx.paths.data.join("tool-output");
            std::fs::create_dir_all(&directory)
                .map_err(|e| format!("Failed to create background output directory: {e}"))?;
            let path = directory.join(format!("{}.log", id::ascending(Prefix::Job)));
            let file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .map_err(|e| format!("Failed to create background output file: {e}"))?;
            Some((path, file))
        } else {
            None
        };

        let timeout_ms = params.timeout.unwrap_or_else(default_timeout_ms);
        #[cfg(target_os = "linux")]
        let mut cmd = {
            let helper = crate::sandbox::helper_path()?;
            let mut command = Command::new(helper);
            command.args(crate::sandbox::helper_args(
                &ctx.worktree,
                &cwd,
                &params.command,
                &ctx.config.sandbox,
            ));
            command
        };

        #[cfg(not(target_os = "linux"))]
        let mut cmd = {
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
            let mut command = Command::new(&shell_bin);
            if cfg!(windows) {
                command.args(["/C", &params.command]);
            } else {
                command.args(["-c", &params.command]);
            }
            command
        };
        cmd.current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(if let Some((_, file)) = &background_log {
                Stdio::from(
                    file.try_clone()
                        .map_err(|e| format!("Failed to open background output: {e}"))?,
                )
            } else {
                Stdio::piped()
            })
            .stderr(if let Some((_, file)) = &background_log {
                Stdio::from(
                    file.try_clone()
                        .map_err(|e| format!("Failed to open background output: {e}"))?,
                )
            } else {
                Stdio::piped()
            })
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to start sandboxed shell command: {e}"))?;

        if params.background {
            let task_id = id::ascending(Prefix::Job);
            let output_path = background_log
                .as_ref()
                .map(|(path, _)| path.display().to_string())
                .unwrap_or_default();
            ctx.bus.publish(BusEvent::BackgroundTaskStarted {
                session_id: ctx.session_id.clone(),
                task_id: task_id.clone(),
                description: params.description.clone(),
            });
            let session_id = ctx.session_id.clone();
            let description = params.description.clone();
            let bus = ctx.bus.clone();
            let completed_task_id = task_id.clone();
            tokio::spawn(async move {
                let status = child.wait().await.ok();
                let output_tail = read_output_tail(&output_path);
                bus.publish(BusEvent::BackgroundTaskCompleted {
                    session_id,
                    task_id: completed_task_id,
                    description,
                    output_path,
                    output_tail,
                    exit_code: status.and_then(|s| s.code()),
                });
            });
            return Ok(ToolOutput {
                title: params.description,
                output: format!(
                    "Background task started: {task_id}\nOutput log: {}",
                    background_log
                        .as_ref()
                        .map(|(path, _)| path.display().to_string())
                        .unwrap_or_default()
                ),
                metadata: BTreeMap::from([
                    ("backgroundTaskId".into(), json!(task_id)),
                    (
                        "outputPath".into(),
                        json!(
                            background_log
                                .as_ref()
                                .map(|(path, _)| path.display().to_string())
                        ),
                    ),
                ]),
                ..Default::default()
            });
        }

        let mut stdout = child.stdout.take();
        let mut stderr = child.stderr.take();

        let out_buf = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::<u8>::new()));
        let err_buf = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::<u8>::new()));

        let out_clone = std::sync::Arc::clone(&out_buf);
        let err_clone = std::sync::Arc::clone(&err_buf);
        let read_all = async {
            let (r1, r2, status) = tokio::join!(
                async move {
                    if let Some(ref mut s) = stdout {
                        let mut chunk = [0u8; 4096];
                        while let Ok(n) = s.read(&mut chunk).await {
                            if n == 0 {
                                break;
                            }
                            out_clone.lock().await.extend_from_slice(&chunk[..n]);
                        }
                    }
                },
                async move {
                    if let Some(ref mut s) = stderr {
                        let mut chunk = [0u8; 4096];
                        while let Ok(n) = s.read(&mut chunk).await {
                            if n == 0 {
                                break;
                            }
                            err_clone.lock().await.extend_from_slice(&chunk[..n]);
                        }
                    }
                },
                child.wait()
            );
            let _ = (r1, r2);
            status
        };

        let timed_out;
        let exit_code =
            match tokio::time::timeout(Duration::from_millis(timeout_ms), read_all).await {
                Ok(status_res) => {
                    timed_out = false;
                    Some(status_res.map(|s| s.code().unwrap_or(-1)).unwrap_or(-1))
                }
                Err(_) => {
                    timed_out = true;
                    let _ = child.kill().await;
                    None
                }
            };

        let out_bytes = out_buf.lock().await;
        let err_bytes = err_buf.lock().await;
        let mut combined = String::from_utf8_lossy(&out_bytes).into_owned();
        let err_text = String::from_utf8_lossy(&err_bytes);
        if !err_text.is_empty() {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(&err_text);
        }
        if timed_out {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(&format!("[Command timed out after {timeout_ms}ms]"));
        }

        // When the engine-level large-output policy is enabled, keep the full
        // text here so the engine can apply its token threshold and session
        // isolation once; otherwise apply the tool-level line/byte cap.
        let mut metadata = BTreeMap::new();
        metadata.insert("exit".into(), json!(exit_code));
        metadata.insert("timedOut".into(), json!(timed_out));
        let display_content = if ctx.config.large_output.enabled {
            metadata.insert("truncated".into(), json!(false));
            combined
        } else {
            let overflow_dir = ctx.paths.data.join("tool-output");
            let trunc = truncate_output(
                &combined,
                &overflow_dir,
                DEFAULT_MAX_LINES,
                DEFAULT_MAX_BYTES,
            );
            metadata.insert("truncated".into(), json!(trunc.truncated));
            if let Some(p) = trunc.output_path {
                metadata.insert("outputPath".into(), json!(p));
            }
            trunc.content
        };

        let final_output = match exit_code {
            Some(0) => {
                if display_content.is_empty() {
                    "(command completed with exit code 0 and no output)".to_string()
                } else {
                    display_content
                }
            }
            Some(code) => format!("{display_content}\n\nExit code: {code}"),
            None => display_content,
        };

        Ok(ToolOutput {
            title: params.description,
            output: final_output,
            metadata,
            ..Default::default()
        })
    }
}

fn read_output_tail(path: &str) -> String {
    const MAX_BYTES: u64 = 8 * 1024;
    const MAX_LINES: usize = 20;

    let Ok(mut file) = std::fs::File::open(path) else {
        return "(output log could not be read)".to_string();
    };
    let Ok(length) = file.metadata().map(|metadata| metadata.len()) else {
        return "(output log size could not be read)".to_string();
    };
    let offset = length.saturating_sub(MAX_BYTES);
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return "(output log could not be read)".to_string();
    }
    let mut bytes = Vec::with_capacity(length.saturating_sub(offset) as usize);
    if file.read_to_end(&mut bytes).is_err() {
        return "(output log could not be read)".to_string();
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines
        .iter()
        .rev()
        .take(MAX_LINES)
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if offset > 0 {
        format!("[earlier output omitted]\n{tail}")
    } else {
        tail
    }
}

fn split_shell_subcommands(command: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = command.as_bytes();
    let mut start = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && !in_single && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            let sep_len = if bytes[i..].starts_with(b"&&") || bytes[i..].starts_with(b"||") {
                2
            } else if matches!(b, b';' | b'|' | b'\n') {
                1
            } else {
                0
            };
            if sep_len > 0 {
                let slice = command[start..i].trim();
                if !slice.is_empty() {
                    parts.push(slice);
                }
                i += sep_len;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    let tail = command[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}
