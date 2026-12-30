use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::paths::AppPaths;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file {0}: {1}")]
    Io(String, #[source] std::io::Error),
    #[error("failed to parse JSONC config {0}: {1}")]
    Jsonc(String, String),
    #[error("failed to deserialize config: {0}")]
    Deserialize(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolFormat {
    #[default]
    Auto,
    Hermes,
    Atem,
    Json,
    Xml,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolKind {
    #[serde(alias = "local-openai-chat", alias = "openai-chat")]
    LocalOpenaiChat,
    #[serde(alias = "openai-responses")]
    OpenaiResponses,
    #[serde(alias = "anthropic-messages")]
    AnthropicMessages,
    #[serde(alias = "google-gemini")]
    GoogleGemini,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct LlamaServerConfig {
    #[serde(default = "default_slots")]
    pub slots: usize,
    #[serde(default = "default_true", alias = "cachePrompt")]
    pub cache_prompt: bool,
    #[serde(default, alias = "strictCache")]
    pub strict_cache: bool,
}

fn default_slots() -> usize {
    4
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ModelConfig {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub tool_format: Option<ToolFormat>,
    #[serde(default)]
    pub reasoning: Option<bool>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub input_modalities: Option<Vec<String>>,
    #[serde(default)]
    pub picks_own_sampling: Option<bool>,
    #[serde(default)]
    pub replay_reasoning: Option<bool>,
    #[serde(default)]
    pub compaction_prompt: Option<String>,
    #[serde(default)]
    pub image_cost_tokens: Option<u32>,
    #[serde(default)]
    pub max_images: Option<u32>,
    #[serde(default)]
    pub options: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ProviderConfig {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default, rename = "baseURL")]
    pub base_url_camel: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default, rename = "apiKey")]
    pub api_key_camel: Option<String>,
    #[serde(default)]
    pub protocol: Option<ProtocolKind>,
    #[serde(default)]
    pub tool_format: Option<ToolFormat>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default, rename = "llamaServer", alias = "llama_server")]
    pub llama_server: Option<LlamaServerConfig>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelConfig>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub options: BTreeMap<String, Value>,
}

impl ProviderConfig {
    pub fn resolved_base_url(&self) -> Option<&str> {
        self.base_url.as_deref().or(self.base_url_camel.as_deref())
    }

