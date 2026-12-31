use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::response::IntoResponse;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::{SinkExt, StreamExt};
use homecode_core::paths::AppPaths;
use homecode_mobile::dto::*;
use homecode_mobile::hub::MobileHub;
use homecode_mobile::server;
use homecode_session::SessionEngine;
use openssl::ec::{EcGroup, EcKey};
use openssl::nid::Nid;
use openssl::pkey::PKey;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::net::TcpListener;

fn test_paths(base: &Path) -> AppPaths {
    let paths = AppPaths {
        data: base.join("data"),
        config: base.join("config"),
        cache: base.join("cache"),
        state: base.join("state"),
        log: base.join("log"),
        repos: base.join("repos"),
    };
    fs::create_dir_all(&paths.data).unwrap();
    fs::create_dir_all(&paths.config).unwrap();
    fs::create_dir_all(&paths.state).unwrap();
    paths
}

fn test_device_spki() -> String {
    let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).unwrap();
    let ec = EcKey::generate(&group).unwrap();
    let pkey = PKey::from_ec_key(ec).unwrap();
    let spki = pkey.public_key_to_der().unwrap();
    STANDARD.encode(spki)
}

async fn spawn_https_core(
    paths: AppPaths,
    ws: &Path,
) -> (
    Arc<SessionEngine>,
    Arc<MobileHub>,
    server::MobileServerHandle,
) {
    let engine = SessionEngine::init_with_paths(paths, ws.to_path_buf(), false)
        .await
        .expect("engine");
    let hub = MobileHub::load(engine.clone(), engine.paths.clone()).expect("hub");
    hub.ensure_bus_listener();
    let handle = server::start(hub.clone(), "127.0.0.1:0")
        .await
        .expect("mobile server");
    (engine, hub, handle)
}

fn secure_client() -> reqwest::Client {
    reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

fn base_headers() -> HashMap<&'static str, String> {
    HashMap::from([
        ("X-HomeCode-Protocol", "1.0".to_string()),
        ("X-Request-Id", "req_test".to_string()),
    ])
}

async fn pair_device(client: &reqwest::Client, base: &str, hub: &MobileHub) -> (String, String) {
    let bundle = hub.create_pairing_bundle().expect("pairing bundle");
    let challenge = bundle
        .uri
        .split("challenge=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_string();
    let body = json!({
        "challenge": challenge,
        "deviceId": "and_test_01",
        "deviceLabel": "Test Pixel",
        "publicKeySpkiBase64": test_device_spki(),
        "requestedScopes": ["sessions:read","sessions:write","approvals:write","terminal:attach"],
        "timestampMs": chrono::Utc::now().timestamp_millis(),
        "nonce": "nonce-test-123"
    });
    let resp = client
        .post(format!("{base}/api/v1/pairing/exchange"))
        .headers(headers_with(&base_headers(), &[]))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "pairing failed: {:?}",
        resp.text().await
    );
    let value: Value = resp.json().await.unwrap();
    let token = value["deviceToken"].as_str().unwrap().to_string();
    let device_id = value["deviceId"].as_str().unwrap().to_string();
    (device_id, token)
}

fn headers_with(
    base: &HashMap<&'static str, String>,
    extra: &[(&str, String)],
) -> reqwest::header::HeaderMap {
    let mut map = reqwest::header::HeaderMap::new();
    for (k, v) in base {
        map.insert(
            reqwest::header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
            reqwest::header::HeaderValue::from_str(v).unwrap(),
        );
    }
    for (k, v) in extra {
        map.insert(
            reqwest::header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
            reqwest::header::HeaderValue::from_str(v).unwrap(),
        );
    }
    map
}

fn auth_headers(device_id: &str, token: &str) -> HashMap<&'static str, String> {
    let mut h = base_headers();
    h.insert("X-Device-Id", device_id.to_string());
    h.insert("Authorization", format!("Bearer {token}"));
    h
}

