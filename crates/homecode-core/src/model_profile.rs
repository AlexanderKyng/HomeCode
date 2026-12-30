//! Model capability facts and resolution.
//!
//! The built-in table mirrors the facts published by model providers where they
//! are known (notably the Mistral 5 family, including the four public Nano
//! aliases). User configuration can add aliases and override any fact, which is
//! also how a local NemoChonk checkpoint path is mapped to the construct.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::{Config, ModelConfig, ProtocolKind, ProviderConfig};

pub const DEFAULT_LOCAL_CONTEXT_WINDOW: u64 = 32_768;
pub const DEFAULT_MAX_IMAGE_COST_TOKENS: u32 = 3_080;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InputModality {
    Text,
    Image,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelFacts {
    pub context_window: u64,
    pub max_output_tokens: Option<u32>,
    pub input_modalities: Vec<InputModality>,
    pub reasoning_levels: Vec<String>,
    pub reasoning_known: bool,
    pub reasoning_can_turn_off: bool,
    pub picks_own_sampling: bool,
    pub replay_reasoning: bool,
    pub image_cost_tokens: u32,
    pub max_images: Option<u32>,
    pub compaction_prompt: Option<String>,
}

impl ModelFacts {
    fn text_only(context_window: u64, max_output_tokens: Option<u32>) -> Self {
        Self {
            context_window,
            max_output_tokens,
            input_modalities: vec![InputModality::Text],
            reasoning_levels: Vec::new(),
            reasoning_known: false,
            reasoning_can_turn_off: false,
            picks_own_sampling: false,
            replay_reasoning: true,
            image_cost_tokens: 0,
            max_images: None,
            compaction_prompt: None,
        }
    }

    pub fn supports_images(&self) -> bool {
        self.input_modalities.contains(&InputModality::Image)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ModelProfileOverride {
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u32>,
    pub input_modalities: Option<Vec<String>>,
    pub reasoning_levels: Option<Vec<String>>,
    pub reasoning_can_turn_off: Option<bool>,
    pub picks_own_sampling: Option<bool>,
    pub replay_reasoning: Option<bool>,
    pub image_cost_tokens: Option<u32>,
    pub max_images: Option<u32>,
    pub compaction_prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResolvedModelProfile {
    /// Model id after aliases and namespace stripping, used for matching.
    pub canonical_id: String,
    /// Facts before route-specific window caps are applied.
    pub theoretical_context_window: u64,
    /// Window the configured provider actually exposes.
    pub effective_context_window: u64,
    /// True when the effective window came from a route/deployment setting.
    pub context_window_configured: bool,
    pub max_output_tokens: Option<u32>,
    pub input_modalities: Vec<InputModality>,
    pub reasoning_levels: Vec<String>,
    pub reasoning_known: bool,
    pub reasoning_can_turn_off: bool,
    pub picks_own_sampling: bool,
    pub replay_reasoning: bool,
    pub image_cost_tokens: u32,
    pub max_images: Option<u32>,
    pub compaction_prompt: Option<String>,
    pub is_mistral_5: bool,
}

impl ResolvedModelProfile {
    pub fn supports_images(&self) -> bool {
        self.input_modalities.contains(&InputModality::Image)
    }

    pub fn supports_reasoning(&self) -> bool {
        !self.reasoning_levels.is_empty()
    }
}

/// Normalize a model identifier the way Vibe does: lowercase, strip whitespace.
/// Namespace stripping is done separately where the profile table needs it.
pub fn normalize_model_id(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

fn last_segment(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

fn mistral_5_facts() -> ModelFacts {
    ModelFacts {
        context_window: 1_048_576,
        max_output_tokens: None,
        input_modalities: vec![InputModality::Text, InputModality::Image],
        reasoning_levels: vec!["low".into(), "high".into(), "max".into()],
        reasoning_known: true,
        reasoning_can_turn_off: false,
        picks_own_sampling: true,
        replay_reasoning: true,
        image_cost_tokens: DEFAULT_MAX_IMAGE_COST_TOKENS,
        max_images: Some(8),
        compaction_prompt: Some("mistral_5".into()),
    }
}

const MISTRAL_5_IDS: &[&str] = &[
    "mistral-5-flash",
    "mistral-5-0-flash",
    "mistral-flash-5-0",
    "mistral-flash-5-0-2",
    "mistral-5-nano",
    "mistral-5-0-nano",
    "mistral-nano-5-0",
    "mistral-nano-5-0-2",
];

/// Built-in aliases that map local checkpoint/construct names to a known row.
const NEMOCHONK_ALIASES: &[(&str, &str)] = &[
    ("nemochonk-nano", "mistral-5-nano"),
    ("nemochonk", "mistral-5-nano"),
    ("nemo-chonk-nano", "mistral-5-nano"),
];

pub fn is_mistral_5_id(model_id: &str) -> bool {
    let normalized = normalize_model_id(model_id);
    let name = last_segment(&normalized);
    MISTRAL_5_IDS.contains(&name)
}

fn builtin_facts(model_id: &str) -> Option<(ModelFacts, bool)> {
    let name = last_segment(model_id);
    if MISTRAL_5_IDS.contains(&name) {
        return Some((mistral_5_facts(), true));
    }
    let facts = match name {
        "mistral-large-4" | "mistral-large-4-0" => ModelFacts {
            context_window: 1_048_576,
            max_output_tokens: None,
            input_modalities: vec![InputModality::Text, InputModality::Image],
            reasoning_levels: vec!["low".into(), "medium".into(), "high".into()],
            reasoning_known: true,
            reasoning_can_turn_off: false,
            picks_own_sampling: true,
            replay_reasoning: true,
            image_cost_tokens: DEFAULT_MAX_IMAGE_COST_TOKENS,
            max_images: Some(8),
            compaction_prompt: None,
        },
        "mistral-large-2512" => ModelFacts {
            context_window: 262_144,
            max_output_tokens: None,
            input_modalities: vec![InputModality::Text, InputModality::Image],
            reasoning_levels: Vec::new(),
            reasoning_known: true,
            reasoning_can_turn_off: true,
            picks_own_sampling: false,
            replay_reasoning: true,
            image_cost_tokens: DEFAULT_MAX_IMAGE_COST_TOKENS,
            max_images: Some(8),
            compaction_prompt: None,
        },
        "mistral-medium-3.5"
        | "mistral-medium-3-5"
        | "mistral-medium-2604"
        | "mistral-medium-latest"
        | "magistral-medium-latest" => ModelFacts {
            context_window: 262_144,
            max_output_tokens: None,
            input_modalities: vec![InputModality::Text, InputModality::Image],
            reasoning_levels: vec!["high".into()],
            reasoning_known: true,
            reasoning_can_turn_off: true,
            picks_own_sampling: false,
            replay_reasoning: true,
            image_cost_tokens: DEFAULT_MAX_IMAGE_COST_TOKENS,
            max_images: Some(8),
            compaction_prompt: None,
        },
        "zai-glm-5-3" | "zai-glm-5" | "zai-glm-latest" | "zai-glm-5-4" | "zai-glm-5-4-eu"
        | "glm-5-4" => ModelFacts {
            context_window: 1_048_576,
            max_output_tokens: None,
            input_modalities: vec![InputModality::Text],
            reasoning_levels: vec!["low".into(), "high".into(), "max".into()],
            reasoning_known: true,
            reasoning_can_turn_off: false,
            picks_own_sampling: false,
            replay_reasoning: true,
            image_cost_tokens: 0,
            max_images: None,
            compaction_prompt: None,
        },
        "deepseek-v4-1-flash-1017" => ModelFacts {
            context_window: 1_048_576,
            max_output_tokens: None,
            input_modalities: vec![InputModality::Text, InputModality::Image],
            reasoning_levels: vec!["low".into(), "high".into(), "xhigh".into(), "max".into()],
            reasoning_known: true,
            reasoning_can_turn_off: true,
            picks_own_sampling: false,
            replay_reasoning: true,
            image_cost_tokens: 0,
            max_images: Some(20),
            compaction_prompt: None,
        },
        _ => return None,
    };
    Some((facts, false))
}

fn normalize_alias_key(raw: &str) -> String {
    normalize_model_id(raw).replace('\\', "/")
}

/// Resolve the profile for `provider_id`/`model_id` under the given config.
///
/// Alias lookup checks the explicit `model_aliases` map first (whole id, then
/// basename for checkpoint paths), then the built-in NemoChonk aliases, then
/// the known-models table. Overrides in `model_profiles` and on the configured
/// model/provider apply last.
pub fn resolve_model_profile(
    config: &Config,
    provider_id: &str,
    model_id: &str,
) -> ResolvedModelProfile {
    let normalized = normalize_model_id(model_id);
    let alias_target = lookup_alias(config, &normalized);
    let canonical_raw = alias_target.as_deref().unwrap_or(model_id);
    let canonical_id = last_segment(&normalize_model_id(canonical_raw)).to_string();

    let (mut facts, mut is_mistral_5) = builtin_facts(canonical_raw)
        .unwrap_or_else(|| (ModelFacts::text_only(262_144, None), false));
    if is_mistral_5_id(canonical_raw) {
        is_mistral_5 = true;
    }

    // Profile overrides keyed by canonical id or requested alias.
    for key in [
        canonical_id.as_str(),
        canonical_raw,
        model_id,
        normalized.as_str(),
    ] {
        if let Some(ov) = find_profile_override(&config.model_profiles, key) {
            apply_override(&mut facts, ov);
        }
    }

    let pcfg = config.provider.get(provider_id);
    let mcfg = find_model_config(config, provider_id, model_id);
    if let Some(m) = mcfg {
        apply_model_config(&mut facts, m);
    }

    let theoretical_context_window = facts.context_window;
    let mut context_window_configured = false;
    let effective;

    // Explicit route window: model config, provider config, or provider options.
    if let Some(window) = mcfg.and_then(|m| m.context_window) {
        effective = window;
        context_window_configured = true;
    } else if let Some(window) = pcfg.and_then(|p| p.context_window) {
        effective = window;
        context_window_configured = true;
    } else if let Some(window) = pcfg
        .and_then(|p| p.options.get("context_window"))
        .and_then(|v| v.as_u64())
    {
        effective = window;
        context_window_configured = true;
    } else if is_public_mistral(pcfg, provider_id) || is_known_remote_provider(provider_id) {
        effective = theoretical_context_window;
    } else {
        // Local/self-hosted backends do not inherit API deployment limits.
        effective = DEFAULT_LOCAL_CONTEXT_WINDOW;
    }

    let max_output_tokens = mcfg
        .and_then(|m| m.max_output_tokens)
        .or(facts.max_output_tokens)
        .map(|max| {
            if effective > 0 && (max as u64) > effective {
                effective.saturating_sub(1).min(u32::MAX as u64) as u32
            } else {
                max
            }
        });

    ResolvedModelProfile {
        canonical_id,
        theoretical_context_window,
        effective_context_window: effective.max(1),
        context_window_configured,
        max_output_tokens,
        input_modalities: facts.input_modalities,
        reasoning_levels: facts.reasoning_levels,
        reasoning_known: facts.reasoning_known,
        reasoning_can_turn_off: facts.reasoning_can_turn_off,
        picks_own_sampling: facts.picks_own_sampling,
        replay_reasoning: facts.replay_reasoning,
        image_cost_tokens: facts.image_cost_tokens,
        max_images: facts.max_images,
        compaction_prompt: facts.compaction_prompt,
        is_mistral_5,
    }
}

fn lookup_alias(config: &Config, normalized: &str) -> Option<String> {
    for (key, value) in &config.model_aliases {
        let k = normalize_alias_key(key);
        if k == normalized || last_segment(&k) == last_segment(normalized) {
            return Some(value.clone());
        }
    }
    for (alias, target) in NEMOCHONK_ALIASES {
        if *alias == normalized || *alias == last_segment(normalized) {
            return Some((*target).to_string());
        }
    }
    None
}

fn find_profile_override<'a>(
    profiles: &'a BTreeMap<String, ModelProfileOverride>,
    key: &str,
) -> Option<&'a ModelProfileOverride> {
    let normalized = normalize_model_id(key);
    profiles.iter().find_map(|(k, v)| {
        let kn = normalize_model_id(k);
        (kn == normalized || last_segment(&kn) == last_segment(&normalized)).then_some(v)
    })
}

fn apply_override(facts: &mut ModelFacts, ov: &ModelProfileOverride) {
    if let Some(v) = ov.context_window {
        facts.context_window = v;
    }
    if let Some(v) = ov.max_output_tokens {
        facts.max_output_tokens = Some(v);
    }
    if let Some(modalities) = &ov.input_modalities {
        facts.input_modalities =
            parse_modalities(modalities).unwrap_or(facts.input_modalities.clone());
    }
    if let Some(levels) = &ov.reasoning_levels {
        facts.reasoning_levels = levels.iter().map(|s| normalize_level(s)).collect();
        facts.reasoning_known = true;
    }
    if let Some(v) = ov.reasoning_can_turn_off {
        facts.reasoning_can_turn_off = v;
    }
    if let Some(v) = ov.picks_own_sampling {
        facts.picks_own_sampling = v;
    }
    if let Some(v) = ov.replay_reasoning {
        facts.replay_reasoning = v;
    }
    if let Some(v) = ov.image_cost_tokens {
        facts.image_cost_tokens = v;
    }
    if let Some(v) = ov.max_images {
        facts.max_images = Some(v);
    }
    if let Some(v) = &ov.compaction_prompt {
        facts.compaction_prompt = Some(v.clone());
    }
}

fn apply_model_config(facts: &mut ModelFacts, m: &ModelConfig) {
    if let Some(v) = m.context_window {
        facts.context_window = v;
    }
    if let Some(modalities) = &m.input_modalities
        && let Some(parsed) = parse_modalities(modalities)
    {
        facts.input_modalities = parsed;
    }
    if let Some(v) = m.picks_own_sampling {
        facts.picks_own_sampling = v;
    }
    if let Some(v) = m.replay_reasoning {
        facts.replay_reasoning = v;
    }
    if let Some(v) = &m.compaction_prompt {
        facts.compaction_prompt = Some(v.clone());
    }
    if let Some(v) = m.image_cost_tokens {
        facts.image_cost_tokens = v;
    }
    if let Some(v) = m.max_images {
        facts.max_images = Some(v);
    }
}

fn parse_modalities(raw: &[String]) -> Option<Vec<InputModality>> {
    let mut out = Vec::new();
    for item in raw {
        match item.to_ascii_lowercase().as_str() {
            "text" => out.push(InputModality::Text),
            "image" | "images" | "vision" => out.push(InputModality::Image),
            _ => return None,
        }
    }
    (!out.is_empty()).then_some(out)
}

pub fn normalize_level(level: &str) -> String {
    match level.trim().to_ascii_lowercase().as_str() {
        "none" | "off" | "disabled" | "disable" => "off".to_string(),
        other => other.to_string(),
    }
}

/// Find the configured model entry by exact id, canonical id or last segment.
pub fn find_model_config<'a>(
    config: &'a Config,
    provider_id: &str,
    model_id: &str,
) -> Option<&'a ModelConfig> {
    let pcfg = config.provider.get(provider_id)?;
    if let Some(m) = pcfg.models.get(model_id) {
        return Some(m);
    }
    let normalized = normalize_model_id(model_id);
    let alias_target = lookup_alias(config, &normalized);
    let canonical = alias_target.as_deref().map(normalize_model_id);
    let wanted = [
        Some(last_segment(&normalized).to_string()),
        canonical.as_deref().map(last_segment).map(str::to_string),
    ];
    pcfg.models.iter().find_map(|(k, v)| {
        let kn = normalize_model_id(k);
        wanted
            .iter()
            .flatten()
            .any(|w| last_segment(&kn) == w)
            .then_some(v)
    })
}

fn is_public_mistral(pcfg: Option<&ProviderConfig>, provider_id: &str) -> bool {
    if provider_id != "mistral" {
        return false;
    }
    match pcfg.and_then(|p| p.resolved_base_url()) {
        Some(url) => url.contains("api.mistral.ai"),
        None => true,
    }
}

fn is_known_remote_provider(provider_id: &str) -> bool {
    matches!(
        provider_id,
        "openai" | "anthropic" | "google" | "openrouter"
    )
}

/// Validate and select the reasoning effort for a request.
///
/// Priority: session/agent variant > agent variant > model config
/// `reasoning_effort` > `ModelConfig.reasoning` boolean. Returns `Ok(None)`
/// when the model receives no explicit effort.
pub fn select_reasoning_effort(
    profile: &ResolvedModelProfile,
    config: &Config,
    provider_id: &str,
    model_id: &str,
    variant: Option<&str>,
    agent_variant: Option<&str>,
    model_reasoning: Option<bool>,
) -> Result<Option<String>, String> {
    let mcfg = config
        .provider
        .get(provider_id)
        .and_then(|p| p.models.get(model_id));
    let requested = variant
        .map(str::to_string)
        .or_else(|| agent_variant.map(str::to_string))
        .or_else(|| mcfg.and_then(|m| m.reasoning_effort.clone()))
        .or_else(|| {
            model_reasoning
                .filter(|enabled| *enabled)
                .map(|_| "high".to_string())
        });

    let Some(raw) = requested else {
        return Ok(None);
    };
    let level = normalize_level(&raw);
    if !profile.reasoning_known {
        // Unknown model facts: pass the requested effort through for the
        // provider to judge, like Vibe does with unknown reasoning support.
        return Ok(Some(level));
    }
    if level == "off" {
        if !profile.supports_reasoning() {
            return Ok(None);
        }
        if profile.reasoning_can_turn_off {
            return Ok(Some(level));
        }
        return Err(format!(
            "Model `{}` cannot disable reasoning; supported levels: {}",
            profile.canonical_id,
            profile.reasoning_levels.join(", ")
        ));
    }
    if !profile.supports_reasoning() {
        return Err(format!(
            "Model `{}` does not support reasoning effort `{raw}`",
            profile.canonical_id
        ));
    }
    if !profile.reasoning_levels.iter().any(|l| l == &level) {
        return Err(format!(
            "Unsupported reasoning effort `{raw}` for model `{}`; supported levels: {}",
            profile.canonical_id,
            profile.reasoning_levels.join(", ")
        ));
    }
    Ok(Some(level))
}

/// Compaction prompt bundle selected for the model that writes the summary.
pub fn compaction_prompt_bundle(profile: &ResolvedModelProfile) -> Option<String> {
    profile.compaction_prompt.clone()
}

/// Whether the endpoint protocol can carry image input at all.
pub fn protocol_supports_images(protocol: &ProtocolKind) -> bool {
    matches!(
        protocol,
        ProtocolKind::LocalOpenaiChat
            | ProtocolKind::OpenaiResponses
            | ProtocolKind::AnthropicMessages
            | ProtocolKind::GoogleGemini
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn all_four_nano_aliases_resolve_to_mistral_5_facts() {
        let cfg = Config::default();
        for alias in [
            "mistral-5-nano",
            "mistral-5-0-nano",
            "mistral-nano-5-0",
            "mistral-nano-5-0-2",
        ] {
            let p = resolve_model_profile(&cfg, "mistral", alias);
            assert_eq!(p.canonical_id, alias, "alias {alias} normalized");
            assert_eq!(p.theoretical_context_window, 1_048_576);
            assert_eq!(p.reasoning_levels, vec!["low", "high", "max"]);
            assert!(!p.reasoning_can_turn_off);
            assert!(p.picks_own_sampling);
            assert!(p.supports_images());
            assert_eq!(p.compaction_prompt.as_deref(), Some("mistral_5"));
            assert!(p.is_mistral_5);
        }
    }

    #[test]
    fn local_provider_does_not_inherit_the_api_window() {
        let cfg = Config::default();
        let p = resolve_model_profile(&cfg, "llama", "mistral-5-nano");
        assert_eq!(p.theoretical_context_window, 1_048_576);
        assert_eq!(p.effective_context_window, DEFAULT_LOCAL_CONTEXT_WINDOW);
        assert!(!p.context_window_configured);
    }

    #[test]
    fn explicit_alias_and_route_window_are_configurable() {
        let mut cfg = Config::default();
        cfg.model_aliases
            .insert("/models/nemochonk-q4".into(), "mistral-5-nano".into());
        cfg.provider.insert(
            "local".into(),
            ProviderConfig {
                protocol: Some(ProtocolKind::LocalOpenaiChat),
                context_window: Some(131_072),
                ..Default::default()
            },
        );
        let p = resolve_model_profile(&cfg, "local", "/models/nemochonk-q4");
        assert!(p.is_mistral_5);
        assert_eq!(p.effective_context_window, 131_072);
        assert!(p.context_window_configured);
    }

    #[test]
    fn reasoning_effort_selection_rejects_invalid_levels() {
        let cfg = Config::default();
        let p = resolve_model_profile(&cfg, "mistral", "mistral-5-nano");
        assert_eq!(
            select_reasoning_effort(
                &p,
                &cfg,
                "mistral",
                "mistral-5-nano",
                Some("max"),
                None,
                None
            )
            .unwrap(),
            Some("max".to_string())
        );
        assert!(
            select_reasoning_effort(
                &p,
                &cfg,
                "mistral",
                "mistral-5-nano",
                Some("medium"),
                None,
                None
            )
            .unwrap_err()
            .contains("Unsupported reasoning effort")
        );
        assert!(
            select_reasoning_effort(
                &p,
                &cfg,
                "mistral",
                "mistral-5-nano",
                Some("off"),
                None,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn unknown_model_reasoning_effort_is_passed_through() {
        let cfg = Config::default();
        let p = resolve_model_profile(&cfg, "local", "custom-model");
        assert!(!p.reasoning_known);
        assert_eq!(
            select_reasoning_effort(&p, &cfg, "local", "custom-model", Some("high"), None, None)
                .unwrap(),
            Some("high".to_string())
        );
    }

    #[test]
    fn sampling_policy_is_reported_per_model() {
        let cfg = Config::default();
        let n = resolve_model_profile(&cfg, "mistral", "mistral-nano-5-0");
        assert!(n.picks_own_sampling);
        let large = resolve_model_profile(&cfg, "mistral", "mistral-large-2512");
        assert!(!large.picks_own_sampling);
        assert!(large.reasoning_levels.is_empty());
    }
}
