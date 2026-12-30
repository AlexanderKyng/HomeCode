//! Token-aware request budgeting and compaction thresholds.
//!
//! Threshold rule ported from Vibe's `completion_profile/bounds.py`:
//! `lower = max(10000, min(50000, W // 2))`,
//! `upper = W - min(24000, ceil(W / 4))`,
//! `threshold = clamp(min(256000, W - 60000), lower, upper)`.

use serde::Serialize;

use crate::config::CompactionConfig;
use crate::ir::{Message, Part};
use crate::model_profile::ResolvedModelProfile;

pub const THRESHOLD_MIN_CAP: u64 = 50_000;
pub const THRESHOLD_MIN_FLOOR: u64 = 10_000;
pub const SUMMARY_HEADROOM_CAP: u64 = 24_000;
pub const DEFAULT_THRESHOLD_GAP: u64 = 60_000;
pub const DEFAULT_THRESHOLD_CAP: u64 = 256_000;
pub const DEFAULT_CONTEXT_WINDOW: u64 = 262_144;
pub const MINIMUM_CONTEXT_WINDOW: u64 = 13_334;
pub const REQUIRED_MAX_TOKENS_FALLBACK: u32 = 32_768;
const MESSAGE_OVERHEAD_TOKENS: u64 = 8;
const IMAGE_COST_FALLBACK: u32 = 3_080;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThresholdBounds {
    pub minimum: u64,
    pub maximum: u64,
    pub default: u64,
}

pub fn threshold_bounds(context_window: u64) -> Result<ThresholdBounds, String> {
    if context_window < MINIMUM_CONTEXT_WINDOW {
        return Err(format!(
            "a context window of {context_window} tokens is too small; the smallest is {MINIMUM_CONTEXT_WINDOW}"
        ));
    }
    let minimum = THRESHOLD_MIN_FLOOR.max(THRESHOLD_MIN_CAP.min(context_window / 2));
    let headroom = SUMMARY_HEADROOM_CAP.min(context_window.div_ceil(4));
    let maximum = context_window.saturating_sub(headroom);
    if maximum < minimum {
        return Err(format!(
            "a context window of {context_window} tokens is too small; the smallest is {MINIMUM_CONTEXT_WINDOW}"
        ));
    }
    let preferred = DEFAULT_THRESHOLD_CAP.min(context_window.saturating_sub(DEFAULT_THRESHOLD_GAP));
    Ok(ThresholdBounds {
        minimum,
        maximum,
        default: preferred.clamp(minimum, maximum),
    })
}

pub fn check_threshold(
    value: u64,
    bounds: ThresholdBounds,
    context_window: u64,
) -> Result<u64, String> {
    if (bounds.minimum..=bounds.maximum).contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "compaction threshold {value} is outside {}..{} for a {context_window}-token context window; set a threshold in that range or leave it unset to use the model's default",
            bounds.minimum, bounds.maximum
        ))
    }
}

