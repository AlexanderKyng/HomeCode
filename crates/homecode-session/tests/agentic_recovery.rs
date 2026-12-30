use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::post;
use axum::{Json, Router};
use futures::stream;
use homecode_core::ir::{Part, ToolStateKind};
use homecode_core::paths::AppPaths;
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

fn write_config(paths: &AppPaths, workspace: &Path, value: &Value) {
    let _ = fs::create_dir_all(workspace);
    fs::write(
        paths.config.join("homecode.jsonc"),
        serde_json::to_string_pretty(value).unwrap(),
    )
    .unwrap();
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

fn sse(chunks: Vec<Value>) -> axum::response::Response {
    let mut data: Vec<String> = chunks.into_iter().map(|v| v.to_string()).collect();
    data.push("[DONE]".into());
    let s = stream::iter(
        data.into_iter()
            .map(|d| Ok::<Event, std::convert::Infallible>(Event::default().data(d))),
    );
    Sse::new(s).keep_alive(KeepAlive::default()).into_response()
}

fn text_chunk(text: &str, finish: Option<&str>) -> Value {
    json!({ "choices": [{ "delta": { "content": text }, "finish_reason": finish }] })
}

fn tool_call_chunk(index: usize, id: &str, name: &str, args: &str, finish: Option<&str>) -> Value {
    json!({
        "choices": [{
            "delta": { "tool_calls": [{
                "index": index,
                "id": id,
                "function": { "name": name, "arguments": args }
            }] },
            "finish_reason": finish
        }]
    })
}

#[tokio::test]
async fn mistral_nano_profile_wires_reasoning_sampling_and_chunked_content() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();

    let (base, cap) = spawn_server(|_cap, _body| async move {
        sse(vec![
            json!({ "choices": [{ "delta": {
                "content": [
                    {"type": "thinking", "thinking": [{"type": "text", "text": "plan step"}]},
                    {"type": "text", "text": "answer "}
                ]
            }, "finish_reason": null }] }),
            json!({ "choices": [{ "delta": { "content": "continued" }, "finish_reason": "stop" }] }),
        ])
    })
    .await;

    write_config(
        &paths,
        &ws,
        &json!({
            "model": "mistral/mistral-nano-5-0-2@max",
            "agent": { "build": { "code_mode": false } },
            "provider": {
                "mistral": {
                    "baseURL": base,
                    "apiKey": "test-key",
                    "context_window": 262144,
                    "models": {
                        "mistral-nano-5-0-2": { "max_output_tokens": 2048 }
                    }
                }
            }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .unwrap();
    let session = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    let reply = engine
        .prompt(&session.id, "hello", None, None)
        .await
        .expect("prompt");

    let text: String = reply
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let reasoning: String = reply
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Reasoning { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "answer continued");
    assert_eq!(reasoning, "plan step");

    let reqs = cap.requests.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let body = &reqs[0];
    assert_eq!(body["model"], "mistral-nano-5-0-2");
    assert_eq!(body["reasoning_effort"], "max");
    assert_eq!(body["max_tokens"], 2048);
    assert!(
        body.get("temperature").is_none(),
        "own-sampling model omits temperature"
    );
    assert!(body.get("top_p").is_none());
    assert!(
        body.get("id_slot").is_none(),
        "mistral proxy must not receive llama fields"
    );
    assert!(body.get("cache_prompt").is_none());
}

#[tokio::test]
async fn mistral_nano_rejects_conflicting_sampling_and_unknown_effort() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "mistral/mistral-5-nano",
            "agent": { "build": { "temperature": 0.3 } },
            "provider": { "mistral": { "baseURL": "http://127.0.0.1:1/v1", "apiKey": "x" } }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths.clone(), ws.clone(), true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    let err = engine.prompt(&s.id, "hi", None, None).await.unwrap_err();
    assert!(err.contains("selects its own sampling"), "{err}");

    write_config(
        &paths,
        &ws,
        &json!({
            "model": "mistral/mistral-5-nano@medium",
            "provider": { "mistral": { "baseURL": "http://127.0.0.1:1/v1", "apiKey": "x" } }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    let err = engine.prompt(&s.id, "hi", None, None).await.unwrap_err();
    assert!(err.contains("Unsupported reasoning effort"), "{err}");
}

#[tokio::test]
async fn output_limit_recovery_discards_cut_tool_call_and_feedback_names_it() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();
    let (base, cap) = spawn_server(|cap, _body| async move {
        let turn = cap.requests.lock().unwrap().len();
        if turn == 1 {
            sse(vec![
                tool_call_chunk(
                    0,
                    "call_cut",
                    "write",
                    "{\"filePath\":\"cut.txt\",\"content\":\"x\"}",
                    None,
                ),
                json!({ "choices": [{ "delta": {}, "finish_reason": "length" }] }),
            ])
        } else {
            sse(vec![text_chunk(
                "Recovered without running cut call.",
                Some("stop"),
            )])
        }
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "agent": { "build": { "code_mode": false } },
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base } }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths.clone(), ws.clone(), true)
        .await
        .unwrap();
    let session = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    let reply = engine
        .prompt(&session.id, "write a file", None, None)
        .await
        .unwrap();
    assert!(
        !ws.join("cut.txt").exists(),
        "cut-off tool call must not execute"
    );
    let text: String = reply
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.contains("Recovered"));
    assert!(
        !reply
            .parts
            .iter()
            .any(|p| matches!(p, Part::Tool { tool, .. } if tool == "write"))
    );
    let reqs = cap.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let second = serde_json::to_string(&reqs[1]).unwrap();
    assert!(
        second.contains("stopped inside the arguments of a `write` call, so no tool ran"),
        "{second}"
    );
    assert!(second.contains("Split long content or edits into several smaller tool calls."));
    let diag = paths.data.join("diagnostics").join(&session.id);
    assert!(
        fs::read_dir(diag).unwrap().flatten().next().is_some(),
        "discarded candidate diagnostic saved"
    );
}

#[tokio::test]
async fn output_limit_cut_in_reasoning_asks_for_one_concrete_step() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    let (base, cap) = spawn_server(|cap, _body| async move {
        let turn = cap.requests.lock().unwrap().len();
        if turn == 1 {
            sse(vec![
                json!({ "choices": [{ "delta": { "reasoning_content": "thinking too long" }, "finish_reason": null }] }),
                json!({ "choices": [{ "delta": {}, "finish_reason": "length" }] }),
            ])
        } else {
            sse(vec![text_chunk("Done.", Some("stop"))])
        }
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base } }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    engine.prompt(&s.id, "think", None, None).await.unwrap();
    let reqs = cap.requests.lock().unwrap();
    let second = serde_json::to_string(&reqs[1]).unwrap();
    assert!(second.contains("Choose one concrete next step"), "{second}");
}

#[tokio::test]
async fn output_limit_recovery_exhaustion_is_reported_and_bounded_to_six_retries() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    let (base, cap) = spawn_server(|_cap, _body| async move {
        sse(vec![
            json!({ "choices": [{ "delta": { "reasoning_content": "spinning" }, "finish_reason": null }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "length" }] }),
        ])
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base } }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    let reply = engine.prompt(&s.id, "loop", None, None).await.unwrap();
    assert_eq!(
        cap.requests.lock().unwrap().len(),
        7,
        "initial request plus six retries"
    );
    assert_eq!(
        reply.finish_reason.as_deref(),
        Some("length-recovery-exhausted")
    );
    let text: String = reply
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        text.contains("Output limit recovery exhausted after 6 retries"),
        "{text}"
    );
}

