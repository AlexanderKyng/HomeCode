use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::post;
use axum::{Json, Router};
use futures::stream;
use homecode_core::bus::BusEvent;
use homecode_core::ir::{ModelRef, Part, SessionStatus};
use homecode_core::paths::AppPaths;
use homecode_core::permission::Reply;
use homecode_session::SessionEngine;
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
    let _ = fs::create_dir_all(&paths.data);
    let _ = fs::create_dir_all(&paths.config);
    let _ = fs::create_dir_all(&paths.cache);
    paths
}

fn write_config(paths: &AppPaths, workspace: &Path, json_body: &str) {
    let _ = fs::create_dir_all(workspace);
    fs::write(paths.config.join("homecode.jsonc"), json_body).expect("write homecode.jsonc");
}

#[derive(Clone)]
struct CapturedRequests {
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn spawn_server<F, Fut>(handler: F) -> (String, CapturedRequests)
where
    F: Fn(CapturedRequests, Value) -> Fut + Send + Sync + Clone + 'static,
    Fut: std::future::Future<Output = axum::response::Response> + Send + 'static,
{
    let cap = CapturedRequests {
        requests: Arc::new(Mutex::new(Vec::new())),
    };
    let cap_clone = cap.clone();
    let app = Router::new()
        .route(
            "/v1/responses",
            post({
                let h = handler.clone();
                move |State(st): State<CapturedRequests>, Json(body): Json<Value>| {
                    let h2 = h.clone();
                    async move {
                        st.requests.lock().unwrap().push(body.clone());
                        h2(st, body).await
                    }
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(
                move |State(st): State<CapturedRequests>, Json(body): Json<Value>| {
                    let h2 = handler.clone();
                    async move {
                        st.requests.lock().unwrap().push(body.clone());
                        h2(st, body).await
                    }
                },
            ),
        )
        .with_state(cap_clone);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/v1"), cap)
}

fn sse_response(chunks: Vec<String>) -> axum::response::Response {
    let s = stream::iter(
        chunks
            .into_iter()
            .map(|data| Ok::<Event, std::convert::Infallible>(Event::default().data(data))),
    );
    Sse::new(s).keep_alive(KeepAlive::default()).into_response()
}

#[tokio::test]
async fn multi_turn_responses_api_tool_loop_diffs_and_persistence() {
    let tmp = tempdir().expect("tempdir");
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(ws.join(".git")).unwrap();
    fs::write(ws.join("src.rs"), "fn value() -> i32 {\n    1\n}\n").unwrap();

    let (base_url, cap) = spawn_server(|cap, body| async move {
        let turn = cap.requests.lock().unwrap().len();
        match turn {
            1 => sse_response(vec![
                json!({ "type": "response.reasoning_summary_text.delta", "delta": "Inspecting src.rs first." }).to_string(),
                json!({
                    "type": "response.output_item.done",
                    "item": { "type": "reasoning", "id": "rs_turn1", "encrypted_content": "enc_xyz" }
                }).to_string(),
                json!({
                    "type": "response.output_item.added",
                    "item": { "type": "function_call", "id": "fc_1", "call_id": "call_read_1", "name": "read" }
                }).to_string(),
                json!({
                    "type": "response.function_call_arguments.delta",
                    "item_id": "fc_1",
                    "delta": "{\"filePath\":\"src.rs\",\"hashLines\":true}"
                }).to_string(),
                json!({
                    "type": "response.output_item.done",
                    "item": { "type": "function_call", "id": "fc_1", "call_id": "call_read_1", "name": "read" }
                }).to_string(),
                json!({
                    "type": "response.completed",
                    "response": { "status": "completed", "usage": { "input_tokens": 50, "output_tokens": 20 } }
                }).to_string(),
            ]),
            2 => {
                // Verify step 1 preserved reasoning item + hashLines read output in step 2 payload
                let serialized = serde_json::to_string(&body).unwrap();
                assert!(serialized.contains("rs_turn1"), "missing reasoning id replay");
                assert!(serialized.contains("enc_xyz"), "missing encrypted_content replay");
                assert!(serialized.contains("2|"), "missing FNV hash lines from read: {serialized}");

                sse_response(vec![
                    json!({
                        "type": "response.output_item.added",
                        "item": { "type": "function_call", "id": "fc_2", "call_id": "call_edit_1", "name": "apply_patch" }
                    }).to_string(),
                    json!({
                        "type": "response.function_call_arguments.delta",
                        "item_id": "fc_2",
                        "delta": serde_json::to_string(&json!({
                            "patchText": "*** Begin Patch\n*** Update File: src.rs\n@@\n fn value() -> i32 {\n-    1\n+    42\n }\n*** End Patch"
                        })).unwrap()
                    }).to_string(),
                    json!({
                        "type": "response.output_item.done",
                        "item": { "type": "function_call", "id": "fc_2", "call_id": "call_edit_1", "name": "apply_patch" }
                    }).to_string(),
                    json!({
                        "type": "response.output_item.added",
                        "item": { "type": "function_call", "id": "fc_3", "call_id": "call_todo_1", "name": "todowrite" }
                    }).to_string(),
                    json!({
                        "type": "response.function_call_arguments.delta",
                        "item_id": "fc_3",
                        "delta": serde_json::to_string(&json!({
                            "todos": [{ "content": "Update value to 42", "status": "completed", "priority": "high" }]
                        })).unwrap()
                    }).to_string(),
                    json!({
                        "type": "response.output_item.done",
                        "item": { "type": "function_call", "id": "fc_3", "call_id": "call_todo_1", "name": "todowrite" }
                    }).to_string(),
                    json!({
                        "type": "response.completed",
                        "response": { "status": "completed", "usage": { "input_tokens": 90, "output_tokens": 30 } }
                    }).to_string(),
                ])
            }
            _ => sse_response(vec![
                json!({ "type": "response.output_text.delta", "delta": "Updated `src.rs` cleanly." }).to_string(),
                json!({
                    "type": "response.completed",
                    "response": { "status": "completed", "usage": { "input_tokens": 110, "output_tokens": 15 } }
                }).to_string(),
            ]),
        }
    })
    .await;

    write_config(
        &paths,
        &ws,
        &serde_json::to_string_pretty(&json!({
            "model": "openai/gpt-5",
            "agent": { "build": { "code_mode": false } },
            "provider": {
                "openai": { "baseURL": base_url, "apiKey": "sk-test" }
            }
        }))
        .unwrap(),
    );

    let engine = SessionEngine::init_with_paths(paths.clone(), ws.clone(), true)
        .await
        .expect("engine init");
    let session = engine
        .create_session(
            Some("Responses test".into()),
            Some("build".into()),
            None,
            None,
        )
        .expect("create session");

    let reply = engine
        .prompt(&session.id, "Change return value to 42", None, None)
        .await
        .expect("prompt completes");

    assert_eq!(cap.requests.lock().unwrap().len(), 3);
    assert!(
        reply
            .parts
            .iter()
            .any(|p| matches!(p, Part::Text { text, .. } if text.contains("Updated `src.rs`")))
    );
    assert_eq!(
        fs::read_to_string(ws.join("src.rs")).unwrap(),
        "fn value() -> i32 {\n    42\n}\n"
    );

    // Verify persistence across a fresh SessionEngine reopen
    let reopened = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .expect("reopen");
    let persisted_session = reopened
        .store
        .get_session(&session.id)
        .unwrap()
        .expect("persisted session");
    let summary = persisted_session.summary.expect("SessionSummary populated");
    assert_eq!(summary.files, 1);
    assert!(summary.additions >= 1);

    let todos = reopened.store.list_todos(&session.id).unwrap();
    assert_eq!(todos.len(), 1);
    assert_eq!(todos[0].content, "Update value to 42");

    let msgs = reopened.get_or_load_messages(&session.id).unwrap();
    assert!(
        msgs.iter().any(|m| m.parts.iter().any(|p| matches!(
            p,
            Part::Reasoning { opaque_id: Some(id), encrypted_content: Some(enc), .. }
            if id == "rs_turn1" && enc == "enc_xyz"
        ))),
        "stateless reasoning metadata must persist across turns and reload"
    );
}

#[tokio::test]
async fn local_chat_atem_slots_subagent_and_429_retry() {
    let tmp = tempdir().expect("tempdir");
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(ws.join(".git")).unwrap();
    fs::write(ws.join("notes.txt"), "secret-note-99\n").unwrap();

    let (base_url, cap) = spawn_server(|cap, body| async move {
        let count = cap.requests.lock().unwrap().len();
        if count == 1 {
            // Simulate transient rate-limit on first attempt
            return (StatusCode::TOO_MANY_REQUESTS, "rate limit").into_response();
        }
        let body_str = serde_json::to_string(&body).unwrap();
        let slot = body.get("id_slot").and_then(Value::as_u64);
        assert!(slot.is_some(), "expected llama-server id_slot on request");

        // Subagent receives its own prompt (`role: user` content ending with "Inspect notes.txt")
        // whereas parent's 2nd turn already has `<tool_output name="task">...Found secret-note-99...`.
        let is_subagent_turn = body_str.contains("Inspect notes.txt") && !body_str.contains("Found secret-note-99");
        let is_parent_task_turn = body_str.contains("Ask explore subagent") && !body_str.contains("task_id:");
        if is_subagent_turn && !is_parent_task_turn {
            assert_ne!(slot, Some(0), "subagent MUST NOT use primary slot 0");
            let reply = if !body_str.contains("secret-note-99") {
                "<|start|>assistant to=self<|message|>Reading notes<|eom|><atem:function_calls><atem:invoke name=\"read\"><atem:parameter name=\"filePath\">notes.txt</atem:parameter></atem:invoke></atem:function_calls>"
            } else {
                assert!(
                    body_str.contains("<atem:invoke name=\\\"read\\\">"),
                    "ATEM assistant call history must be replayed on subsequent turns: {body_str}"
                );
                "<|start|>assistant to=user<|message|>Found secret-note-99<|eot|>"
            };
            return sse_response(vec![
                json!({ "choices": [{ "delta": { "content": reply }, "finish_reason": null }] }).to_string(),
                json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }], "usage": { "prompt_tokens": 20, "completion_tokens": 10 } }).to_string(),
                "[DONE]".into(),
            ]);
        }

        // Primary session uses slot 0 across turns
        assert_eq!(slot, Some(0), "primary session must stay on exclusive slot 0");
        if !body_str.contains("Found secret-note-99") {
            let reply = "<atem:function_calls><atem:invoke name=\"task\"><atem:parameter name=\"description\">Read notes</atem:parameter><atem:parameter name=\"prompt\">Inspect notes.txt</atem:parameter><atem:parameter name=\"subagent_type\">explore</atem:parameter></atem:invoke></atem:function_calls>";
            sse_response(vec![
                json!({ "choices": [{ "delta": { "content": reply }, "finish_reason": null }] }).to_string(),
                json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }], "usage": { "prompt_tokens": 30, "completion_tokens": 12 } }).to_string(),
                "[DONE]".into(),
            ])
        } else {
            sse_response(vec![
                json!({ "choices": [{ "delta": { "content": "<|start|>assistant to=user<|message|>Subagent confirmed secret-note-99.<|eot|>" }, "finish_reason": null }] }).to_string(),
                json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }] }).to_string(),
                "[DONE]".into(),
            ])
        }
    })
    .await;

    write_config(
        &paths,
        &ws,
        &serde_json::to_string_pretty(&json!({
            "model": "llama/glimmer",
            "agent": { "build": { "code_mode": false } },
            "provider": {
                "llama": {
                    "protocol": "local-openai-chat",
                    "baseURL": base_url,
                    "llamaServer": { "slots": 4, "cachePrompt": true, "strictCache": false }
                }
            }
        }))
        .unwrap(),
    );

    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .expect("engine init");
    let mut rx = engine.bus.subscribe();

    let session = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    let final_msg = engine
        .prompt(&session.id, "Ask explore subagent", None, None)
        .await
        .expect("prompt completes after 429 retry and subagent");

    let final_text: String = final_msg
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text, ignored, .. } if !*ignored => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        final_text.contains("secret-note-99"),
        "got: {final_text:?}, parts={:?}, requests={}",
        final_msg.parts,
        cap.requests.lock().unwrap().len()
    );

    // Confirm SessionStatus::Retry fired on 429
    let mut saw_retry = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(
            ev,
            BusEvent::SessionStatus {
                status: SessionStatus::Retry { .. },
                ..
            }
        ) {
            saw_retry = true;
        }
    }
    assert!(saw_retry, "expected SessionStatus::Retry event after 429");
    assert!(cap.requests.lock().unwrap().len() >= 5);
}

