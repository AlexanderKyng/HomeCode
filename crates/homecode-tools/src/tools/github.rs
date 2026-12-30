use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tool::{Tool, ToolContext, ToolOutput};

#[derive(Debug, Deserialize)]
struct GitHubArgs {
    owner: String,
    repo: String,
    action: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    number: Option<u64>,
    #[serde(default, rename = "ref")]
    git_ref: Option<String>,
}

pub struct GitHubTool {
    http: Client,
}

impl Default for GitHubTool {
    fn default() -> Self {
        Self {
            http: Client::new(),
        }
    }
}

#[async_trait]
impl Tool for GitHubTool {
    fn id(&self) -> &'static str {
        "github"
    }

    fn description(&self) -> String {
        "Inspect GitHub repositories via the REST API (`read_file`, `list_contents`, `get_issue_or_pr`, `get_workflow_runs`).".to_string()
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "action": { "type": "string", "enum": ["read_file", "list_contents", "get_issue_or_pr", "get_workflow_runs"] },
                "path": { "type": "string" },
                "number": { "type": "integer" },
                "ref": { "type": "string" }
            },
            "required": ["owner", "repo", "action"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: GitHubArgs =
            serde_json::from_value(args).map_err(|e| format!("Invalid github parameters: {e}"))?;
        homecode_core::privacy::check_network_tool(&ctx.config.privacy, "github")?;

        let base = format!(
            "https://api.github.com/repos/{}/{}",
            params.owner, params.repo
        );
        let url = match params.action.as_str() {
            "read_file" | "list_contents" => {
                let p = params.path.as_deref().unwrap_or("");
                let mut u = format!("{base}/contents/{p}");
                if let Some(r) = &params.git_ref {
                    u.push_str(&format!("?ref={r}"));
                }
                u
            }
            "get_issue_or_pr" => {
                let num = params
                    .number
                    .ok_or_else(|| "'number' is required for get_issue_or_pr".to_string())?;
                format!("{base}/issues/{num}")
            }
            "get_workflow_runs" => format!("{base}/actions/runs?per_page=10"),
            other => return Err(format!("Unsupported github action '{other}'")),
        };

        let mut req = self
            .http
            .get(&url)
            .header("User-Agent", "homecode-rust")
            .header("Accept", "application/vnd.github.v3+json");
        if let Ok(token) = std::env::var("GITHUB_TOKEN")
            && !token.is_empty()
        {
            req = req.bearer_auth(token);
        }

        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("GitHub API HTTP {}: {}", status.as_u16(), text));
        }

        Ok(ToolOutput {
            title: format!("{}/{}: {}", params.owner, params.repo, params.action),
            output: text,
            ..Default::default()
        })
    }
}