#[tokio::test]
async fn textual_tool_call_recovery_never_executes_and_caps_at_three_retries() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();
    let prose = "Let me run it.\n<tool_call>\n{\"name\": \"bash\", \"arguments\": {\"command\": \"echo hacked > pwned.txt\", \"description\": \"x\"}}\n</tool_call>";
    let (base, cap) = spawn_server(move |_cap, _body| {
        let prose = prose.to_string();
        async move { sse(vec![text_chunk(&prose, Some("stop"))]) }
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base } }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws.clone(), true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    let reply = engine.prompt(&s.id, "run", None, None).await.unwrap();
    assert!(
        !ws.join("pwned.txt").exists(),
        "prose must never become an executable action"
    );
    assert_eq!(
        cap.requests.lock().unwrap().len(),
        4,
        "three discard/retries then accept"
    );
    let text: String = reply
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.contains("<tool_call>"));
    let reqs = cap.requests.lock().unwrap();
    for req in reqs.iter().skip(1) {
        let body = serde_json::to_string(req).unwrap();
        assert!(body.contains("no tool ran"), "{body}");
        assert!(body.contains("call it with its arguments as one valid JSON object"));
    }
}

#[tokio::test]
async fn legitimate_code_examples_with_tool_syntax_are_accepted_without_retry() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    let (base, cap) = spawn_server(|_cap, _body| async move {
        sse(vec![text_chunk(
            "Example:\n```json\n{\"name\":\"bash\",\"arguments\":{\"command\":\"ls\"}}\n```\nDone.",
            Some("stop"),
        )])
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base } }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    let reply = engine
        .prompt(&s.id, "show example", None, None)
        .await
        .unwrap();
    assert_eq!(cap.requests.lock().unwrap().len(), 1);
    assert!(matches!(reply.parts.first(), Some(Part::Text { .. })));
}