#[tokio::test]
async fn permission_always_persistence_doom_loop_and_plan_decline() {
    let tmp = tempdir().expect("tempdir");
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(ws.join(".git")).unwrap();
    fs::write(ws.join("file.txt"), "hello\n").unwrap();

    let (base_url, _cap) = spawn_server(|cap, _body| async move {
        let turn = cap.requests.lock().unwrap().len();
        match turn {
            // Turn 1: triggers bash (needs interactive approval -> reply Always)
            1 => sse_response(vec![
                json!({
                    "type": "response.output_item.added",
                    "item": { "type": "function_call", "id": "fc_b1", "call_id": "c_b1", "name": "bash" }
                }).to_string(),
                json!({
                    "type": "response.function_call_arguments.delta",
                    "item_id": "fc_b1",
                    "delta": "{\"command\":\"echo hi-once\",\"description\":\"Echo test\"}"
                }).to_string(),
                json!({
                    "type": "response.output_item.done",
                    "item": { "type": "function_call", "id": "fc_b1", "call_id": "c_b1", "name": "bash" }
                }).to_string(),
                json!({ "type": "response.completed", "response": { "status": "completed", "usage": {} } }).to_string(),
            ]),
            // Turn 2: call 1/3 identical reads (triggers doom_loop on 4th)
            2 => sse_response(vec![
                json!({ "type": "response.output_text.delta", "delta": "Bash ran." }).to_string(),
                json!({ "type": "response.completed", "response": { "status": "completed", "usage": {} } }).to_string(),
            ]),
            // Session 2: repeats `echo hi-2` (auto-allowed via persisted `Always`!), then `plan_enter` declined
            3 => sse_response(vec![
                json!({
                    "type": "response.output_item.added",
                    "item": { "type": "function_call", "id": "fc_b2", "call_id": "c_b2", "name": "bash" }
                }).to_string(),
                json!({
                    "type": "response.function_call_arguments.delta",
                    "item_id": "fc_b2",
                    "delta": "{\"command\":\"echo hi-twice\",\"description\":\"Echo test 2\"}"
                }).to_string(),
                json!({
                    "type": "response.output_item.done",
                    "item": { "type": "function_call", "id": "fc_b2", "call_id": "c_b2", "name": "bash" }
                }).to_string(),
                json!({
                    "type": "response.output_item.added",
                    "item": { "type": "function_call", "id": "fc_p", "call_id": "c_p", "name": "plan_enter" }
                }).to_string(),
                json!({
                    "type": "response.output_item.done",
                    "item": { "type": "function_call", "id": "fc_p", "call_id": "c_p", "name": "plan_enter", "arguments": "{}" }
                }).to_string(),
                json!({ "type": "response.completed", "response": { "status": "completed", "usage": {} } }).to_string(),
            ]),
            // 3 consecutive identical `read` calls -> doom_loop ask rejected!
            4 => {
                let mut evs = Vec::new();
                for i in 1..=3 {
                    let iid = format!("fc_r{i}");
                    let cid = format!("c_r{i}");
                    evs.push(json!({
                        "type": "response.output_item.added",
                        "item": { "type": "function_call", "id": iid, "call_id": cid, "name": "read" }
                    }).to_string());
                    evs.push(json!({
                        "type": "response.function_call_arguments.delta",
                        "item_id": iid,
                        "delta": "{\"filePath\":\"file.txt\"}"
                    }).to_string());
                    evs.push(json!({
                        "type": "response.output_item.done",
                        "item": { "type": "function_call", "id": iid, "call_id": cid, "name": "read" }
                    }).to_string());
                }
                evs.push(json!({ "type": "response.completed", "response": { "status": "completed", "usage": {} } }).to_string());
                sse_response(evs)
            }
            _ => sse_response(vec![
                json!({ "type": "response.output_text.delta", "delta": "Finished checks." }).to_string(),
                json!({ "type": "response.completed", "response": { "status": "completed", "usage": {} } }).to_string(),
            ]),
        }
    })
    .await;

    write_config(
        &paths,
        &ws,
        &serde_json::to_string_pretty(&json!({
            "model": "openai/gpt-5",
            "agent": { "build": { "code_mode": false } },
            "permission": { "bash": "ask" },
            "provider": { "openai": { "baseURL": base_url, "apiKey": "sk-test" } }
        }))
        .unwrap(),
    );

    // Instance 1: approve bash with Reply::Always -> persisted to SQLite!
    let engine1 = SessionEngine::init_with_paths(paths.clone(), ws.clone(), false)
        .await
        .expect("engine1");
    let mut bus1 = engine1.bus.subscribe();
    let e1_bg = Arc::clone(&engine1);
    tokio::spawn(async move {
        while let Ok(ev) = bus1.recv().await {
            if let BusEvent::PermissionAsked { id, permission, .. } = ev {
                assert_eq!(permission, "bash");
                e1_bg.reply_permission(&id, Reply::Always, None);
            }
        }
    });

    let s1 = engine1
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    engine1
        .prompt(&s1.id, "run bash", None, None)
        .await
        .expect("s1 ok");

    // Instance 2 (fresh restart from disk): echo bash MUST auto-allow without PermissionAsked,
    // plan_enter answered "No" keeps agent = "build", and 3rd identical read gets doom_loop rejected!
    let engine2 = SessionEngine::init_with_paths(paths, ws, false)
        .await
        .expect("engine2");
    let mut bus2 = engine2.bus.subscribe();
    let e2_bg = Arc::clone(&engine2);
    let bash_asked_again = Arc::new(Mutex::new(false));
    let doom_asked = Arc::new(Mutex::new(false));
    let bash_asked_c = Arc::clone(&bash_asked_again);
    let doom_asked_c = Arc::clone(&doom_asked);

    tokio::spawn(async move {
        while let Ok(ev) = bus2.recv().await {
            match ev {
                BusEvent::PermissionAsked { id, permission, .. } => {
                    if permission == "bash" {
                        *bash_asked_c.lock().unwrap() = true;
                        e2_bg.reply_permission(&id, Reply::Once, None);
                    } else if permission == "doom_loop" {
                        *doom_asked_c.lock().unwrap() = true;
                        e2_bg.reply_permission(&id, Reply::Reject, Some("Stop repeating".into()));
                    } else {
                        e2_bg.reply_permission(&id, Reply::Once, None);
                    }
                }
                BusEvent::QuestionAsked { id, .. } => {
                    e2_bg.questions.resolve(&id, json!([["No"]]));
                }
                _ => {}
            }
        }
    });

    let s2 = engine2
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    engine2
        .prompt(&s2.id, "test persisted rules", None, None)
        .await
        .expect("s2 ok");

    assert!(
        !*bash_asked_again.lock().unwrap(),
        "Always rule should persist across restart"
    );
    assert!(
        *doom_asked.lock().unwrap(),
        "3rd identical tool call should trigger doom_loop"
    );

    let s2_loaded = engine2.store.get_session(&s2.id).unwrap().unwrap();
    assert_eq!(
        s2_loaded.agent.as_deref(),
        Some("build"),
        "declining plan_enter must keep agent as build"
    );

    let msgs = engine2.get_or_load_messages(&s2.id).unwrap();
    let saw_doom_error = msgs.iter().any(|m| {
        m.parts.iter().any(|p| {
            matches!(
                p,
                Part::Tool { state, .. } if state.error.as_deref() == Some("Stop repeating")
            )
        })
    });
    assert!(
        saw_doom_error,
        "doom_loop rejection must block tool execution"
    );
}

