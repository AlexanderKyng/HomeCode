use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::dto::ConnectStatusDto;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayConfig {
    /// Outbound control endpoint, e.g. wss://relay.example:8444/tunnel
    #[serde(default)]
    pub control_url: String,
    /// Public URL advertised to Android, e.g. https://node-hash.relay.example:8443
    #[serde(default)]
    pub public_url: String,
    #[serde(default)]
    pub node_id: String,
    /// Shared secret presented by this host to the relay control endpoint.
    #[serde(default)]
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_bind")]
    pub bind_addr: String,
    #[serde(default = "default_server_name")]
    pub server_name: String,
    #[serde(default)]
    pub lan_url: Option<String>,
    #[serde(default)]
    pub relay: Option<RelayConfig>,
}

fn default_bind() -> String {
    "0.0.0.0:8443".to_string()
}

fn default_server_name() -> String {
    "HomeCode Desktop".to_string()
}

impl Default for MobileSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_addr: default_bind(),
            server_name: default_server_name(),
            lan_url: None,
            relay: None,
        }
    }
}

impl MobileSettings {
    pub fn path(paths: &homecode_core::paths::AppPaths) -> PathBuf {
        paths.state.join("mobile-settings.json")
    }

    pub fn load(paths: &homecode_core::paths::AppPaths) -> Self {
        let path = Self::path(paths);
        fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, paths: &homecode_core::paths::AppPaths) -> Result<(), String> {
        let path = Self::path(paths);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create mobile state dir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_private(&path, body.as_bytes())?;
        Ok(())
    }
}

pub fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut file = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    file.write_all(bytes)
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    Ok(())
}

impl ConnectStatusDto {
    pub fn from_settings(settings: &MobileSettings, listening: bool, pin: Option<String>) -> Self {
        let relay_url = settings.relay.as_ref().map(|r| r.public_url.clone());
        let relay_public = relay_url.clone();
        Self {
            enabled: settings.enabled,
            listening,
            lan_url: settings.lan_url.clone(),
            relay_url: relay_public,
            relay_connected: false,
            cert_pin_sha256: pin,
            active_connections: 0,
        }
    }
}