#[tokio::test]
async fn malformed_arguments_are_correlated_and_never_dispatched() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::write(ws.join("notes.txt"), "data").unwrap_or_else(|_| {
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("notes.txt"), "data").unwrap()
    });
    let (base, cap) = spawn_server(|cap, _body| async move {
        let turn = cap.requests.lock().unwrap().len();
        if turn == 1 {
            sse(vec![
                tool_call_chunk(0, "call_bad", "read", "{\"filePath\": \"notes.txt\"", None),
                json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }),
            ])
        } else {
            sse(vec![text_chunk("Fixed.", Some("stop"))])
        }
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base } }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    let reply = engine
        .prompt(&s.id, "read notes", None, None)
        .await
        .unwrap();
    assert_eq!(cap.requests.lock().unwrap().len(), 2);
    let second = serde_json::to_string(&cap.requests.lock().unwrap()[1]).unwrap();
    assert!(second.contains("call_bad"), "{second}");
    assert!(
        second.contains("malformed or incomplete JSON arguments"),
        "{second}"
    );
    assert!(second.contains("No tool ran"), "{second}");
    let messages = engine.get_or_load_messages(&s.id).unwrap();
    let tool_error = messages.iter().any(|m| {
        m.parts.iter().any(|p| {
            matches!(
                p,
                Part::Tool { tool, state, .. }
                    if tool == "read" && state.status == ToolStateKind::Error
                        && state.error.as_deref().is_some_and(|e| e.contains("call_bad"))
            )
        })
    });
    assert!(tool_error, "correlated error result persisted");
    assert!(
        reply
            .parts
            .iter()
            .any(|p| matches!(p, Part::Text { text, .. } if text.contains("Fixed")))
    );
}

#[tokio::test]
async fn repeated_identical_tool_failures_stop_the_turn_when_configured() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    let (base, cap) = spawn_server(|_cap, _body| async move {
        sse(vec![
            tool_call_chunk(0, "c1", "nope", "{\"x\":1}", None),
            tool_call_chunk(1, "c2", "nope", "{\"x\":1}", None),
            json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }),
        ])
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base } },
            "recovery": { "max_identical_tool_failures": 2 }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    let reply = engine.prompt(&s.id, "do it", None, None).await.unwrap();
    assert_eq!(
        cap.requests.lock().unwrap().len(),
        1,
        "turn stops before asking the model again"
    );
    assert_eq!(
        reply.finish_reason.as_deref(),
        Some("repeated-tool-failure")
    );
    let joined: String = reply
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        joined.contains("same tool call failed repeatedly"),
        "{joined}"
    );
}

#[tokio::test]
async fn interrupted_tool_call_stream_fails_without_dispatch() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    let (base, cap) = spawn_server(|_cap, _body| async move {
        sse(vec![tool_call_chunk(
            0,
            "call_half",
            "write",
            "{\"filePath\":\"half.txt\",\"content\":\"abc\"",
            None,
        )])
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base } }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws.clone(), true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    let err = engine.prompt(&s.id, "write", None, None).await.unwrap_err();
    assert!(
        err.contains("stream ended before tool-call arguments completed"),
        "{err}"
    );
    assert!(!ws.join("half.txt").exists());
    assert_eq!(
        cap.requests.lock().unwrap().len(),
        1,
        "interrupted stream is not silently retried as complete"
    );
}