    pub fn resolved_api_key(&self) -> Option<&str> {
        self.api_key.as_deref().or(self.api_key_camel.as_deref())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct AgentOverrideConfig {
    #[serde(default)]
    pub disable: Option<bool>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub top_p: Option<f32>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub hidden: Option<bool>,
    #[serde(default)]
    pub steps: Option<u32>,
    #[serde(default, rename = "codeMode", alias = "code_mode")]
    pub code_mode: Option<bool>,
    #[serde(default, rename = "codeModeExclude", alias = "code_mode_exclude")]
    pub code_mode_exclude: Option<Vec<String>>,
    #[serde(default)]
    pub permission: Option<Value>,
    #[serde(default)]
    pub options: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct CompanionConfig {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub socket: Option<String>,
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub automatic: Option<bool>,
    #[serde(default)]
    pub token_budget: Option<usize>,
    /// Extra environment variables for the companion process. Used for
    /// `homegrep-mcp` model paths (`HOMEGREP_JINA_MODEL_DIR`,
    /// `HOMEGREP_BGE_RERANKER_DIR`, `HOMEGREP_CACHE_DIR`); the server never
    /// downloads models itself, so hybrid search is only nominal when these
    /// point at existing model files.
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct OutputLimitRecoveryConfig {
    pub enabled: bool,
    pub max_retries: u32,
}

impl Default for OutputLimitRecoveryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_retries: 6,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TextToolCallRecoveryConfig {
    pub enabled: bool,
    pub max_retries: u32,
}

impl Default for TextToolCallRecoveryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_retries: 3,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct RecoveryConfig {
    pub output_limit: OutputLimitRecoveryConfig,
    pub text_tool_call: TextToolCallRecoveryConfig,
    /// Stop the turn after this many identical failing tool calls in a row.
    /// `None` keeps only the interactive doom-loop permission prompt.
    pub max_identical_tool_failures: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CompactionConfig {
    pub enabled: bool,
    /// Explicit threshold in tokens. `None` uses the window-derived bounds.
    pub threshold: Option<u64>,
    /// Model used to write summaries; `None` uses `small_model` then the active model.
    pub model: Option<String>,
    /// Explicit compaction instruction; overrides the summarizer-model bundle.
    pub prompt: Option<String>,
    /// Characters per token for the conservative fallback estimator.
    pub chars_per_token: u32,
    pub max_summary_attempts: u32,
    pub preserve_recent_messages: usize,
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold: None,
            model: None,
            prompt: None,
            chars_per_token: 4,
            max_summary_attempts: 2,
            preserve_recent_messages: 4,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct LargeOutputConfig {
    pub enabled: bool,
    pub max_output_tokens: u32,
    pub model_visible_output_tokens: u32,
    pub hard_inline_tokens: u32,
    pub max_saved_bytes: u64,
    pub prune_old_outputs: bool,
    pub prune_visible_tokens: u32,
}

impl Default for LargeOutputConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_output_tokens: 4_000,
            model_visible_output_tokens: 2_000,
            hard_inline_tokens: 25_000,
            max_saved_bytes: 50 * 1024 * 1024,
            prune_old_outputs: true,
            prune_visible_tokens: 500,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SubagentConfig {
    pub enabled: bool,
    pub max_depth: u32,
    pub max_concurrent: u32,
    pub children_wake_parent: bool,
    pub wait_timeout_ms: u64,
    pub max_wait_timeout_ms: u64,
}

impl Default for SubagentConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_depth: 2,
            max_concurrent: 8,
            children_wake_parent: true,
            wait_timeout_ms: 60_000,
            max_wait_timeout_ms: 300_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct VisionConfig {
    /// Only inject visual-verification guidance when the resolved model profile
    /// and protocol both support image input.
    pub enabled: bool,
    pub max_images_per_request: Option<u32>,
    pub max_image_bytes: u64,
}

impl Default for VisionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_images_per_request: None,
            max_image_bytes: 10 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Config {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub small_model: Option<String>,
    #[serde(default)]
    pub default_agent: Option<String>,
    #[serde(default)]
    pub tool_format: Option<ToolFormat>,
    #[serde(default)]
    pub provider: BTreeMap<String, ProviderConfig>,
    #[serde(default)]
    pub agent: BTreeMap<String, AgentOverrideConfig>,
    #[serde(default)]
    pub permission: Option<Value>,
    #[serde(default)]
    pub instructions: Vec<String>,
    #[serde(default)]
    pub homegrep: Option<CompanionConfig>,
    #[serde(default)]
    pub homemem: Option<CompanionConfig>,
    #[serde(default)]
    pub mcp: BTreeMap<String, Value>,
    #[serde(default)]
    pub lsp: Option<Value>,
    #[serde(default)]
    pub formatter: Option<Value>,
    #[serde(default)]
    pub command: BTreeMap<String, Value>,
    #[serde(default)]
    pub skills: Option<Value>,
    #[serde(default)]
    pub model_aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub model_profiles: BTreeMap<String, crate::model_profile::ModelProfileOverride>,
    #[serde(default)]
    pub model_system_prompts: BTreeMap<String, String>,
    #[serde(default)]
    pub recovery: RecoveryConfig,
    #[serde(default)]
    pub compaction: CompactionConfig,
    #[serde(default)]
    pub large_output: LargeOutputConfig,
    #[serde(default)]
    pub subagents: SubagentConfig,
    #[serde(default)]
    pub vision: VisionConfig,
}

impl Config {
    pub fn load(paths: &AppPaths, workspace_dir: &Path) -> Result<Self, ConfigError> {
        let mut merged = Value::Object(Default::default());

        let global_candidates = [
            paths.config.join("homecode.json"),
            paths.config.join("homecode.jsonc"),
            paths.config.join("config.json"),
            paths.config.join("config.jsonc"),
        ];
        for file in global_candidates {
            if file.exists() {
                let v = load_jsonc_file(&file)?;
                merge_json(&mut merged, v);
            }
        }

        let project_candidates = [
            workspace_dir.join("homecode.json"),
            workspace_dir.join("homecode.jsonc"),
            workspace_dir.join(".homecode").join("homecode.json"),
            workspace_dir.join(".homecode").join("homecode.jsonc"),
            workspace_dir.join(".homecode").join("config.json"),
            workspace_dir.join(".homecode").join("config.jsonc"),
        ];
        for file in project_candidates {
            if file.exists() {
                let v = load_jsonc_file(&file)?;
                merge_json(&mut merged, v);
            }
        }

        if let Ok(inline) = std::env::var("HOMECODE_CONFIG_CONTENT")
            .or_else(|_| std::env::var("OPENCODE_CONFIG_CONTENT"))
            && !inline.trim().is_empty()
        {
            let v = parse_jsonc_str("<env>", &inline, workspace_dir)?;
            merge_json(&mut merged, v);
        }

        let mut cfg: Config = serde_json::from_value(merged)?;
        cfg.apply_local_defaults();
        Ok(cfg)
    }

    fn apply_local_defaults(&mut self) {
        self.provider
            .entry("llama".to_string())
            .or_insert_with(|| ProviderConfig {
                name: Some("Local llama-server".to_string()),
                base_url: Some("http://127.0.0.1:8080/v1".to_string()),
                protocol: Some(ProtocolKind::OpenaiResponses),
                llama_server: Some(LlamaServerConfig::default()),
                ..Default::default()
            });
    }

    pub fn config_directories(&self, paths: &AppPaths, workspace_dir: &Path) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if paths.config.exists() {
            dirs.push(paths.config.clone());
        }
        let dot_homecode = workspace_dir.join(".homecode");
        if dot_homecode.exists() {
            dirs.push(dot_homecode);
        }
        dirs
    }
}

fn load_jsonc_file(path: &Path) -> Result<Value, ConfigError> {
    let raw =
        fs::read_to_string(path).map_err(|e| ConfigError::Io(path.display().to_string(), e))?;
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    parse_jsonc_str(&path.display().to_string(), &raw, base_dir)
}

fn parse_jsonc_str(source: &str, raw: &str, base_dir: &Path) -> Result<Value, ConfigError> {
    let interpolated = interpolate_vars(raw, base_dir);
    let parsed = jsonc_parser::parse_to_serde_value(&interpolated, &Default::default())
        .map_err(|e| ConfigError::Jsonc(source.to_string(), e.to_string()))?;
    Ok(parsed.unwrap_or_else(|| Value::Object(Default::default())))
}

fn interpolate_vars(input: &str, base_dir: &Path) -> String {
    let env_re = Regex::new(r"\{env:([A-Za-z0-9_]+)\}").expect("valid regex");
    let step1 = env_re.replace_all(input, |caps: &regex::Captures| {
        let name = &caps[1];
        std::env::var(name).unwrap_or_default()
    });

    let file_re = Regex::new(r"\{file:([^}]+)\}").expect("valid regex");
    file_re
        .replace_all(&step1, |caps: &regex::Captures| {
            let target = &caps[1];
            let path = if Path::new(target).is_absolute() {
                PathBuf::from(target)
            } else {
                base_dir.join(target)
            };
            fs::read_to_string(path)
                .unwrap_or_default()
                .trim()
                .to_string()
        })
        .into_owned()
}

pub fn merge_json(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(overlay_map)) => {
            for (k, v) in overlay_map {
                match base_map.get_mut(&k) {
                    Some(existing) => merge_json(existing, v),
                    None => {
                        base_map.insert(k, v);
                    }
                }
            }
        }
        (base_slot, new_val) => {
            *base_slot = new_val;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parses_jsonc_with_comments_and_env_interpolation() {
        let dir = tempdir().unwrap();
        let secret_file = dir.path().join("token.txt");
        fs::write(&secret_file, "secret-123\n").unwrap();
        let cfg_file = dir.path().join("homecode.jsonc");
        fs::write(
            &cfg_file,
            r#"{
                // local llama-server config
                "model": "llama/glimmer",
                "provider": {
                    "openai": {
                        "apiKey": "{file:token.txt}"
                    }
                }
            }"#,
        )
        .unwrap();

        let paths = AppPaths {
            data: dir.path().join("data"),
            config: dir.path().join("cfg"),
            cache: dir.path().join("cache"),
            state: dir.path().join("state"),
            log: dir.path().join("log"),
            repos: dir.path().join("repos"),
        };

        let cfg = Config::load(&paths, dir.path()).unwrap();
        assert_eq!(cfg.model.as_deref(), Some("llama/glimmer"));
        assert_eq!(
            cfg.provider
                .get("openai")
                .and_then(|p| p.resolved_api_key()),
            Some("secret-123")
        );
        assert!(cfg.provider.contains_key("llama"));
    }
}