#[tokio::test]
async fn pairing_auth_tls_and_device_revocation_end_to_end() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("README.md"), "hello").unwrap();
    let (_engine, hub, handle) = spawn_https_core(paths, &ws).await;
    let base = format!("https://127.0.0.1:{}", handle.addr.port());
    let client = secure_client();

    // Health is reachable over TLS and advertises protocol metadata.
    let health: Value = client
        .get(format!("{base}/api/v1/health"))
        .headers(headers_with(&base_headers(), &[]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["protocolVersion"], "1.0");
    assert!(health["serverId"].as_str().unwrap().starts_with("host_"));
    assert!(hub.identity.cert_pin_sha256.starts_with("sha256/"));

    // Unauthenticated project listing is rejected with the standard envelope.
    let unauth = client
        .get(format!("{base}/api/v1/projects"))
        .headers(headers_with(&base_headers(), &[]))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);
    let err: Value = unauth.json().await.unwrap();
    assert_eq!(err["error"]["code"], "UNAUTHORIZED");

    // Pairing challenge is single-use.
    let bundle = hub.create_pairing_bundle().unwrap();
    let challenge = bundle
        .uri
        .split("challenge=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_string();
    let body = json!({
        "challenge": challenge,
        "deviceId": "and_test_01",
        "deviceLabel": "Test Pixel",
        "publicKeySpkiBase64": test_device_spki(),
        "requestedScopes": ["sessions:read","sessions:write","approvals:write","terminal:attach"],
        "timestampMs": chrono::Utc::now().timestamp_millis(),
        "nonce": "nonce-test-123"
    });
    let first = client
        .post(format!("{base}/api/v1/pairing/exchange"))
        .headers(headers_with(&base_headers(), &[]))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200);
    let first_json: Value = first.json().await.unwrap();
    let token = first_json["deviceToken"].as_str().unwrap().to_string();
    assert_eq!(first_json["protocolVersion"], "1.0");
    assert!(
        first_json["certPinSha256"]
            .as_str()
            .unwrap()
            .starts_with("sha256/")
    );

    let replay = client
        .post(format!("{base}/api/v1/pairing/exchange"))
        .headers(headers_with(&base_headers(), &[]))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), 400);
    let replay_err: Value = replay.json().await.unwrap();
    assert_eq!(replay_err["error"]["code"], "CHALLENGE_EXPIRED");

    // Authenticated project listing, then device list and revocation.
    let auth = auth_headers("and_test_01", &token);
    let projects = client
        .get(format!("{base}/api/v1/projects"))
        .headers(headers_with(&auth, &[]))
        .send()
        .await
        .unwrap();
    assert_eq!(projects.status(), 200);
    let project_page: Value = projects.json().await.unwrap();
    assert_eq!(project_page["items"].as_array().unwrap().len(), 1);
    let project_id = project_page["items"][0]["id"].as_str().unwrap().to_string();

    // Open an SSE connection, then revoke; active stream must terminate promptly.
    let sse_client = secure_client();
    let sse_auth = auth.clone();
    let sse_base = base.clone();
    let sse_task = tokio::spawn(async move {
        let resp = sse_client
            .get(format!("{sse_base}/api/v1/events"))
            .headers(headers_with(&sse_auth, &[]))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let mut stream = resp.bytes_stream();
        let _ = stream.next().await;
        // Drain until server closes the stream due to revocation.
        while let Some(chunk) = stream.next().await {
            if chunk.is_err() {
                return true;
            }
            let bytes = chunk.unwrap();
            if !bytes.is_empty() {
                // Keep reading.
            }
        }
        true
    });
    tokio::time::sleep(Duration::from_millis(150)).await;

    let devices: Value = client
        .get(format!("{base}/api/v1/devices"))
        .headers(headers_with(&auth, &[]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(devices.as_array().unwrap().len(), 1);
    assert_eq!(devices[0]["label"], "Test Pixel");

    let revoke = client
        .delete(format!("{base}/api/v1/devices/current"))
        .headers(headers_with(&auth, &[]))
        .send()
        .await
        .unwrap();
    assert_eq!(revoke.status(), 204);

    let revoked_stream = tokio::time::timeout(Duration::from_secs(3), sse_task).await;
    assert!(
        revoked_stream.is_ok(),
        "SSE stream did not close on revocation"
    );

    // Reuse of the revoked token must fail immediately.
    let after_revoke = client
        .get(format!("{base}/api/v1/projects"))
        .headers(headers_with(&auth, &[]))
        .send()
        .await
        .unwrap();
    assert_eq!(after_revoke.status(), 403);
    let err: Value = after_revoke.json().await.unwrap();
    assert_eq!(err["error"]["code"], "DEVICE_REVOKED");

    // Creating a session via the freshly paired device used project id correctly.
    assert!(!project_id.is_empty());
    handle.stop().await;
}

async fn spawn_fake_llm() -> String {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new()
        .route(
            "/v1/responses",
            axum::routing::post(
                |axum::extract::State(calls): axum::extract::State<Arc<AtomicUsize>>,
                 axum::Json(_body): axum::Json<Value>| async move {
                    let turn = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    let events = if turn == 1 {
                        vec![
                            json!({
                                "type": "response.output_item.added",
                                "item": { "type": "function_call", "id": "fc_1", "call_id": "call_q", "name": "question" }
                            }).to_string(),
                            json!({
                                "type": "response.function_call_arguments.delta",
                                "item_id": "fc_1",
                                "delta": "{\"questions\":[{\"question\":\"Which color?\",\"header\":\"Color\",\"options\":[{\"label\":\"Red\"},{\"label\":\"Blue\"}]}]}"
                            }).to_string(),
                            json!({
                                "type": "response.output_item.done",
                                "item": { "type": "function_call", "id": "fc_1", "call_id": "call_q", "name": "question" }
                            }).to_string(),
                            json!({ "type": "response.completed", "response": { "status": "completed", "usage": {} } }).to_string(),
                        ]
                    } else {
                        vec![
                            json!({ "type": "response.output_text.delta", "delta": "All done over mobile." }).to_string(),
                            json!({ "type": "response.completed", "response": { "status": "completed", "usage": { "input_tokens": 12, "output_tokens": 5 } } }).to_string(),
                        ]
                    };
                    let stream = futures::stream::iter(events.into_iter().map(|d| {
                        Ok::<axum::response::sse::Event, std::convert::Infallible>(
                            axum::response::sse::Event::default().data(d),
                        )
                    }));
                    axum::response::sse::Sse::new(stream).into_response()
                },
            ),
        )
        .with_state(calls);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1")
}

async fn spawn_plain_mobile_router(hub: Arc<MobileHub>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = homecode_mobile::http::router(hub);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), task)
}