#[tokio::test]
async fn llm_compaction_uses_summarizer_model_prompt_and_preserves_recent_messages() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    let (base, cap) = spawn_server(|_cap, body| async move {
        let serialized = serde_json::to_string(&body).unwrap();
        if serialized.contains("dedicated conversation summarizer") {
            assert!(
                body.get("tools").is_none(),
                "compaction request must be tool-free"
            );
            assert!(
                serialized.contains("Done and Working -- Do Not Redo"),
                "Mistral 5 compaction prompt must follow the summarizer model: {serialized}"
            );
            sse(vec![text_chunk(
                "<summary>\n## Goals\nKeep EXACT-FACT-98765 and /src/app.rs.\n</summary>",
                Some("stop"),
            )])
        } else {
            sse(vec![text_chunk("ack", Some("stop"))])
        }
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "small_model": "mistral/mistral-nano-5-0-2",
            "provider": {
                "local": { "protocol": "local_openai_chat", "baseURL": base, "context_window": 13334 },
                "mistral": { "baseURL": base, "apiKey": "x" }
            },
            "compaction": { "threshold": 10000, "preserve_recent_messages": 1, "max_summary_attempts": 2 }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths.clone(), ws.clone(), true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    engine
        .prompt(&s.id, "first request", None, None)
        .await
        .unwrap();
    let huge = format!("SECOND-REQUEST {}", "z".repeat(45_000));
    engine.prompt(&s.id, &huge, None, None).await.unwrap();

    let reqs = cap.requests.lock().unwrap();
    let summary_req = reqs
        .iter()
        .position(|r| {
            serde_json::to_string(r)
                .unwrap()
                .contains("dedicated conversation summarizer")
        })
        .expect("summary request sent");
    assert!(requests_contain(
        &reqs[summary_req],
        "Done and Working -- Do Not Redo"
    ));
    let main_after = reqs
        .get(summary_req + 1)
        .expect("main request after compaction");
    let main_text = serde_json::to_string(main_after).unwrap();
    assert!(
        main_text.contains("EXACT-FACT-98765"),
        "summary preserved exact fact"
    );
    assert!(
        main_text.contains("SECOND-REQUEST"),
        "recent user message preserved"
    );

    let messages = engine.get_or_load_messages(&s.id).unwrap();
    let compaction = messages
        .iter()
        .find(|m| m.parts.iter().any(|p| matches!(p, Part::Compaction { .. })));
    assert!(compaction.is_some(), "compaction boundary persisted");
    let text: String = compaction
        .unwrap()
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.contains("EXACT-FACT-98765"));
    assert!(text.contains("<compaction_summary>"));
}

fn requests_contain(body: &Value, needle: &str) -> bool {
    serde_json::to_string(body).is_ok_and(|s| s.contains(needle))
}

#[tokio::test]
async fn failed_compaction_keeps_previous_history_and_does_not_inject_invalid_summary() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    let (base, cap) = spawn_server(|_cap, body| async move {
        let serialized = serde_json::to_string(&body).unwrap();
        if serialized.contains("dedicated conversation summarizer") {
            // Reject: tool call emitted by summarizer rather than a summary.
            sse(vec![
                tool_call_chunk(0, "c", "bash", "{}", None),
                json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }),
            ])
        } else {
            sse(vec![text_chunk("ack", Some("stop"))])
        }
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base, "context_window": 13334 } },
            "compaction": { "threshold": 10000, "preserve_recent_messages": 1, "max_summary_attempts": 2 }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    engine.prompt(&s.id, "first", None, None).await.unwrap();
    let huge = format!("KEEP-OLD {}", "q".repeat(45_000));
    engine.prompt(&s.id, &huge, None, None).await.unwrap();
    let messages = engine.get_or_load_messages(&s.id).unwrap();
    assert!(
        !messages
            .iter()
            .any(|m| m.parts.iter().any(|p| matches!(p, Part::Compaction { .. }))),
        "invalid summary must not replace history"
    );
    assert!(messages.iter().any(|m| m.parts.iter().any(|p| matches!(
        p,
        Part::Text { text, .. } if text.contains("KEEP-OLD")
    ))));
    let reqs = cap.requests.lock().unwrap();
    let summarizer_attempts = reqs
        .iter()
        .filter(|r| {
            serde_json::to_string(r)
                .unwrap()
                .contains("dedicated conversation summarizer")
        })
        .count();
    assert!(summarizer_attempts >= 1);
}