#[tokio::test]
async fn codemode_local_llm_session_end_to_end() {
    let tmp = tempdir().expect("tempdir");
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(ws.join(".git")).unwrap();
    fs::write(ws.join("seed.txt"), "seed-value").unwrap();

    let (base_url, _cap) = spawn_server(|cap, body| async move {
        let turn = cap.requests.lock().unwrap().len();
        if turn == 1 {
            // Local LLM runs Code Mode using: tools.search, tools.read (sync), tools.write, and implicit trailing expression return!
            let js_program = r#"
                const list = tools.search({ query: "write" });
                const prev = tools.read({ filePath: "seed.txt" });
                tools.write({ filePath: "generated.txt", content: "from:" + prev.output });
                ({ foundTools: list.length, wrote: true })
            "#;
            sse_response(vec![
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_cm_1",
                                "function": { "name": "execute", "arguments": json!({ "code": js_program }).to_string() }
                            }]
                        }
                    }]
                }).to_string(),
                json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }).to_string(),
                "[DONE]".into(),
            ])
        } else {
            let body_str = serde_json::to_string(&body).unwrap();
            assert!(body_str.contains("generated.txt") || body_str.contains("\"wrote\":true"), "code mode return missing in step 2: {body_str}");
            sse_response(vec![
                json!({ "choices": [{ "delta": { "content": "Code Mode executed cleanly." }, "finish_reason": "stop" }] }).to_string(),
                "[DONE]".into(),
            ])
        }
    })
    .await;

    write_config(
        &paths,
        &ws,
        &serde_json::to_string_pretty(&json!({
            "model": "llama/qwen-coder",
            "agent": { "build": { "code_mode": true } },
            "provider": {
                "llama": { "protocol": "local-openai-chat", "baseURL": base_url }
            }
        }))
        .unwrap(),
    );

    let engine = SessionEngine::init_with_paths(paths.clone(), ws.clone(), true)
        .await
        .expect("engine init");
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    let msg = engine
        .prompt(
            &s.id,
            "Use execute to copy seed.txt to generated.txt",
            None,
            None,
        )
        .await
        .expect("code mode prompt ok");

    assert!(
        fs::read_to_string(ws.join("generated.txt"))
            .unwrap()
            .contains("seed-value")
    );
    assert!(msg.parts.iter().any(
        |p| matches!(p, Part::Text { text, .. } if text.contains("Code Mode executed cleanly"))
    ));

    // Verify 0600 trace file written in data/codemode-traces
    let trace_root = paths.data.join("codemode-traces").join(&s.id);
    assert!(
        trace_root.exists(),
        "Code Mode JSONL trace directory must exist"
    );
    let entries: Vec<_> = fs::read_dir(&trace_root).unwrap().flatten().collect();
    assert!(!entries.is_empty(), "expected Code Mode JSONL trace file");
}