/// Effective compaction threshold for a model route and config.
pub fn compaction_threshold(context_window: u64, cfg: &CompactionConfig) -> Result<u64, String> {
    let bounds = threshold_bounds(context_window)?;
    match cfg.threshold {
        Some(value) => check_threshold(value, bounds, context_window),
        None => Ok(bounds.default),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TokenEstimator {
    chars_per_token: u32,
}

impl TokenEstimator {
    pub fn new(chars_per_token: u32) -> Self {
        Self {
            chars_per_token: chars_per_token.max(1),
        }
    }

    pub fn tokens_for_text(&self, text: &str) -> u64 {
        // Bytes are a conservative proxy for Unicode text: CJK and emoji
        // occupy more bytes than characters and consume more tokens.
        (text.len() as u64).div_ceil(self.chars_per_token as u64)
    }

    pub fn tokens_for_serialized<T: Serialize + ?Sized>(&self, value: &T) -> u64 {
        match serde_json::to_vec(value) {
            Ok(bytes) => (bytes.len() as u64).div_ceil(self.chars_per_token as u64),
            Err(_) => self.tokens_for_text("null"),
        }
    }

    pub fn message_image_count(message: &Message) -> u64 {
        let mut count = 0;
        for part in &message.parts {
            match part {
                Part::File { mime, .. } if mime.starts_with("image/") => count += 1,
                Part::Tool { state, .. } => {
                    if let Some(attachments) =
                        state.metadata.get("attachments").and_then(|v| v.as_array())
                    {
                        count += attachments
                            .iter()
                            .filter(|a| {
                                a.get("mime")
                                    .and_then(|m| m.as_str())
                                    .is_some_and(|m| m.starts_with("image/"))
                            })
                            .count() as u64;
                    }
                }
                _ => {}
            }
        }
        count
    }

    pub fn message_tokens(&self, message: &Message, image_cost_tokens: u32) -> u64 {
        let mut tokens = MESSAGE_OVERHEAD_TOKENS;
        let mut images = 0u64;
        for part in &message.parts {
            match part {
                Part::Text { text, ignored, .. } if !*ignored => {
                    tokens += self.tokens_for_text(text);
                }
                Part::Text { .. } => {}
                Part::Reasoning { text, .. } => tokens += self.tokens_for_text(text),
                Part::Tool {
                    tool,
                    state,
                    call_id,
                    ..
                } => {
                    tokens += self.tokens_for_text(tool) + self.tokens_for_text(call_id);
                    tokens += self.tokens_for_serialized(&state.input);
                    if let Some(output) = &state.output {
                        tokens += self.tokens_for_text(output);
                    }
                    if let Some(error) = &state.error {
                        tokens += self.tokens_for_text(error);
                    }
                    if let Some(attachments) =
                        state.metadata.get("attachments").and_then(|v| v.as_array())
                    {
                        images += attachments
                            .iter()
                            .filter(|a| {
                                a.get("mime")
                                    .and_then(|m| m.as_str())
                                    .is_some_and(|m| m.starts_with("image/"))
                            })
                            .count() as u64;
                    }
                }
                Part::File { mime, .. } if mime.starts_with("image/") => images += 1,
                Part::File { .. } => {}
                Part::Compaction { .. } | Part::Patch { .. } | Part::Subtask { .. } => {
                    tokens += self.tokens_for_text(&format!("{part:?}"));
                }
                Part::StepStart { .. } | Part::StepFinish { .. } => {}
            }
        }
        tokens + images * image_cost_tokens as u64
    }

    pub fn request_tokens(
        &self,
        system_blocks: &[String],
        messages: &[Message],
        tool_specs: &[crate::ir::ToolSpecView<'_>],
        image_cost_tokens: u32,
    ) -> u64 {
        let mut tokens = 0u64;
        for block in system_blocks {
            tokens += self.tokens_for_text(block) + 4;
        }
        for tool in tool_specs {
            tokens += self.tokens_for_text(tool.name) + self.tokens_for_text(tool.description);
            tokens += self.tokens_for_serialized(tool.parameters);
            tokens += 8;
        }
        for message in messages {
            tokens += self.message_tokens(message, image_cost_tokens);
        }
        tokens
    }
}

/// Estimated request size for a slice of messages, including tool schemas,
/// images, and a configured output reserve.
pub fn estimate_request_tokens(
    cfg: &CompactionConfig,
    system_blocks: &[String],
    messages: &[Message],
    tool_specs: &[crate::ir::ToolSpecView<'_>],
    profile: &ResolvedModelProfile,
) -> u64 {
    let estimator = TokenEstimator::new(cfg.chars_per_token);
    let image_cost = if profile.image_cost_tokens > 0 {
        profile.image_cost_tokens
    } else {
        IMAGE_COST_FALLBACK
    };
    estimator.request_tokens(system_blocks, messages, tool_specs, image_cost)
}

/// The prompt budget in tokens after reserving the response tokens.
pub fn prompt_budget(
    effective_window: u64,
    output_reserve: Option<u32>,
    compaction_reserve: u64,
) -> u64 {
    effective_window
        .saturating_sub(output_reserve.unwrap_or(0) as u64)
        .saturating_sub(compaction_reserve)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_matches_vibe_bounds_rule() {
        let b = threshold_bounds(1_048_576).unwrap();
        assert_eq!(b.minimum, 50_000);
        assert_eq!(b.maximum, 1_048_576 - 24_000);
        assert_eq!(b.default, 256_000);

        let b = threshold_bounds(262_144).unwrap();
        assert_eq!(b.minimum, 50_000);
        assert_eq!(b.maximum, 262_144 - 24_000);
        assert_eq!(b.default, 202_144);

        let b = threshold_bounds(32_768).unwrap();
        assert_eq!(b.minimum, 16_384);
        assert_eq!(b.maximum, 32_768 - 8_192);
        assert_eq!(b.default, 16_384);

        let b = threshold_bounds(13_334).unwrap();
        assert_eq!(b.minimum, 10_000);
        assert_eq!(b.maximum, 13_334 - 3_334);
        assert!(threshold_bounds(13_333).is_err());
    }

    #[test]
    fn explicit_threshold_outside_bounds_is_refused() {
        let cfg = CompactionConfig {
            threshold: Some(5_000),
            ..Default::default()
        };
        assert!(compaction_threshold(32_768, &cfg).is_err());
        let cfg = CompactionConfig {
            threshold: Some(20_000),
            ..Default::default()
        };
        assert_eq!(compaction_threshold(32_768, &cfg).unwrap(), 20_000);
    }

    #[test]
    fn estimator_counts_tools_messages_and_images() {
        use crate::id::{self, Prefix};
        use crate::ir::{MessageRole, Usage};
        let est = TokenEstimator::new(4);
        let msg = Message {
            id: "m".into(),
            session_id: "s".into(),
            role: MessageRole::User,
            parent_id: None,
            agent: None,
            model: None,
            system: None,
            finish_reason: None,
            error: None,
            cost: 0.0,
            tokens: Usage::default(),
            time_created: 0,
            time_completed: None,
            parts: vec![Part::Text {
                id: id::ascending(Prefix::Part),
                session_id: "s".into(),
                message_id: "m".into(),
                text: "x".repeat(4000),
                synthetic: false,
                ignored: false,
            }],
        };
        assert!(est.message_tokens(&msg, 0) >= 1000);
        let tools = [crate::ir::ToolSpecView {
            name: "bash",
            description: "run",
            parameters: &serde_json::json!({"type": "object"}),
        }];
        let mut with_image = msg.clone();
        with_image.parts.push(Part::File {
            id: id::ascending(Prefix::Part),
            session_id: "s".into(),
            message_id: "m".into(),
            mime: "image/png".into(),
            url: "data:image/png;base64,AAAA".into(),
            filename: None,
        });
        let with = est.request_tokens(&[], &[with_image], &tools, 3000);
        let without = est.request_tokens(&[], &[msg], &[], 0);
        assert!(with > without + 2900);
    }
}