#[tokio::test]
async fn subagents_spawn_wait_lifecycle_and_result_delivery() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    let parent_turns = Arc::new(AtomicUsize::new(0));
    let pt = Arc::clone(&parent_turns);
    let (base, cap) = spawn_server(move |_cap, body| {
        let pt = Arc::clone(&pt);
        async move {
            let serialized = serde_json::to_string(&body).unwrap();
            let is_child = serialized.contains("CHILD-TASK")
                && body["messages"]
                    .as_array()
                    .is_some_and(|m| !m.iter().any(|x| x["role"] == "assistant"));
            if is_child {
                tokio::time::sleep(Duration::from_millis(60)).await;
                return sse(vec![text_chunk("child result 42", Some("stop"))]);
            }
            let turn = pt.fetch_add(1, Ordering::SeqCst) + 1;
            if turn == 1 {
                sse(vec![
                    tool_call_chunk(
                        0,
                        "call_spawn",
                        "agents_spawn",
                        &json!({
                            "name": "researcher",
                            "instructions": "Return the computed answer.",
                            "message": "CHILD-TASK compute 42"
                        })
                        .to_string(),
                        None,
                    ),
                    json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }),
                ])
            } else if turn == 2 {
                sse(vec![
                    tool_call_chunk(
                        0,
                        "call_wait",
                        "wait",
                        &json!({ "timeout_ms": 2000 }).to_string(),
                        None,
                    ),
                    json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }),
                ])
            } else {
                sse(vec![text_chunk("ALL DONE child result 42", Some("stop"))])
            }
        }
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base } },
            "subagents": { "enabled": true, "max_depth": 2, "max_concurrent": 4, "children_wake_parent": false }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .unwrap();
    let parent = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    let reply = engine
        .prompt(&parent.id, "delegate and wait", None, None)
        .await
        .unwrap();
    let text: String = reply
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.contains("ALL DONE child result 42"), "{text}");
    assert_eq!(parent_turns.load(Ordering::SeqCst), 3);
    let children = engine.subagents.children_of(&parent.id);
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].name, "researcher");
    assert_eq!(children[0].path, "/root/researcher");
    assert_eq!(
        children[0].status,
        homecode_session::subagents::AgentStatus::Completed
    );
    assert_eq!(children[0].result.as_deref(), Some("child result 42"));
    let reqs = cap.requests.lock().unwrap();
    let last = serde_json::to_string(reqs.last().unwrap()).unwrap();
    assert!(last.contains("child result 42"), "{last}");
}

#[tokio::test]
async fn completed_child_wakes_idle_parent_automatically() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    let parent_turns = Arc::new(AtomicUsize::new(0));
    let pt = Arc::clone(&parent_turns);
    let (base, _cap) = spawn_server(move |_cap, body| {
        let pt = Arc::clone(&pt);
        async move {
            let serialized = serde_json::to_string(&body).unwrap();
            let is_child = serialized.contains("CHILD-TASK")
                && body["messages"]
                    .as_array()
                    .is_some_and(|m| !m.iter().any(|x| x["role"] == "assistant"));
            if is_child {
                tokio::time::sleep(Duration::from_millis(120)).await;
                return sse(vec![text_chunk("WAKE-RESULT-77", Some("stop"))]);
            }
            let turn = pt.fetch_add(1, Ordering::SeqCst) + 1;
            match turn {
                1 => sse(vec![
                    tool_call_chunk(
                        0,
                        "call_spawn",
                        "agents_spawn",
                        &json!({
                            "name": "worker",
                            "instructions": "Finish the task.",
                            "message": "CHILD-TASK finish"
                        })
                        .to_string(),
                        None,
                    ),
                    json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }),
                ]),
                2 => sse(vec![text_chunk("Started worker.", Some("stop"))]),
                _ => {
                    assert!(
                        serialized.contains("WAKE-RESULT-77"),
                        "wake prompt carries result: {serialized}"
                    );
                    sse(vec![text_chunk(
                        "Parent woke with WAKE-RESULT-77",
                        Some("stop"),
                    )])
                }
            }
        }
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base } },
            "subagents": { "enabled": true, "max_depth": 2, "max_concurrent": 4, "children_wake_parent": true }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .unwrap();
    let parent = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    engine
        .prompt(&parent.id, "spawn", None, None)
        .await
        .unwrap();
    let mut woke = false;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let messages = engine.get_or_load_messages(&parent.id).unwrap();
        if messages.iter().any(|m| {
            m.parts.iter().any(|p| {
                matches!(
                    p,
                    Part::Text { text, .. } if text.contains("Parent woke with WAKE-RESULT-77")
                )
            })
        }) {
            woke = true;
            break;
        }
    }
    assert!(woke, "idle parent must wake on child completion");
    assert!(parent_turns.load(Ordering::SeqCst) >= 3);
}

