use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tool::{Tool, ToolContext, ToolOutput};

fn runner(ctx: &ToolContext) -> Result<std::sync::Arc<dyn crate::tool::TaskRunner>, String> {
    if !ctx.config.subagents.enabled {
        return Err("Subagent operations are disabled in configuration".into());
    }
    ctx.task_runner
        .clone()
        .ok_or_else(|| "Subagent runner is not wired into this context".to_string())
}

pub struct AgentsListConfigsTool;

#[async_trait]
impl Tool for AgentsListConfigsTool {
    fn id(&self) -> &'static str {
        "agents_list_configs"
    }

    fn description(&self) -> String {
        "List the named agent configurations available to agents_spawn, with their descriptions. Call before delegating when a specialist may exist for the task.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let runner = runner(ctx)?;
        let result = runner.list_agent_configs().await?;
        Ok(ToolOutput {
            title: "Agent configurations".into(),
            output: serde_json::to_string_pretty(&result).unwrap_or_default(),
            ..Default::default()
        })
    }
}

pub struct AgentsListTool;

#[async_trait]
impl Tool for AgentsListTool {
    fn id(&self) -> &'static str {
        "agents_list"
    }

    fn description(&self) -> String {
        "List your direct child agents with their status: running, completed, interrupted or failed. Do not poll this to wait for results; use `wait`.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let runner = runner(ctx)?;
        let result = runner.list_agents(&ctx.session_id).await?;
        Ok(ToolOutput {
            title: "Agents".into(),
            output: serde_json::to_string_pretty(&result).unwrap_or_default(),
            ..Default::default()
        })
    }
}

#[derive(Debug, Deserialize)]
struct SpawnArgs {
    name: String,
    message: String,
    #[serde(default)]
    config_name: Option<String>,
    #[serde(default)]
    instructions: Option<String>,
    #[serde(default)]
    context: Option<Value>,
}

pub struct AgentsSpawnTool;

#[async_trait]
impl Tool for AgentsSpawnTool {
    fn id(&self) -> &'static str {
        "agents_spawn"
    }

    fn description(&self) -> String {
        "Start a child agent and return at once. `name` is one path segment, unique for this session. `message` is the child's task: what to do, with which inputs, constraints and what to return. With `config_name`, the child runs with that named configuration and its instructions (omit `instructions`). Without `config_name`, the child is generic: it has your configuration but not your instructions, so give `instructions` written for its role. `context` is \"fresh\" (default) or {\"mode\":\"forked\",\"turns\":\"all\"|<positive integer>} to copy your conversation. Use `wait` for the result; a child's result also arrives as a message.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "minLength": 1, "description": "One path segment, without '/', other than '.' or '..'" },
                "message": { "type": "string", "minLength": 1, "description": "The child's task: objective, inputs, constraints, acceptance criteria and required return format" },
                "config_name": { "type": "string", "minLength": 1, "description": "Name of a configuration from agents_list_configs; the child runs with its tools and instructions" },
                "instructions": { "type": "string", "minLength": 1, "description": "For a generic child without config_name: instructions written for its task" },
                "context": {
                    "description": "\"fresh\" (default) or {\"mode\":\"forked\",\"turns\":\"all\" or positive integer}",
                    "oneOf": [
                        { "const": "fresh" },
                        {
                            "type": "object",
                            "properties": {
                                "mode": { "const": "forked" },
                                "turns": { "oneOf": [{ "const": "all" }, { "type": "integer", "minimum": 1 }] }
                            },
                            "required": ["mode"],
                            "additionalProperties": false
                        }
                    ]
                }
            },
            "required": ["name", "message"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: SpawnArgs = serde_json::from_value(args)
            .map_err(|e| format!("Invalid agents_spawn parameters: {e}"))?;
        ctx.ask_permission(
            "task",
            vec![params.config_name.clone().unwrap_or_else(|| params.name.clone())],
            vec!["*".to_string()],
            json!({ "action": "agents_spawn", "name": params.name, "config_name": params.config_name }),
        )
        .await?;
        let runner = runner(ctx)?;
        let result = runner
            .spawn_agent(
                &ctx.session_id,
                json!({
                    "name": params.name,
                    "message": params.message,
                    "config_name": params.config_name,
                    "instructions": params.instructions,
                    "context": params.context,
                }),
            )
            .await?;
        Ok(ToolOutput {
            title: format!("Started agent {}", params.name),
            output: serde_json::to_string_pretty(&result).unwrap_or_default(),
            ..Default::default()
        })
    }
}