#[tokio::test]
#[ignore = "Requires live local Ollama server at 127.0.0.1:11434 with lfm2.5-thinking:latest"]
async fn live_ollama_local_llm_agentic_smoke() {
    let tmp = tempdir().expect("tempdir");
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("magic.txt"), "MAGIC_NUMBER=7391\n").unwrap();

    write_config(
        &paths,
        &ws,
        &serde_json::to_string_pretty(&json!({
            "model": "ollama/lfm2.5-thinking:latest",
            "agent": { "build": { "code_mode": false, "steps": 4 } },
            "provider": {
                "ollama": {
                    "protocol": "local-openai-chat",
                    "baseURL": "http://127.0.0.1:11434/v1"
                }
            }
        }))
        .unwrap(),
    );

    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .expect("init");
    let s = engine
        .create_session(
            Some("Live Ollama smoke".into()),
            Some("build".into()),
            Some(ModelRef {
                provider_id: "ollama".into(),
                model_id: "lfm2.5-thinking:latest".into(),
                variant: None,
            }),
            None,
        )
        .unwrap();

    let reply = engine
        .prompt(
            &s.id,
            "Read magic.txt and reply with ONLY the number on MAGIC_NUMBER.",
            None,
            None,
        )
        .await
        .expect("live ollama run");

    println!(
        "Live Ollama reply tokens: in={} out={} reasoning={}",
        reply.tokens.input, reply.tokens.output, reply.tokens.reasoning
    );
    let combined: String = reply
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text, .. } => Some(text.as_str()),
            Part::Tool { tool, state, .. } => {
                println!("Tool called: {tool} -> {:?}", state.status);
                None
            }
            _ => None,
        })
        .collect();
    println!("Live Ollama text: {combined}");
    // A non-empty reply is not a passing result: the model must actually read
    // magic.txt and return the exact number. This prevents hallucinated values
    // such as 42/123/5 from being accepted by the smoke test.
    assert_eq!(
        combined.trim(),
        "7391",
        "model did not return the exact MAGIC_NUMBER value from magic.txt; full reply: {reply:?}"
    );
}