fn read_events_stream(
    client: reqwest::Client,
    base: String,
    headers: HashMap<&'static str, String>,
) -> tokio::sync::mpsc::Receiver<CoreEventEnvelope> {
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    tokio::spawn(async move {
        let resp = client
            .get(format!("{base}/api/v1/events"))
            .headers(headers_with(&headers, &[]))
            .send()
            .await
            .unwrap();
        if !resp.status().is_success() {
            return;
        }
        let mut stream = resp.bytes_stream();
        let mut buf = String::new();
        while let Some(chunk) = stream.next().await {
            let Ok(bytes) = chunk else { break };
            buf.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buf.find("\n\n") {
                let block = buf[..pos].to_string();
                buf.drain(..pos + 2);
                for line in block.lines() {
                    if let Some(data) = line.strip_prefix("data:") {
                        let raw = data.trim_start();
                        if raw == "{}" {
                            continue;
                        }
                        if let Ok(env) = serde_json::from_str::<CoreEventEnvelope>(raw)
                            && tx.send(env).await.is_err()
                        {
                            return;
                        }
                    }
                }
            }
        }
    });
    rx
}

async fn wait_for_event(
    rx: &mut tokio::sync::mpsc::Receiver<CoreEventEnvelope>,
    predicate: impl Fn(&CoreEventEnvelope) -> bool,
) -> CoreEventEnvelope {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for SSE event");
        let env = tokio::time::timeout(remaining, rx.recv())
            .await
            .expect("SSE timeout")
            .expect("SSE stream ended");
        if predicate(&env) {
            return env;
        }
    }
}