#[derive(Debug, Deserialize)]
struct MessageArgs {
    agent_path: String,
    message: String,
}

pub struct AgentsSendMessageTool;

#[async_trait]
impl Tool for AgentsSendMessageTool {
    fn id(&self) -> &'static str {
        "agents_send_message"
    }

    fn description(&self) -> String {
        "Send a follow-up message to an existing agent in this session tree, addressed by its agent path (absolute like `/root/researcher`, or a direct child's name). Reuse an existing child for more work on the same subject; spawning is for new work. A child keeps its context; an idle child starts a new turn with the message.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "agent_path": { "type": "string", "minLength": 1 },
                "message": { "type": "string", "minLength": 1 }
            },
            "required": ["agent_path", "message"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: MessageArgs = serde_json::from_value(args)
            .map_err(|e| format!("Invalid agents_send_message parameters: {e}"))?;
        ctx.ask_permission(
            "task",
            vec![params.agent_path.clone()],
            vec!["*".to_string()],
            json!({ "action": "agents_send_message", "agent_path": params.agent_path }),
        )
        .await?;
        let runner = runner(ctx)?;
        let result = runner
            .send_agent_message(&ctx.session_id, &params.agent_path, &params.message)
            .await?;
        Ok(ToolOutput {
            title: format!("Message to {}", params.agent_path),
            output: serde_json::to_string_pretty(&result).unwrap_or_default(),
            ..Default::default()
        })
    }
}

#[derive(Debug, Deserialize)]
struct InterruptArgs {
    agent_path: String,
    #[serde(default)]
    reason: Option<String>,
}

pub struct AgentsInterruptTool;

#[async_trait]
impl Tool for AgentsInterruptTool {
    fn id(&self) -> &'static str {
        "agents_interrupt"
    }

    fn description(&self) -> String {
        "Stop the current turn of a child agent. The child stays available to resume with agents_send_message. Pass a reason; the child's turn records it.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "agent_path": { "type": "string", "minLength": 1 },
                "reason": { "type": "string" }
            },
            "required": ["agent_path"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: InterruptArgs = serde_json::from_value(args)
            .map_err(|e| format!("Invalid agents_interrupt parameters: {e}"))?;
        ctx.ask_permission(
            "task",
            vec![params.agent_path.clone()],
            vec!["*".to_string()],
            json!({ "action": "agents_interrupt", "agent_path": params.agent_path }),
        )
        .await?;
        let runner = runner(ctx)?;
        let result = runner
            .interrupt_agent(
                &ctx.session_id,
                &params.agent_path,
                params.reason.as_deref(),
            )
            .await?;
        Ok(ToolOutput {
            title: format!("Interrupted {}", params.agent_path),
            output: serde_json::to_string_pretty(&result).unwrap_or_default(),
            ..Default::default()
        })
    }
}

#[derive(Debug, Deserialize)]
struct WaitArgs {
    #[serde(default)]
    timeout_ms: Option<u64>,
}

pub struct WaitTool;

#[async_trait]
impl Tool for WaitTool {
    fn id(&self) -> &'static str {
        "wait"
    }

    fn description(&self) -> String {
        "Wait until new input arrives, such as a child agent's result or a message, or until the timeout ends. wait returns as soon as input arrives, so use a timeout relevant to the expected timeframe. Do not poll `agents_list`. The arrived messages are included in this tool result. If nothing can still send you input, end your turn instead.".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "timeout_ms": { "type": "integer", "minimum": 1, "description": "Maximum wait in milliseconds (bounded by configuration)" }
            }
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: WaitArgs =
            serde_json::from_value(args).map_err(|e| format!("Invalid wait parameters: {e}"))?;
        let runner = runner(ctx)?;
        let result = runner
            .wait_for_agents(&ctx.session_id, params.timeout_ms)
            .await?;
        Ok(ToolOutput {
            title: "Wait".into(),
            output: serde_json::to_string_pretty(&result).unwrap_or_default(),
            ..Default::default()
        })
    }
}