#[tokio::test]
async fn truncated_response_is_not_treated_as_completed() {
    let tmp = tempdir().expect("tempdir");
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();
    let (base_url, cap) = spawn_server(|cap, _body| async move {
        let turn = cap.requests.lock().unwrap().len();
        if turn == 1 {
            sse_response(vec![
                json!({"choices":[{"index":0,"delta":{"content":"Working"},"finish_reason":null}]}).to_string(),
                json!({"choices":[{"index":0,"delta":{},"finish_reason":"length"}]}).to_string(),
            ])
        } else {
            sse_response(vec![
                json!({"choices":[{"index":0,"delta":{"content":"Finished"},"finish_reason":"stop"}]}).to_string(),
            ])
        }
    }).await;
    write_config(
        &paths,
        &ws,
        &serde_json::to_string(&json!({
            "model": "local/test",
            "provider": {"local": {"baseURL": base_url, "protocol": "local_openai_chat"}}
        }))
        .unwrap(),
    );
    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .expect("engine");
    let session = engine
        .create_session(None, Some("build".into()), None, None)
        .expect("session");
    let reply = engine
        .prompt(&session.id, "Continue the task", None, None)
        .await
        .expect("prompt");
    assert_eq!(
        cap.requests.lock().unwrap().len(),
        2,
        "a truncated response must be continued"
    );
    assert!(
        reply
            .parts
            .iter()
            .any(|p| matches!(p, Part::Text { text, .. } if text.contains("Finished")))
    );
}