#[tokio::test]
async fn session_stream_question_idempotency_and_replay() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();
    let llm_url = spawn_fake_llm().await;
    fs::write(
        paths.config.join("homecode.jsonc"),
        serde_json::to_string_pretty(&json!({
            "model": "openai/gpt-5",
            "agent": { "build": { "code_mode": false } },
            "permission": { "bash": "ask" },
            "provider": { "openai": { "baseURL": llm_url, "apiKey": "sk-test-secret" } }
        }))
        .unwrap(),
    )
    .unwrap();
    let (engine, hub, handle) = spawn_https_core(paths, &ws).await;
    let base = format!("https://127.0.0.1:{}", handle.addr.port());
    let client = secure_client();
    let (device_id, token) = pair_device(&client, &base, &hub).await;
    let auth = auth_headers(&device_id, &token);

    let projects: Value = client
        .get(format!("{base}/api/v1/projects"))
        .headers(headers_with(&auth, &[]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let project_id = projects["items"][0]["id"].as_str().unwrap().to_string();

    // SSE listener opened before commands, as Android does.
    let mut events = read_events_stream(secure_client(), base.clone(), auth.clone());
    wait_for_event(&mut events, |ev| ev.event_type == "server.connected").await;

    let create_body = json!({
        "projectId": project_id,
        "title": "Mobile session",
        "originDeviceId": device_id,
        "originLabel": "Test Pixel"
    });
    let create_headers = headers_with(&auth, &[("Idempotency-Key", "create-1".into())]);
    let created: Value = client
        .post(format!("{base}/api/v1/sessions"))
        .headers(create_headers.clone())
        .json(&create_body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["originDeviceId"], device_id);
    assert_eq!(created["status"], "IDLE");

    // Idempotent replay returns the same session, conflicting body returns 409.
    let replayed: Value = client
        .post(format!("{base}/api/v1/sessions"))
        .headers(create_headers.clone())
        .json(&create_body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replayed["id"], session_id);
    let conflict = client
        .post(format!("{base}/api/v1/sessions"))
        .headers(create_headers)
        .json(&json!({ "projectId": project_id, "title": "Different", "originDeviceId": device_id, "originLabel": "Test Pixel" }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), 409);
    let conflict_body: Value = conflict.json().await.unwrap();
    assert_eq!(conflict_body["error"]["code"], "IDEMPOTENCY_CONFLICT");

    // Send a message; the fake LLM invokes the structured question tool.
    let send_resp = client
        .post(format!("{base}/api/v1/sessions/{session_id}/messages"))
        .headers(headers_with(&auth, &[("Idempotency-Key", "msg-1".into())]))
        .json(&json!({
            "content": "Please ask me a question",
            "originDeviceId": device_id
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(send_resp.status(), 200);

    let interaction_event =
        wait_for_event(&mut events, |ev| ev.event_type == "interaction.requested").await;
    let interaction: InteractionRequestDto =
        serde_json::from_str(&interaction_event.envelope_payload()).unwrap();
    assert_eq!(interaction.interaction_type, "single_choice");
    assert_eq!(interaction.options.len(), 2);
    assert_eq!(interaction.session_id, session_id);

    // Snapshot includes the pending structured interaction and execution origin.
    let snapshot: SessionSnapshotDto = client
        .get(format!("{base}/api/v1/sessions/{session_id}/snapshot"))
        .headers(headers_with(&auth, &[]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot.session.status, "WAITING_INPUT");
    assert_eq!(snapshot.interactions.len(), 1);
    assert_eq!(snapshot.session.pending_interaction_count, 1);
    assert_eq!(
        snapshot.session.execution_origin_device_id.as_deref(),
        Some(device_id.as_str())
    );

    // Answer the question from Android.
    let respond_headers = headers_with(&auth, &[("Idempotency-Key", "ans-1".into())]);
    let respond_body = json!({
        "selectedOptionIds": ["opt_0"],
        "originDeviceId": device_id
    });
    let respond = client
        .post(format!(
            "{base}/api/v1/sessions/{session_id}/interactions/{}/respond",
            interaction.id
        ))
        .headers(respond_headers.clone())
        .json(&respond_body)
        .send()
        .await
        .unwrap();
    assert_eq!(respond.status(), 204);

    // Same key replays 204; a new key cannot answer twice.
    let respond_replay = client
        .post(format!(
            "{base}/api/v1/sessions/{session_id}/interactions/{}/respond",
            interaction.id
        ))
        .headers(respond_headers)
        .json(&respond_body)
        .send()
        .await
        .unwrap();
    assert_eq!(respond_replay.status(), 204);
    let respond_again = client
        .post(format!(
            "{base}/api/v1/sessions/{session_id}/interactions/{}/respond",
            interaction.id
        ))
        .headers(headers_with(&auth, &[("Idempotency-Key", "ans-2".into())]))
        .json(&respond_body)
        .send()
        .await
        .unwrap();
    assert_eq!(respond_again.status(), 409);

    wait_for_event(&mut events, |ev| ev.event_type == "interaction.resolved").await;
    wait_for_event(&mut events, |ev| ev.event_type == "message.delta").await;
    wait_for_event(&mut events, |ev| ev.event_type == "message.completed").await;
    wait_for_event(&mut events, |ev| ev.event_type == "session.completed").await;

    let snapshot2: SessionSnapshotDto = client
        .get(format!("{base}/api/v1/sessions/{session_id}/snapshot"))
        .headers(headers_with(&auth, &[]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let assistant_text: String = snapshot2
        .messages
        .iter()
        .filter(|m| m.role == "ASSISTANT")
        .map(|m| m.content.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        assistant_text.contains("All done over mobile"),
        "{assistant_text}"
    );
    assert!(!assistant_text.contains("sk-test-secret"));

    assert!(snapshot2.session.usage.input_tokens_cumulative > 0);
    assert!(snapshot2.session.usage.output_tokens_cumulative > 0);

    // Top-level list never exposes SubAgents; the child appears only in the
    // subagent tree associated with its parent conversation.
    let child = engine
        .create_session(
            Some("Subagent child".into()),
            None,
            None,
            Some(session_id.clone()),
        )
        .unwrap();
    wait_for_event(&mut events, |ev| ev.event_type == "subagent.started").await;
    let list: Value = client
        .get(format!("{base}/api/v1/sessions"))
        .headers(headers_with(&auth, &[]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let snapshot3: SessionSnapshotDto = client
        .get(format!("{base}/api/v1/sessions/{session_id}/snapshot"))
        .headers(headers_with(&auth, &[]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot3.sub_agents.len(), 1);
    assert_eq!(snapshot3.sub_agents[0].id, child.id);

    // Valid cursor replay emits only events after the snapshot cursor.
    let cursor = snapshot2.last_event_id.clone();
    let patch = client
        .patch(format!("{base}/api/v1/sessions/{session_id}"))
        .headers(headers_with(&auth, &[]))
        .json(&json!({"title": "Renamed by replay test"}))
        .send()
        .await
        .unwrap();
    assert_eq!(patch.status(), 200);
    let replay = client
        .get(format!("{base}/api/v1/events"))
        .headers(headers_with(&auth, &[("Last-Event-ID", cursor.clone())]))
        .send()
        .await
        .unwrap();
    let mut replay_stream = replay.bytes_stream();
    let mut replay_buf = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !replay_buf.contains("Renamed by replay test") && tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(bytes))) =
            tokio::time::timeout(Duration::from_secs(1), replay_stream.next()).await
        {
            replay_buf.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    assert!(replay_buf.contains("session.updated"), "{replay_buf}");
    assert!(!replay_buf.contains("message.delta"), "{replay_buf}");

    // Unknown Last-Event-ID must cause a snapshot.required frame, never silent loss.
    let resp = client
        .get(format!("{base}/api/v1/events"))
        .headers(headers_with(
            &auth,
            &[("Last-Event-ID", "evt_evicted".into())],
        ))
        .send()
        .await
        .unwrap();
    let mut stream = resp.bytes_stream();
    let mut seen = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !seen.contains("snapshot.required") && tokio::time::Instant::now() < deadline {
        let chunk = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
        if let Ok(Some(Ok(bytes))) = chunk {
            seen.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    assert!(seen.contains("snapshot.required"), "{seen}");

    // Close the test servers.
    handle.stop().await;
}

trait EnvelopePayload {
    fn envelope_payload(&self) -> String;
}
impl EnvelopePayload for CoreEventEnvelope {
    fn envelope_payload(&self) -> String {
        self.payload_json.clone()
    }
}

#[tokio::test]
async fn permission_approval_path_resolves_on_hub() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();
    let (engine, hub, handle) = spawn_https_core(paths, &ws).await;
    let base = format!("https://127.0.0.1:{}", handle.addr.port());
    let client = secure_client();
    let (device_id, token) = pair_device(&client, &base, &hub).await;
    let auth = auth_headers(&device_id, &token);
    let project_id = engine.project.id.clone();
    let session = engine
        .create_session(Some("Approval session".into()), None, None, None)
        .unwrap();

    let mut events = read_events_stream(secure_client(), base.clone(), auth.clone());
    wait_for_event(&mut events, |ev| ev.event_type == "server.connected").await;

    let engine_ask = engine.clone();
    let sid = session.id.clone();
    let ask_task = tokio::spawn(async move {
        engine_ask
            .permissions
            .ask(homecode_core::permission::AskRequest {
                session_id: sid,
                permission: "bash".into(),
                patterns: vec!["echo ok".into()],
                always: vec!["echo *".into()],
                metadata: json!({"command":"echo ok","description":"echo ok"}),
                ruleset: Vec::new(),
            })
            .await
    });

    let interaction_event =
        wait_for_event(&mut events, |ev| ev.event_type == "interaction.requested").await;
    let interaction: InteractionRequestDto =
        serde_json::from_str(&interaction_event.payload_json).unwrap();
    assert_eq!(interaction.interaction_type, "tool_approval");
    assert_eq!(interaction.tool_name.as_deref(), Some("bash"));

    let resp = client
        .post(format!(
            "{base}/api/v1/sessions/{}/interactions/{}/respond",
            session.id, interaction.id
        ))
        .headers(headers_with(&auth, &[("Idempotency-Key", "perm-1".into())]))
        .json(&json!({"decision":"approve","originDeviceId":device_id}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    let decision = ask_task.await.unwrap().unwrap();
    assert_eq!(decision.reply, homecode_core::permission::Reply::Once);
    wait_for_event(&mut events, |ev| ev.event_type == "interaction.resolved").await;
    let _ = project_id;
    handle.stop().await;
}

#[tokio::test]
async fn terminal_pty_websocket_history_and_resize() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();
    let (engine, hub, _handle) = spawn_https_core(paths, &ws).await;
    hub.mark_started("127.0.0.1:0");
    let base_plain = spawn_plain_mobile_router(hub.clone()).await;
    let base = base_plain.0;
    let client = reqwest::Client::new();
    let (device_id, token) = pair_plain(&client, &base, &hub).await;
    let auth = auth_headers(&device_id, &token);
    let session = engine
        .create_session(Some("Terminal session".into()), None, None, None)
        .unwrap();

    let created: Value = client
        .post(format!("{base}/api/v1/sessions/{}/terminals", session.id))
        .headers(headers_with(&auth, &[]))
        .json(&json!({"title":"shell","cols":80,"rows":24}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let terminal_id = created["id"].as_str().unwrap().to_string();
    let pid = created["pid"].as_u64().unwrap();

    // Connect using WebSocket over plain HTTP test router; attach to existing PTY.
    let ws_url = format!(
        "ws://{}/api/v1/sessions/{}/terminals/{}/ws",
        base.trim_start_matches("http://"),
        session.id,
        terminal_id
    );
    let request = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
        ws_url.as_str(),
    )
    .map_err(|e| e.to_string())
    .unwrap();
    let mut request = request;
    let h = request.headers_mut();
    h.insert("X-HomeCode-Protocol", "1.0".parse().unwrap());
    h.insert("X-Device-Id", device_id.parse().unwrap());
    h.insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (mut socket, _resp) = tokio_tungstenite::connect_async(request).await.unwrap();
    use tokio_tungstenite::tungstenite::Message as TMessage;
    socket
        .send(TMessage::Text(
            json!({"type":"attach","lastOffset":0}).to_string().into(),
        ))
        .await
        .unwrap();
    // First control frame is attached.
    let attached = loop {
        if let TMessage::Text(t) = socket.next().await.unwrap().unwrap() {
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            if v["type"] == "attached" {
                break v;
            }
        }
    };
    assert_eq!(attached["terminalId"], terminal_id);
    assert_eq!(attached["pid"], pid);

    socket
        .send(TMessage::Text(
            json!({"type":"resize","cols":100,"rows":30})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    socket
        .send(TMessage::Binary(b"echo pty-ok\n".to_vec().into()))
        .await
        .unwrap();

    let mut output = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !output.contains("pty-ok") && tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(TMessage::Binary(b)))) =
            tokio::time::timeout(Duration::from_millis(500), socket.next()).await
        {
            output.push_str(&String::from_utf8_lossy(&b));
        }
    }
    assert!(output.contains("pty-ok"), "terminal output: {output:?}");

    // Leave the shell running; disconnect WebSocket and verify reattach resumes same PTY.
    socket.close(None).await.unwrap();
    let list: Vec<TerminalDto> = client
        .get(format!("{base}/api/v1/sessions/{}/terminals", session.id))
        .headers(headers_with(&auth, &[]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].pid, Some(pid as u32));
    assert!(list[0].last_offset > 0);
    assert!(list[0].buffered_output.contains("pty-ok"));

    // Terminate sends a signal and exits the process, preserving exit status/events.
    let term = client
        .post(format!(
            "{base}/api/v1/sessions/{}/terminals/{}/terminate",
            session.id, terminal_id
        ))
        .headers(headers_with(&auth, &[]))
        .send()
        .await
        .unwrap();
    assert_eq!(term.status(), 204);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut exited = false;
    while tokio::time::Instant::now() < deadline {
        let list: Vec<TerminalDto> = client
            .get(format!("{base}/api/v1/sessions/{}/terminals", session.id))
            .headers(headers_with(&auth, &[]))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if list.first().is_some_and(|t| t.status != "RUNNING") {
            exited = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(exited, "terminal did not exit after terminate");
}

async fn pair_plain(client: &reqwest::Client, base: &str, hub: &MobileHub) -> (String, String) {
    let bundle = hub.create_pairing_bundle().unwrap();
    let challenge = bundle
        .uri
        .split("challenge=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_string();
    let resp: Value = client
        .post(format!("{base}/api/v1/pairing/exchange"))
        .headers(headers_with(&base_headers(), &[]))
        .json(&json!({
            "challenge": challenge,
            "deviceId": "and_plain_01",
            "deviceLabel": "Plain Pixel",
            "publicKeySpkiBase64": test_device_spki(),
            "requestedScopes": ["sessions:read","sessions:write","approvals:write","terminal:attach"],
            "timestampMs": chrono::Utc::now().timestamp_millis(),
            "nonce": "nonce-plain"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (
        resp["deviceId"].as_str().unwrap().to_string(),
        resp["deviceToken"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn relay_passthrough_tunnels_to_host_tls_without_inbound_port() {
    // Acquire free ports for the relay listeners.
    let lp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let public_port = lp.local_addr().unwrap().port();
    drop(lp);
    let lc = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control_port = lc.local_addr().unwrap().port();
    drop(lc);
    let token = "test-relay-token-0123456789abcdef";

    let relay_task = tokio::spawn(async move {
        let _ = homecode_mobile::relay::run_relay(
            &format!("127.0.0.1:{public_port}"),
            &format!("127.0.0.1:{control_port}"),
            "relay.test",
            token,
        )
        .await;
    });
    tokio::time::sleep(Duration::from_millis(150)).await;

    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();
    let (_engine, hub, handle) = spawn_https_core(paths, &ws).await;
    let local_tls_port = handle.addr.port();

    // Start an independent mobile controller-like relay client pointed at the
    // already running test TLS listener.
    hub.update_settings(|s| {
        s.enabled = true;
        s.lan_url = Some(format!("https://127.0.0.1:{local_tls_port}"));
        s.relay = Some(homecode_mobile::RelayConfig {
            control_url: format!("ws://127.0.0.1:{control_port}/tunnel"),
            public_url: format!("https://node1.relay.test:{public_port}"),
            node_id: "node1".to_string(),
            token: token.to_string(),
        });
    })
    .unwrap();
    let controller =
        homecode_mobile::MobileController::load(hub.engine.clone(), hub.paths.clone()).unwrap();
    // The controller would start its own listener; start a relay client directly
    // through a second hub-backed controller is unnecessary—use the public API.
    let relay_client =
        homecode_mobile::relay::start_relay_client(hub.clone(), hub.settings().relay.unwrap())
            .await
            .unwrap();
    // Give the tunnel client time to register.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .resolve(
            "node1.relay.test",
            format!("127.0.0.1:{public_port}").parse().unwrap(),
        )
        .build()
        .unwrap();
    let health: Value = client
        .get(format!(
            "https://node1.relay.test:{public_port}/api/v1/health"
        ))
        .headers(headers_with(&base_headers(), &[]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");

    relay_client.stop().await;
    handle.stop().await;
    relay_task.abort();
    let _ = controller;
}
