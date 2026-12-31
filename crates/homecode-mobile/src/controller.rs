use std::sync::Arc;

use homecode_core::paths::AppPaths;
use homecode_session::SessionEngine;
use tokio::sync::Mutex as AsyncMutex;

use crate::dto::{
    ConnectStatusDto, PairedDeviceDto, PairingExchangeRequest, PairingExchangeResponse,
};
use crate::hub::{ApiError, MobileHub, PairingBundle};
use crate::relay::{self, RelayClientHandle};
use crate::server::{self, MobileServerHandle};
use crate::settings::MobileSettings;

pub struct MobileController {
    pub hub: Arc<MobileHub>,
    server: AsyncMutex<Option<MobileServerHandle>>,
    relay: AsyncMutex<Option<RelayClientHandle>>,
}

impl MobileController {
    pub fn load(engine: Arc<SessionEngine>, paths: AppPaths) -> Result<Arc<Self>, String> {
        let hub = MobileHub::load(engine, paths)?;
        Ok(Arc::new(Self {
            hub,
            server: AsyncMutex::new(None),
            relay: AsyncMutex::new(None),
        }))
    }

    pub async fn start_if_enabled(self: &Arc<Self>) -> Result<(), String> {
        if self.hub.settings().enabled {
            self.start().await
        } else {
            Ok(())
        }
    }

    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        self.hub.ensure_bus_listener();
        let settings = self.hub.settings();
        let mut guard = self.server.lock().await;
        if guard.is_none() {
            let handle = server::start(Arc::clone(&self.hub), &settings.bind_addr).await?;
            *guard = Some(handle);
        }
        drop(guard);
        let effective = self.hub.effective_lan_url();
        if self.hub.settings().lan_url.is_none()
            && let Some(url) = effective
        {
            let _ = self.hub.update_settings(|s| s.lan_url = Some(url));
        }
        self.ensure_relay().await?;
        Ok(())
    }

    async fn ensure_relay(self: &Arc<Self>) -> Result<(), String> {
        let settings = self.hub.settings();
        let mut guard = self.relay.lock().await;
        if guard.is_some() {
            return Ok(());
        }
        if let Some(cfg) = settings.relay.clone()
            && !cfg.control_url.trim().is_empty()
            && !cfg.node_id.trim().is_empty()
        {
            let handle = relay::start_relay_client(Arc::clone(&self.hub), cfg).await?;
            *guard = Some(handle);
        }
        Ok(())
    }

    pub async fn stop(&self) {
        if let Some(handle) = self.relay.lock().await.take() {
            handle.stop().await;
        }
        if let Some(handle) = self.server.lock().await.take() {
            handle.stop().await;
        }
        self.hub.set_runtime(|rt| rt.relay_connected = false);
        self.hub.mark_stopped();
    }

    pub async fn enable(
        self: &Arc<Self>,
        mut settings: MobileSettings,
    ) -> Result<MobileSettings, String> {
        settings.enabled = true;
        self.hub.update_settings(|s| *s = settings.clone())?;
        self.restart().await?;
        Ok(self.hub.settings())
    }

    pub async fn disable(self: &Arc<Self>) -> Result<MobileSettings, String> {
        let updated = self.hub.update_settings(|s| s.enabled = false)?;
        self.stop().await;
        Ok(updated)
    }

    pub async fn restart(self: &Arc<Self>) -> Result<(), String> {
        // Stop relay/server first so a bind/config change takes effect cleanly.
        if let Some(handle) = self.relay.lock().await.take() {
            handle.stop().await;
        }
        if let Some(handle) = self.server.lock().await.take() {
            handle.stop().await;
        }
        self.start().await
    }

    pub async fn save_and_restart(
        self: &Arc<Self>,
        settings: MobileSettings,
    ) -> Result<MobileSettings, String> {
        self.hub.update_settings(|s| *s = settings)?;
        if self.hub.settings().enabled {
            self.restart().await?;
        } else {
            self.stop().await;
        }
        Ok(self.hub.settings())
    }

    pub fn status(&self) -> ConnectStatusDto {
        self.hub.connect_status()
    }

    pub fn devices(&self) -> Result<Vec<PairedDeviceDto>, ApiError> {
        self.hub.list_devices()
    }

    pub fn revoke_device(&self, device_id: &str) -> Result<bool, ApiError> {
        self.hub.revoke_device(device_id)
    }

    pub async fn pairing_bundle(self: &Arc<Self>) -> Result<PairingBundle, String> {
        if !self.hub.settings().enabled {
            return Err(
                "Enable mobile connectivity before generating a pairing QR code".to_string(),
            );
        }
        if self.server.lock().await.is_none() {
            self.start().await?;
        }
        if self.hub.runtime_status().bound_addr.is_none() {
            return Err("Mobile server is not listening".to_string());
        }
        self.hub.create_pairing_bundle()
    }

    pub fn exchange_pairing(
        &self,
        req: PairingExchangeRequest,
        remote_ip: &str,
    ) -> Result<PairingExchangeResponse, ApiError> {
        self.hub.exchange_pairing(req, remote_ip)
    }
}