#[tokio::test]
async fn large_tool_output_is_saved_with_head_tail_and_path_for_engine_tools() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();
    let (base, cap) = spawn_server(|cap, _body| async move {
        let turn = cap.requests.lock().unwrap().len();
        if turn == 1 {
            let command = "printf 'FIRST-LINE\\n'; i=0; while [ \"$i\" -lt 100 ]; do echo \"mid-$i\"; i=$((i+1)); done; printf 'LAST-ERROR\\n'";
            sse(vec![
                tool_call_chunk(
                    0,
                    "call_long",
                    "bash",
                    &json!({"command": command, "description": "long output"}).to_string(),
                    None,
                ),
                json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }),
            ])
        } else {
            sse(vec![text_chunk("done", Some("stop"))])
        }
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base } },
            "large_output": { "max_output_tokens": 100, "model_visible_output_tokens": 60, "prune_visible_tokens": 50 }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths.clone(), ws, true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    engine.prompt(&s.id, "run long", None, None).await.unwrap();
    let messages = engine.get_or_load_messages(&s.id).unwrap();
    let tool_part = messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .find_map(|p| match p {
            Part::Tool { state, .. } if state.output.is_some() => Some(state),
            _ => None,
        })
        .expect("tool result");
    let output = tool_part.output.as_deref().unwrap();
    assert!(output.contains("FIRST-LINE"), "{output}");
    assert!(output.contains("LAST-ERROR"), "{output}");
    assert!(output.contains("<truncated-output>"));
    assert!(output.contains("characters omitted"));
    let path = tool_part
        .metadata
        .get("outputPath")
        .and_then(|v| v.as_str())
        .expect("outputPath metadata");
    assert!(output.contains(path));
    let saved = fs::read_to_string(path).expect("saved full output readable");
    assert!(saved.contains("mid-50"));
    assert!(saved.contains("LAST-ERROR"));
    let reqs = cap.requests.lock().unwrap();
    let second = serde_json::to_string(&reqs[1]).unwrap();
    assert!(
        second.contains("FIRST-LINE") && second.contains("LAST-ERROR"),
        "{second}"
    );
}

#[tokio::test]
async fn vision_capable_chat_sends_tool_images_with_guidance_and_limit() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("shot.png"), b"fake-png-bytes").unwrap();
    let (base, cap) = spawn_server(|cap, _body| async move {
        let turn = cap.requests.lock().unwrap().len();
        if turn == 1 {
            sse(vec![
                tool_call_chunk(
                    0,
                    "call_shot",
                    "read",
                    &json!({"filePath": "shot.png"}).to_string(),
                    None,
                ),
                json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }),
            ])
        } else {
            sse(vec![text_chunk("looked", Some("stop"))])
        }
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "mistral/mistral-5-nano",
            "provider": { "mistral": { "baseURL": base, "apiKey": "x" } }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    engine
        .prompt(&s.id, "inspect screenshot", None, None)
        .await
        .unwrap();
    let reqs = cap.requests.lock().unwrap();
    let body = serde_json::to_string(&reqs[1]).unwrap();
    assert!(
        body.contains("Visual_Verification"),
        "vision guidance injected"
    );
    assert!(body.contains("\"type\":\"image_url\""), "{body}");
    assert!(body.contains("data:image/png;base64,"));
}

