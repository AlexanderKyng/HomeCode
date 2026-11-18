use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::post;
use axum::{Json, Router};
use futures::stream;
use homecode_core::paths::AppPaths;
use homecode_server::{acp, http};
use homecode_session::SessionEngine;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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
    let _ = fs::create_dir_all(&paths.data);
    let _ = fs::create_dir_all(&paths.config);
    paths
}

async fn spawn_fake_llm() -> String {
    let calls = Arc::new(Mutex::new(0usize));
    let app = Router::new()
        .route(
            "/v1/responses",
            post(|State(cnt): State<Arc<Mutex<usize>>>, Json(_body): Json<Value>| async move {
                let turn = {
                    let mut g = cnt.lock().unwrap();
                    *g += 1;
                    *g
                };
                let events = if turn == 1 {
                    vec![
                        json!({
                            "type": "response.output_item.added",
                            "item": { "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "bash" }
                        }).to_string(),
                        json!({
                            "type": "response.function_call_arguments.delta",
                            "item_id": "fc_1",
                            "delta": "{\"command\":\"echo acp-ok\",\"description\":\"Run echo\"}"
                        }).to_string(),
                        json!({
                            "type": "response.output_item.done",
                            "item": { "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "bash" }
                        }).to_string(),
                        json!({ "type": "response.completed", "response": { "status": "completed", "usage": {} } }).to_string(),
                    ]
                } else {
                    vec![
                        json!({ "type": "response.output_text.delta", "delta": "All done over server/ACP." }).to_string(),
                        json!({ "type": "response.completed", "response": { "status": "completed", "usage": { "input_tokens": 10, "output_tokens": 5 } } }).to_string(),
                    ]
                };
                let s = stream::iter(
                    events
                        .into_iter()
                        .map(|d| Ok::<Event, std::convert::Infallible>(Event::default().data(d))),
                );
                Sse::new(s)
                    .keep_alive(KeepAlive::default())
                    .into_response()
            }),
        )
        .with_state(calls);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1")
}

#[tokio::test]
async fn http_sse_session_and_permission_roundtrip() {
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
            "provider": { "openai": { "baseURL": llm_url, "apiKey": "sk-test" } }
        }))
        .unwrap(),
    )
    .unwrap();

    let engine = SessionEngine::init_with_paths(paths, ws, false)
        .await
        .expect("init");
    let app = http::build_router(engine);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Health & session creation
    let health: Value = client
        .get(format!("{base}/global/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["healthy"], json!(true));

    let created: Value = client
        .post(format!("{base}/session"))
        .json(&json!({ "title": "HTTP integration" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = created["id"].as_str().unwrap().to_string();

    // 2. Open SSE stream and subscribe before triggering prompt
    let mut sse_resp = client.get(format!("{base}/event")).send().await.unwrap();

    // 3. Trigger async prompt
    let resp = client
        .post(format!("{base}/session/{sid}/prompt_async"))
        .json(&json!({ "text": "Run echo" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 204);

    // 4. Consume SSE stream: approve permission.asked via POST /permission/{id}/reply until session.idle
    let mut saw_delta = false;
    let mut saw_idle = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut buf = String::new();
    while tokio::time::Instant::now() < deadline && !saw_idle {
        let chunk = tokio::time::timeout(std::time::Duration::from_secs(3), sse_resp.chunk())
            .await
            .unwrap()
            .unwrap();
        let Some(bytes) = chunk else { break };
        buf.push_str(&String::from_utf8_lossy(&bytes));
        while let Some(pos) = buf.find("\n\n") {
            let block = buf[..pos].to_string();
            buf.drain(..pos + 2);
            for line in block.lines() {
                if let Some(json_str) = line.strip_prefix("data:").map(str::trim)
                    && let Ok(ev) = serde_json::from_str::<Value>(json_str)
                {
                    match ev["type"].as_str() {
                        Some("permission.asked") => {
                            let pid = ev["properties"]["id"].as_str().unwrap();
                            let reply_status = client
                                .post(format!("{base}/permission/{pid}/reply"))
                                .json(&json!({ "reply": "once" }))
                                .send()
                                .await
                                .unwrap()
                                .status();
                            assert!(reply_status.is_success());
                        }
                        Some("message.part.delta") => {
                            saw_delta = true;
                        }
                        Some("session.idle") => {
                            saw_idle = true;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    assert!(saw_delta, "expected streamed message.part.delta over SSE");
    assert!(saw_idle, "expected session.idle completion over SSE");

    // 5. Verify DELETE /session/{id}
    let del_status = client
        .delete(format!("{base}/session/{sid}"))
        .send()
        .await
        .unwrap()
        .status();
    assert!(del_status.is_success());
}

#[tokio::test]
async fn acp_ndjson_load_streaming_and_permission_roundtrip() {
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
            "provider": { "openai": { "baseURL": llm_url, "apiKey": "sk-test" } }
        }))
        .unwrap(),
    )
    .unwrap();

    let engine = SessionEngine::init_with_paths(paths, ws, false)
        .await
        .expect("init");

    let (client_in, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);

    let server_handle = tokio::spawn(async move {
        let _ = acp::run_ndjson(engine, BufReader::new(server_in), server_out).await;
    });

    let mut writer = client_in;
    let mut reader = BufReader::new(client_out);

    async fn send(w: &mut tokio::io::DuplexStream, msg: Value) {
        let s = format!("{msg}\n");
        w.write_all(s.as_bytes()).await.unwrap();
        w.flush().await.unwrap();
    }

    // 1. initialize
    send(
        &mut writer,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
    )
    .await;
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let init_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(init_resp["id"], 1);
    assert_eq!(
        init_resp["result"]["agentCapabilities"]["loadSession"],
        true
    );

    // 2. session/new
    line.clear();
    send(
        &mut writer,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {} }),
    )
    .await;
    reader.read_line(&mut line).await.unwrap();
    let new_resp: Value = serde_json::from_str(&line).unwrap();
    let sid = new_resp["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    // 3. session/load (previously returned -32000!)
    line.clear();
    send(&mut writer, json!({ "jsonrpc": "2.0", "id": 3, "method": "session/load", "params": { "sessionId": sid } })).await;
    reader.read_line(&mut line).await.unwrap();
    let load_resp: Value = serde_json::from_str(&line).unwrap();
    assert!(
        load_resp.get("error").is_none(),
        "session/load must succeed: {load_resp}"
    );

    // 4. session/prompt -> expect streaming session/update AND session/request_permission!
    send(
        &mut writer,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/prompt",
            "params": {
                "sessionId": sid,
                "prompt": [{ "type": "text", "text": "Run acp test" }]
            }
        }),
    )
    .await;

    let mut saw_tool_call = false;
    let mut saw_message_chunk = false;
    let mut final_prompt_resp = None;

    for _ in 0..30 {
        line.clear();
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            reader.read_line(&mut line),
        )
        .await
        .unwrap()
        .unwrap();
        if n == 0 {
            break;
        }
        let msg: Value = serde_json::from_str(&line).unwrap();
        if msg.get("id") == Some(&json!(4)) {
            final_prompt_resp = Some(msg);
            break;
        }
        match msg.get("method").and_then(Value::as_str) {
            Some("session/request_permission") => {
                let pid = msg["params"]["permissionId"].as_str().unwrap().to_string();
                send(
                    &mut writer,
                    json!({
                        "jsonrpc": "2.0",
                        "method": "session/permission_reply",
                        "params": { "permissionId": pid, "reply": "once" }
                    }),
                )
                .await;
            }
            Some("session/update") => {
                let kind = msg["params"]["update"]["sessionUpdate"]
                    .as_str()
                    .unwrap_or("");
                if kind == "tool_call" || kind == "tool_call_update" {
                    saw_tool_call = true;
                } else if kind == "agent_message_chunk" {
                    saw_message_chunk = true;
                }
            }
            _ => {}
        }
    }

    let prompt_resp = final_prompt_resp.expect("expected id=4 session/prompt JSON-RPC reply");
    assert!(
        prompt_resp.get("error").is_none(),
        "prompt failed: {prompt_resp}"
    );
    assert!(
        prompt_resp["result"]["text"]
            .as_str()
            .unwrap()
            .contains("All done over server/ACP")
    );
    assert!(
        saw_tool_call,
        "expected streamed tool_call updates over ACP"
    );
    assert!(
        saw_message_chunk,
        "expected streamed agent_message_chunk over ACP"
    );

    drop(writer);
    let _ = server_handle.await;
}
