use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("failed to read auth store at {0}: {1}")]
    Io(String, #[source] std::io::Error),
    #[error("failed to parse auth store: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuthEntry {
    Api {
        key: String,
    },
    Oauth {
        access: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refresh: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires: Option<i64>,
    },
    #[serde(rename = "wellknown")]
    WellKnown {
        key: String,
        token: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct AuthStore {
    entries: BTreeMap<String, AuthEntry>,
}

impl AuthStore {
    pub fn load(path: &Path) -> Result<Self, AuthError> {
        if let Ok(content) = std::env::var("HOMECODE_AUTH_CONTENT")
            .or_else(|_| std::env::var("OPENCODE_AUTH_CONTENT"))
            && !content.trim().is_empty()
        {
            let entries: BTreeMap<String, AuthEntry> = serde_json::from_str(&content)?;
            return Ok(Self { entries });
        }

        if !path.exists() {
            return Ok(Self::default());
        }

        let raw =
            fs::read_to_string(path).map_err(|e| AuthError::Io(path.display().to_string(), e))?;
        let entries: BTreeMap<String, AuthEntry> = serde_json::from_str(&raw)?;
        Ok(Self { entries })
    }

    pub fn save(&self, path: &Path) -> Result<(), AuthError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| AuthError::Io(parent.display().to_string(), e))?;
        }
        let body = serde_json::to_string_pretty(&self.entries)?;
        fs::write(path, body).map_err(|e| AuthError::Io(path.display().to_string(), e))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = fs::Permissions::from_mode(0o600);
            let _ = fs::set_permissions(path, perms);
        }

        Ok(())
    }

    pub fn get(&self, provider_id: &str) -> Option<&AuthEntry> {
        self.entries.get(provider_id)
    }

    pub fn set(&mut self, provider_id: impl Into<String>, entry: AuthEntry) {
        self.entries.insert(provider_id.into(), entry);
    }

    pub fn remove(&mut self, provider_id: &str) -> Option<AuthEntry> {
        self.entries.remove(provider_id)
    }

    pub fn api_key_for(&self, provider_id: &str) -> Option<String> {
        if let Some(entry) = self.entries.get(provider_id) {
            match entry {
                AuthEntry::Api { key } if !key.is_empty() => return Some(key.clone()),
                AuthEntry::Oauth { access, .. } if !access.is_empty() => {
                    return Some(access.clone());
                }
                AuthEntry::WellKnown { token, .. } if !token.is_empty() => {
                    return Some(token.clone());
                }
                _ => {}
            }
        }

        let env_candidates: &[&str] = match provider_id {
            "openai" => &["OPENAI_API_KEY"],
            "anthropic" => &["ANTHROPIC_API_KEY"],
            "google" => &[
                "GEMINI_API_KEY",
                "GOOGLE_GENERATIVE_AI_API_KEY",
                "GOOGLE_API_KEY",
            ],
            "openrouter" => &["OPENROUTER_API_KEY"],
            "mistral" => &["MISTRAL_API_KEY"],
            _ => &[],
        };

        for var in env_candidates {
            if let Ok(val) = std::env::var(var)
                && !val.trim().is_empty()
            {
                return Some(val);
            }
        }
        None
    }
}
