use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use hyper_util::service::TowerToHyperService;
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;

use crate::http;
use crate::hub::MobileHub;

pub struct MobileServerHandle {
    pub addr: SocketAddr,
    shutdown: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl MobileServerHandle {
    pub async fn stop(self) {
        let _ = self.shutdown.send(true);
        let _ = self.task.await;
    }
}

pub fn tls_config(hub: &MobileHub) -> Result<ServerConfig, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cert = CertificateDer::from(hub.identity.cert_der.clone());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(hub.identity.key_der.clone()));
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("configure TLS 1.3: {e}"))?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|e| format!("load host TLS certificate: {e}"))?;
    Ok(config)
}

pub async fn start(hub: Arc<MobileHub>, bind_addr: &str) -> Result<MobileServerHandle, String> {
    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|e| format!("bind mobile server {bind_addr}: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("mobile local addr: {e}"))?;
    let acceptor = TlsAcceptor::from(Arc::new(tls_config(&hub)?));
    hub.mark_started(&addr.to_string());
    let (shutdown, mut shutdown_rx) = watch::channel(false);
    let hub_for_task = Arc::clone(&hub);
    let router = http::router(Arc::clone(&hub));
    let task = tokio::spawn(async move {
        let mut tasks: JoinSet<()> = JoinSet::new();
        loop {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, peer)) => {
                            let acceptor = acceptor.clone();
                            let router = router.clone();
                            let hub = Arc::clone(&hub_for_task);
                            let _ = stream.set_nodelay(true);
                            tasks.spawn(async move {
                                struct ConnGuard(Arc<MobileHub>);
                                impl Drop for ConnGuard {
                                    fn drop(&mut self) {
                                        self.0.set_runtime(|rt| {
                                            rt.active_connections = rt.active_connections.saturating_sub(1);
                                        });
                                    }
                                }
                                let _guard = ConnGuard(Arc::clone(&hub));
                                hub.set_runtime(|rt| {
                                    rt.active_connections = rt.active_connections.saturating_add(1);
                                });
                                let _ = peer;
                                let tls = match tokio::time::timeout(
                                    Duration::from_secs(10),
                                    acceptor.accept(stream),
                                ).await {
                                    Ok(Ok(tls)) => tls,
                                    _ => return,
                                };
                                let io = TokioIo::new(tls);
                                let service = TowerToHyperService::new(router);
                                let builder = AutoBuilder::new(TokioExecutor::new());
                                let _ = builder
                                    .serve_connection_with_upgrades(io, service)
                                    .await;
                            });
                        }
                        Err(e) => {
                            tracing::warn!("mobile TLS accept error: {e}");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                }
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            }
        }
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        hub_for_task.mark_stopped();
    });
    Ok(MobileServerHandle {
        addr,
        shutdown,
        task,
    })
}