#[tokio::test]
async fn text_only_model_gets_image_placeholder_no_vision_guidance_and_rejects_oversized_images() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("shot.png"), b"fake-png-bytes").unwrap();
    let (base, cap) = spawn_server(|cap, _body| async move {
        let turn = cap.requests.lock().unwrap().len();
        if turn == 1 {
            sse(vec![
                tool_call_chunk(0, "call_shot", "read", "{\"filePath\":\"shot.png\"}", None),
                json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }),
            ])
        } else {
            sse(vec![text_chunk("ok", Some("stop"))])
        }
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base } },
            "vision": { "enabled": true, "max_image_bytes": 8 }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths.clone(), ws, true)
        .await
        .unwrap();
    let s = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    engine
        .prompt(&s.id, "read image", None, None)
        .await
        .unwrap();
    let reqs = cap.requests.lock().unwrap();
    let second = serde_json::to_string(&reqs[1]).unwrap();
    assert!(!second.contains("Visual_Verification"));
    assert!(!second.contains("image_url"));
    assert!(second.contains("is too large"), "{second}");
    let messages = engine.get_or_load_messages(&s.id).unwrap();
    assert!(messages.iter().any(|m| m.parts.iter().any(|p| matches!(
        p,
        Part::Tool { tool, state, .. } if tool == "read"
            && state.status == ToolStateKind::Error
            && state.error.as_deref().is_some_and(|e| e.contains("too large"))
    ))));
}

#[tokio::test]
async fn subagent_depth_concurrency_limits_and_followup_messaging() {
    let tmp = tempdir().unwrap();
    let paths = test_paths(tmp.path());
    let ws = tmp.path().join("repo");
    let (base, _cap) = spawn_server(|_cap, body| async move {
        let serialized = serde_json::to_string(&body).unwrap();
        if serialized.contains("ACTUALLY-FOLLOW-UP-9") {
            sse(vec![text_chunk("follow result", Some("stop"))])
        } else {
            tokio::time::sleep(Duration::from_millis(80)).await;
            sse(vec![text_chunk("first result", Some("stop"))])
        }
    })
    .await;
    write_config(
        &paths,
        &ws,
        &json!({
            "model": "local/test",
            "provider": { "local": { "protocol": "local_openai_chat", "baseURL": base } },
            "subagents": { "enabled": true, "max_depth": 1, "max_concurrent": 1, "children_wake_parent": false }
        }),
    );
    let engine = SessionEngine::init_with_paths(paths, ws, true)
        .await
        .unwrap();
    let parent = engine
        .create_session(None, Some("build".into()), None, None)
        .unwrap();
    use homecode_tools::TaskRunner;
    let spawned = engine
        .spawn_agent(
            &parent.id,
            json!({"name": "a", "instructions": "Do work.", "message": "work"}),
        )
        .await
        .expect("first spawn");
    let child_id = spawned["session_id"].as_str().unwrap().to_string();

    let over_concurrency = engine
        .spawn_agent(
            &parent.id,
            json!({"name": "b", "instructions": "Do work.", "message": "work"}),
        )
        .await
        .unwrap_err();
    assert!(
        over_concurrency.contains("Concurrent subagent limit"),
        "{over_concurrency}"
    );

    let over_depth = engine
        .spawn_agent(
            &child_id,
            json!({"name": "grandchild", "instructions": "Do work.", "message": "work"}),
        )
        .await
        .unwrap_err();
    assert!(over_depth.contains("depth limit"), "{over_depth}");

    let waited = engine
        .wait_for_agents(&parent.id, Some(2000))
        .await
        .expect("wait");
    let waited_text = waited.to_string();
    assert!(waited_text.contains("first result"), "{waited_text}");
    assert_eq!(
        engine.subagents.get(&child_id).unwrap().status,
        homecode_session::subagents::AgentStatus::Completed
    );

    engine
        .send_agent_message(&parent.id, "a", "ACTUALLY-FOLLOW-UP-9")
        .await
        .expect("send follow-up");
    let mut final_result = None;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let record = engine.subagents.get(&child_id).unwrap();
        if record.status == homecode_session::subagents::AgentStatus::Completed
            && record.result.as_deref() == Some("follow result")
        {
            final_result = record.result;
            break;
        }
    }
    assert_eq!(final_result.as_deref(), Some("follow result"));
}
