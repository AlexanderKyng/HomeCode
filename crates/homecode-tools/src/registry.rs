use std::collections::BTreeMap;
use std::sync::Arc;

use homecode_core::config::ProtocolKind;

use crate::companion::Companions;
use crate::tool::Tool;
use crate::tools::{
    agents::{
        AgentsInterruptTool, AgentsListConfigsTool, AgentsListTool, AgentsSendMessageTool,
        AgentsSpawnTool, WaitTool,
    },
    apply_patch::ApplyPatchTool,
    bash::BashTool,
    edit::EditTool,
    github::GitHubTool,
    grep::GrepTool,
    invalid::InvalidTool,
    lsp::LspTool,
    memory::MemoryTool,
    plan::{PlanEnterTool, PlanExitTool},
    question::QuestionTool,
    read::ReadTool,
    repo::{RepoCloneTool, RepoOverviewTool},
    retrieval::{WebFetchTool, WebSearchTool},
    skill::SkillTool,
    task::TaskTool,
    todo::TodoWriteTool,
    write::WriteTool,
};

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn with_builtins(companions: &Companions, include_scout: bool) -> Self {
        let mut reg = Self::default();
        let mut builtins: Vec<Arc<dyn Tool>> = vec![
            Arc::new(InvalidTool),
            Arc::new(QuestionTool),
            Arc::new(BashTool),
            Arc::new(ReadTool),
            Arc::new(EditTool),
            Arc::new(WriteTool),
            Arc::new(ApplyPatchTool),
            Arc::new(TaskTool),
            Arc::new(AgentsListConfigsTool),
            Arc::new(AgentsListTool),
            Arc::new(AgentsSpawnTool),
            Arc::new(AgentsSendMessageTool),
            Arc::new(AgentsInterruptTool),
            Arc::new(WaitTool),
            Arc::new(GitHubTool::default()),
            Arc::new(TodoWriteTool),
            Arc::new(WebSearchTool::default()),
            Arc::new(WebFetchTool::default()),
            Arc::new(SkillTool),
            Arc::new(LspTool::default()),
            Arc::new(PlanExitTool),
            Arc::new(PlanEnterTool),
            Arc::new(GrepTool),
        ];

        // Native HomeMem tool is activated automatically whenever `homemem` is detected on host.
        if companions.homemem.is_available() {
            builtins.push(Arc::new(MemoryTool));
        }

        if include_scout {
            builtins.push(Arc::new(RepoCloneTool));
            builtins.push(Arc::new(RepoOverviewTool));
        }

        for tool in builtins {
            reg.register(tool);
        }
        reg
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.id().to_string(), tool);
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(id).cloned()
    }

    pub fn all(&self) -> Vec<Arc<dyn Tool>> {
        self.tools.values().cloned().collect()
    }

    /// Filters toolset for a specific model/protocol (e.g. `apply_patch` vs `edit`+`write`).
    pub fn for_model(&self, protocol: &ProtocolKind, model_id: &str) -> Vec<Arc<dyn Tool>> {
        let lower = model_id.to_ascii_lowercase();
        let use_patch = matches!(protocol, ProtocolKind::OpenaiResponses)
            && lower.contains("gpt")
            && !lower.contains("oss")
            && !lower.contains("gpt-4");

        self.tools
            .values()
            .filter(|tool| {
                let id = tool.id();
                if id == "invalid" {
                    return false;
                }
                if use_patch {
                    id != "edit" && id != "write"
                } else {
                    id != "apply_patch"
                }
            })
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The TypeScript reference exposes `websearch` and `webfetch`, and the
    /// `explore` agent in `homecode-core::agent` is granted both by name. The
    /// registry dropped them once when a research pipeline took their place,
    /// leaving those permission grants pointing at tools that did not exist,
    /// so the catalog is pinned here.
    #[test]
    fn builtins_expose_the_web_tools_the_agents_are_granted() {
        let companions = Companions::detect(None, None, &std::env::temp_dir());
        let registry = ToolRegistry::with_builtins(&companions, false);
        for id in ["websearch", "webfetch"] {
            assert!(registry.get(id).is_some(), "builtin tool `{id}` is missing");
        }
    }
}
