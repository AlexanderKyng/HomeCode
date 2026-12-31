//! Encrypted relay fallback.
//!
//! The relay is a blind TCP/TLS passthrough multiplexer: Android connects with
//! TLS to a per-node SNI endpoint, and the relay forwards the raw TLS bytes to
//! the HomeCode Core host over its outbound control connection. TLS 1.3 is
//! therefore terminated inside HomeCode Core, never at the relay.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc, watch};
use tokio_tungstenite::tungstenite::Message as ClientWsMessage;
use url::Url;

use crate::hub::MobileHub;
use crate::settings::RelayConfig;

const FRAME_OPEN: u8 = 1;
const FRAME_DATA: u8 = 2;
const FRAME_CLOSE: u8 = 3;

fn encode_frame(opcode: u8, stream_id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(opcode);
    out.extend_from_slice(&stream_id.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn decode_frame(data: &[u8]) -> Option<(u8, u32, &[u8])> {
    if data.len() < 5 {
        return None;
    }
    let opcode = data[0];
    let id = u32::from_be_bytes([data[1], data[2], data[3], data[4]]);
    Some((opcode, id, &data[5..]))
}

pub struct RelayClientHandle {
    shutdown: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl RelayClientHandle {
    pub async fn stop(self) {
        let _ = self.shutdown.send(true);
        let _ = self.task.await;
    }
}

pub async fn start_relay_client(
    hub: Arc<MobileHub>,
    cfg: RelayConfig,
) -> Result<RelayClientHandle, String> {
    if cfg.control_url.trim().is_empty() || cfg.node_id.trim().is_empty() {
        return Err("relay requires controlUrl and nodeId".to_string());
    }
    let (shutdown, rx) = watch::channel(false);
    let hub_bg = Arc::clone(&hub);
    let task = tokio::spawn(async move {
        relay_client_loop(hub_bg, cfg, rx).await;
    });
    Ok(RelayClientHandle { shutdown, task })
}

async fn relay_client_loop(
    hub: Arc<MobileHub>,
    cfg: RelayConfig,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut backoff = Duration::from_secs(1);
    loop {
        if *shutdown.borrow() {
            break;
        }
        let mut url = match Url::parse(&cfg.control_url) {
            Ok(u) => u,
            Err(e) => {
                tracing::error!("invalid relay control URL: {e}");
                break;
            }
        };
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("node", &cfg.node_id);
            qp.append_pair("token", &cfg.token);
        }
        let connect = tokio::time::timeout(
            Duration::from_secs(10),
            tokio_tungstenite::connect_async(url.as_str()),
        )
        .await;
        match connect {
            Ok(Ok((ws, _resp))) => {
                backoff = Duration::from_secs(1);
                hub.set_runtime(|rt| rt.relay_connected = true);
                let result = relay_client_session(&hub, ws, &mut shutdown).await;
                hub.set_runtime(|rt| rt.relay_connected = false);
                if let Err(err) = result {
                    tracing::warn!("relay session ended: {err}");
                }
            }
            Ok(Err(err)) => {
                tracing::warn!("relay connect failed: {err}");
            }
            Err(_) => {
                tracing::warn!("relay connect timed out");
            }
        }
        hub.set_runtime(|rt| rt.relay_connected = false);
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {}
            _ = shutdown.changed() => break,
        }
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

async fn relay_client_session(
    hub: &Arc<MobileHub>,
    ws: tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<(), String> {
    let (mut sink, mut stream) = ws.split();
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(1024);
    let writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if sink
                .send(ClientWsMessage::Binary(frame.into()))
                .await
                .is_err()
            {
                break;
            }
        }
    });
    let mut streams: HashMap<u32, mpsc::Sender<Vec<u8>>> = HashMap::new();
    let mut shutdown_watch = shutdown.clone();
    loop {
        tokio::select! {
            _ = shutdown_watch.changed() => {
                if *shutdown_watch.borrow() {
                    break;
                }
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(ClientWsMessage::Binary(data))) => {
                        if let Some((op, id, payload)) = decode_frame(&data) {
                            match op {
                                FRAME_OPEN => {
                                    let bound = hub.runtime_status().bound_addr.clone();
                                    let Some(bound) = bound else { continue };
                                    let target = local_target(&bound);
                                    let (stream_tx, mut stream_rx) = mpsc::channel::<Vec<u8>>(256);
                                    streams.insert(id, stream_tx);
                                    let out = out_tx.clone();
                                    let hub = Arc::clone(hub);
                                    tokio::spawn(async move {
                                        let tcp = match tokio::time::timeout(
                                            Duration::from_secs(5),
                                            TcpStream::connect(&target),
                                        ).await {
                                            Ok(Ok(t)) => t,
                                            _ => {
                                                let _ = out.send(encode_frame(FRAME_CLOSE, id, &[])).await;
                                                return;
                                            }
                                        };
                                        let (mut reader, mut writer) = tcp.into_split();
                                        let write_task = tokio::spawn(async move {
                                            while let Some(chunk) = stream_rx.recv().await {
                                                if writer.write_all(&chunk).await.is_err() {
                                                    break;
                                                }
                                            }
                                            let _ = writer.shutdown().await;
                                        });
                                        let mut buf = [0u8; 8192];
                                        loop {
                                            match reader.read(&mut buf).await {
                                                Ok(0) | Err(_) => break,
                                                Ok(n) => {
                                                    let frame = encode_frame(FRAME_DATA, id, &buf[..n]);
                                                    if out.send(frame).await.is_err() {
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                        let _ = out.send(encode_frame(FRAME_CLOSE, id, &[])).await;
                                        write_task.abort();
                                        let _ = hub;
                                    });
                                }
                                FRAME_DATA => {
                                    if let Some(tx) = streams.get(&id) {
                                        let _ = tx.try_send(payload.to_vec());
                                    }
                                }
                                FRAME_CLOSE => {
                                    streams.remove(&id);
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(ClientWsMessage::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(err)) => return Err(err.to_string()),
                }
            }
        }
    }
    streams.clear();
    writer.abort();
    Ok(())
}

fn local_target(bound: &str) -> String {
    if let Ok(addr) = bound.parse::<SocketAddr>() {
        if addr.ip().is_unspecified() {
            return format!("127.0.0.1:{}", addr.port());
        }
        return addr.to_string();
    }
    "127.0.0.1:8443".to_string()
}

// ---- Relay server ------------------------------------------------------

#[derive(Clone)]
struct RelayState {
    domain: String,
    token: String,
    next_stream: Arc<AtomicU64>,
    tunnels: Arc<tokio::sync::RwLock<HashMap<String, Tunnel>>>,
}

#[derive(Clone)]
struct Tunnel {
    out_tx: mpsc::Sender<Vec<u8>>,
    streams: Arc<tokio::sync::RwLock<HashMap<u32, mpsc::Sender<Vec<u8>>>>>,
}

#[derive(Debug, Deserialize)]
struct TunnelQuery {
    node: String,
    token: String,
}

pub async fn run_relay(
    public_listen: &str,
    control_listen: &str,
    domain: &str,
    token: &str,
) -> Result<(), String> {
    if token.len() < 24 {
        return Err("relay token must be at least 24 characters".to_string());
    }
    let domain = domain.trim().trim_matches('.').to_ascii_lowercase();
    if domain.is_empty() {
        return Err("relay domain is required".to_string());
    }
    let state = RelayState {
        domain,
        token: token.to_string(),
        next_stream: Arc::new(AtomicU64::new(1)),
        tunnels: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
    };
    let control_router = Router::new()
        .route("/tunnel", get(control_ws))
        .route("/health", get(|| async { Json(json!({"status":"ok"})) }))
        .with_state(state.clone());
    let control_addr: SocketAddr = control_listen
        .parse()
        .map_err(|e| format!("invalid control listen address: {e}"))?;
    let control_listener = TcpListener::bind(control_addr)
        .await
        .map_err(|e| format!("bind relay control {control_addr}: {e}"))?;
    tokio::spawn(async move {
        let _ = axum::serve(control_listener, control_router).await;
    });
    let public_addr: SocketAddr = public_listen
        .parse()
        .map_err(|e| format!("invalid public listen address: {e}"))?;
    let public_listener = TcpListener::bind(public_addr)
        .await
        .map_err(|e| format!("bind relay public {public_addr}: {e}"))?;
    loop {
        match public_listener.accept().await {
            Ok((tcp, _peer)) => {
                let state = state.clone();
                tokio::spawn(async move {
                    if let Err(err) = handle_public_conn(tcp, state).await {
                        tracing::debug!("relay public connection closed: {err}");
                    }
                });
            }
            Err(err) => {
                tracing::warn!("relay public accept error: {err}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

async fn control_ws(
    State(state): State<RelayState>,
    Query(q): Query<TunnelQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if q.token != state.token
        || q.node.len() < 3
        || q.node.len() > 96
        || !q
            .node
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    {
        return axum::http::StatusCode::UNAUTHORIZED.into_response();
    }
    ws.on_upgrade(move |socket| handle_control_ws(socket, state, q.node))
}

async fn handle_control_ws(socket: WebSocket, state: RelayState, node: String) {
    let (mut sink, mut stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(2048);
    let streams = Arc::new(tokio::sync::RwLock::new(HashMap::<
        u32,
        mpsc::Sender<Vec<u8>>,
    >::new()));
    state.tunnels.write().await.insert(
        node.clone(),
        Tunnel {
            out_tx: out_tx.clone(),
            streams: Arc::clone(&streams),
        },
    );
    let writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if sink.send(WsMessage::Binary(frame.into())).await.is_err() {
                break;
            }
        }
    });
    while let Some(incoming) = stream.next().await {
        match incoming {
            Ok(WsMessage::Binary(data)) => {
                if let Some((op, id, payload)) = decode_frame(&data) {
                    match op {
                        FRAME_DATA => {
                            let guard = streams.read().await;
                            if let Some(tx) = guard.get(&id) {
                                let _ = tx.try_send(payload.to_vec());
                            }
                        }
                        FRAME_CLOSE => {
                            streams.write().await.remove(&id);
                        }
                        _ => {}
                    }
                }
            }
            Ok(WsMessage::Close(_)) | Err(_) => break,
            Ok(_) => {}
        }
    }
    state.tunnels.write().await.remove(&node);
    streams.write().await.clear();
    writer.abort();
    let _ = out_tx;
}

async fn handle_public_conn(mut tcp: TcpStream, state: RelayState) -> Result<(), String> {
    let sni = peek_sni(&mut tcp)
        .await
        .map_err(|e| format!("read TLS ClientHello: {e}"))?;
    let suffix = format!(".{}", state.domain);
    let node = sni
        .strip_suffix(&suffix)
        .or_else(|| {
            if sni == state.domain {
                Some("default")
            } else {
                None
            }
        })
        .ok_or_else(|| format!("unknown SNI host '{sni}'"))?
        .to_string();
    let tunnel = state
        .tunnels
        .read()
        .await
        .get(&node)
        .cloned()
        .ok_or_else(|| format!("node '{node}' is not connected"))?;
    let stream_id = state.next_stream.fetch_add(1, Ordering::Relaxed) as u32;
    let (client_tx, mut client_rx) = mpsc::channel::<Vec<u8>>(512);
    tunnel.streams.write().await.insert(stream_id, client_tx);
    if tunnel
        .out_tx
        .send(encode_frame(FRAME_OPEN, stream_id, &[]))
        .await
        .is_err()
    {
        return Err("tunnel closed".to_string());
    }
    let (mut reader, mut writer) = tcp.into_split();
    let out_tx = tunnel.out_tx.clone();
    let writer_task = tokio::spawn(async move {
        while let Some(chunk) = client_rx.recv().await {
            if writer.write_all(&chunk).await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out_tx
                    .send(encode_frame(FRAME_DATA, stream_id, &buf[..n]))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
    }
    let _ = out_tx.send(encode_frame(FRAME_CLOSE, stream_id, &[])).await;
    tunnel.streams.write().await.remove(&stream_id);
    writer_task.abort();
    Ok(())
}

async fn peek_sni(tcp: &mut TcpStream) -> Result<String, String> {
    // The TLS ClientHello is sent immediately by the client; peek without
    // consuming so the raw TLS bytes can then be forwarded unchanged.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut buf = vec![0u8; 4096];
    loop {
        if tokio::time::Instant::now() > deadline {
            return Err("timed out waiting for ClientHello".to_string());
        }
        let n = tcp
            .peek(&mut buf)
            .await
            .map_err(|e| format!("peek failed: {e}"))?;
        if n >= 5 {
            let record_len = u16::from_be_bytes([buf[3], buf[4]]) as usize;
            if n >= 5 + record_len.min(4096 - 5) || n >= 4096 {
                if let Some(sni) = parse_sni(&buf[..n]) {
                    return Ok(sni.to_ascii_lowercase());
                }
                if n >= 5 + record_len.min(4096 - 5) {
                    return Err("SNI missing from ClientHello".to_string());
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn parse_sni(data: &[u8]) -> Option<String> {
    if data.len() < 5 || data[0] != 0x16 {
        return None;
    }
    let mut pos = 5;
    if data.get(pos)? != &0x01 {
        return None;
    }
    pos += 4; // type + 3-byte length
    pos += 2 + 32; // version + random
    let session_len = *data.get(pos)? as usize;
    pos += 1 + session_len;
    if pos + 2 > data.len() {
        return None;
    }
    let cipher_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
    pos += 2 + cipher_len;
    if pos + 1 > data.len() {
        return None;
    }
    let comp_len = data[pos] as usize;
    pos += 1 + comp_len;
    if pos + 2 > data.len() {
        return None;
    }
    let ext_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
    pos += 2;
    let end = (pos + ext_len).min(data.len());
    while pos + 4 <= end {
        let ext_type = u16::from_be_bytes([data[pos], data[pos + 1]]);
        let ext_size = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
        pos += 4;
        if pos + ext_size > end {
            break;
        }
        if ext_type == 0x0000 && ext_size >= 5 {
            let mut p = pos + 2; // skip list length
            let name_type = data[p];
            p += 1;
            if name_type == 0 {
                let name_len = u16::from_be_bytes([data[p], data[p + 1]]) as usize;
                p += 2;
                if p + name_len <= pos + ext_size {
                    return String::from_utf8(data[p..p + name_len].to_vec()).ok();
                }
            }
        }
        pos += ext_size;
    }
    None
}

// Keep imports used in tests/feature combinations explicit.
#[allow(dead_code)]
fn _broadcast_marker(_: broadcast::Sender<u8>) {}
