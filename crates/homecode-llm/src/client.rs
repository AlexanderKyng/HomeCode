use std::time::Duration;

use homecode_core::auth::AuthStore;
use homecode_core::config::{Config, ProtocolKind, ToolFormat};
use reqwest::Client;
use tokio::sync::mpsc;

use crate::llama_server::SlotManager;
use crate::protocols;
use crate::types::{EventReceiver, LlmError, LlmEvent, LlmRequest, ProviderEndpoint};

#[derive(Clone)]
pub struct LlmClient {
    http: Client,
    slots: SlotManager,
}

/// Per-read HTTP timeout for LLM requests (SSE included): a stream that stops
/// delivering bytes for this long is a dead stream, not a slow model.
/// Without it a stalled endpoint freezes the session loop indefinitely
/// (P0-1). Override with `HOMECODE_HTTP_READ_TIMEOUT_SECS`.
fn http_read_timeout() -> Duration {
    const DEFAULT_SECS: u64 = 300;
    let secs = std::env::var("HOMECODE_HTTP_READ_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_SECS);
    Duration::from_secs(secs)
}

impl LlmClient {
    pub fn new() -> Result<Self, LlmError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(http_read_timeout())
            .build()?;
        Ok(Self {
            http,
            slots: SlotManager::new(),
        })
    }

    pub fn slots(&self) -> &SlotManager {
        &self.slots
    }

    pub fn resolve_endpoint(
        cfg: &Config,
        auth: &AuthStore,
        provider_id: &str,
        model_id: &str,
    ) -> Result<ProviderEndpoint, LlmError> {
        let pcfg = cfg.provider.get(provider_id);
        let mcfg = homecode_core::model_profile::find_model_config(cfg, provider_id, model_id);

        let default_protocol = match provider_id {
            "openai" => ProtocolKind::OpenaiResponses,
            "anthropic" => ProtocolKind::AnthropicMessages,
            "google" => ProtocolKind::GoogleGemini,
            "mistral" => ProtocolKind::LocalOpenaiChat,
            "ollama" => ProtocolKind::LocalOpenaiChat,
            _ => ProtocolKind::OpenaiResponses,
        };
        let protocol = pcfg
            .and_then(|p| p.protocol.clone())
            .unwrap_or(default_protocol);

        let default_base_url = match provider_id {
            "openai" => "https://api.openai.com/v1",
            "anthropic" => "https://api.anthropic.com/v1",
            "google" => "https://generativelanguage.googleapis.com/v1beta",
            "openrouter" => "https://openrouter.ai/api/v1",
            "mistral" => "https://api.mistral.ai/v1",
            "ollama" => "http://127.0.0.1:11434/v1",
            _ => "http://127.0.0.1:8080/v1",
        };
        let base_url = pcfg
            .and_then(|p| p.resolved_base_url())
            .unwrap_or(default_base_url)
            .to_string();
        homecode_core::privacy::check_provider_url(&cfg.privacy, provider_id, &base_url)
            .map_err(LlmError::Config)?;

        let api_key = pcfg
            .and_then(|p| p.resolved_api_key())
            .map(str::to_string)
            .or_else(|| auth.api_key_for(provider_id));

        let tool_format = mcfg
            .and_then(|m| m.tool_format.clone())
            .or_else(|| pcfg.and_then(|p| p.tool_format.clone()))
            .or_else(|| cfg.tool_format.clone())
            .unwrap_or(ToolFormat::Auto);

        let mut headers = pcfg.map(|p| p.headers.clone()).unwrap_or_default();
        if let Some(mh) = mcfg.map(|m| &m.headers) {
            for (k, v) in mh {
                headers.insert(k.clone(), v.clone());
            }
        }

        // llama-server extras (`id_slot`, `cache_prompt`) are opt-in: only an
        // explicit provider configuration or the `llama` provider enables them.
        // A generic localhost proxy (including one in front of Mistral) must
        // not receive llama-server-only fields.
        let llama_server = pcfg.and_then(|p| p.llama_server.clone()).or_else(|| {
            if provider_id == "llama" && matches!(protocol, ProtocolKind::LocalOpenaiChat) {
                Some(Default::default())
            } else {
                None
            }
        });

        let profile =
            homecode_core::model_profile::resolve_model_profile(cfg, provider_id, model_id);
        let structured_reasoning_replay = matches!(protocol, ProtocolKind::LocalOpenaiChat)
            && (provider_id == "mistral" || profile.is_mistral_5);

        Ok(ProviderEndpoint {
            provider_id: provider_id.to_string(),
            model_id: model_id.to_string(),
            protocol,
            base_url,
            api_key,
            tool_format,
            headers,
            llama_server,
            use_websocket: false,
            replay_reasoning: profile.replay_reasoning,
            structured_reasoning_replay,
            picks_own_sampling: profile.picks_own_sampling,
            supports_images: profile.supports_images(),
            max_images: profile.max_images.or(Some(8)),
        })
    }

    pub fn stream(&self, req: LlmRequest) -> EventReceiver {
        let (tx, rx) = mpsc::channel(256);
        let http = self.http.clone();
        let slots = self.slots.clone();

        tokio::spawn(async move {
            let res = match req.endpoint.protocol {
                ProtocolKind::LocalOpenaiChat => {
                    protocols::openai_chat::stream(&http, &slots, &req, tx.clone()).await
                }
                ProtocolKind::OpenaiResponses => {
                    protocols::openai_responses::stream(&http, &req, tx.clone()).await
                }
                ProtocolKind::AnthropicMessages => {
                    protocols::anthropic::stream(&http, &req, tx.clone()).await
                }
                ProtocolKind::GoogleGemini => {
                    protocols::gemini::stream(&http, &req, tx.clone()).await
                }
            };

            if let Err(err) = res {
                let _ = tx.send(LlmEvent::Error(err.to_string())).await;
                let _ = tx.send(LlmEvent::Done).await;
            }
        });

        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use homecode_core::config::{PrivacyConfig, ProviderConfig};

    fn config_with_base(provider: &str, base_url: &str, allow_remote: bool) -> Config {
        let mut cfg = Config {
            privacy: PrivacyConfig {
                allow_remote_providers: allow_remote,
                ..Default::default()
            },
            ..Default::default()
        };
        cfg.provider.insert(
            provider.to_string(),
            ProviderConfig {
                base_url: Some(base_url.to_string()),
                ..Default::default()
            },
        );
        cfg
    }

    #[test]
    fn provider_policy_blocks_remote_endpoints_by_default() {
        let auth = AuthStore::default();
        let cfg = config_with_base("openai", "https://api.openai.com/v1", false);
        let err = LlmClient::resolve_endpoint(&cfg, &auth, "openai", "gpt-5")
            .expect_err("remote endpoint must be rejected under local-first default");
        assert!(err.to_string().contains("allow_remote_providers"));
    }

    #[test]
    fn provider_policy_allows_loopback_and_explicit_remote_opt_in() {
        let auth = AuthStore::default();
        let local = config_with_base("local", "http://127.0.0.1:8080/v1", false);
        let endpoint = LlmClient::resolve_endpoint(&local, &auth, "local", "model")
            .expect("loopback endpoint should work");
        assert_eq!(endpoint.base_url, "http://127.0.0.1:8080/v1");

        let remote = config_with_base("openai", "https://api.openai.com/v1", true);
        let endpoint = LlmClient::resolve_endpoint(&remote, &auth, "openai", "gpt-5")
            .expect("explicit opt-in should allow remote endpoint");
        assert_eq!(endpoint.base_url, "https://api.openai.com/v1");
    }
}
