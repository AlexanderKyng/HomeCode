//! Live checks for the built-in web tools, exercised through the real registry.
//!
//! `webfetch` only needs public network access. `websearch` needs a SearXNG
//! instance on its default `127.0.0.1:8899`, which these tests provide with a
//! throwaway mock, or a configured `EXA_API_KEY`. Both are `#[ignore]`d so the
//! suite stays offline:
//!
//! ```text
//! cargo test -p homecode-tools --test web_tools_contract -- --ignored --nocapture
//! ```

use std::fs;
use std::sync::Arc;

use homecode_core::agent::AgentRegistry;
use homecode_core::bus::Bus;
use homecode_core::config::Config;
use homecode_core::paths::AppPaths;
use homecode_core::permission::{PermissionBroker, Rule};
use homecode_core::skill::SkillRegistry;
use homecode_storage::Store;
use homecode_tools::{Companions, QuestionBroker, ToolContext, ToolRegistry};
use serde_json::json;
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Grants `permission` for every pattern so the tool never blocks on a prompt.
fn ctx_allowing(dir: &std::path::Path, permission: &str) -> ToolContext {
    let paths = AppPaths {
        data: dir.join("data"),
        config: dir.join("cfg"),
        cache: dir.join("cache"),
        state: dir.join("state"),
        log: dir.join("log"),
        repos: dir.join("repos"),
    };
    let _ = fs::create_dir_all(&paths.data);
    let bus = Bus::new(64);
    let cfg = Config::default();
    ToolContext {
        session_id: "ses_web_tools".into(),
        message_id: "msg_web_tools".into(),
        call_id: "call_web_tools".into(),
        agent: "build".into(),
        workspace_dir: dir.to_path_buf(),
        worktree: dir.to_path_buf(),
        paths,
        config: Arc::new(cfg.clone()),
        agents: Arc::new(AgentRegistry::build(&cfg, dir, &[])),
        skills: Arc::new(SkillRegistry::default()),
        ruleset: vec![Rule {
            permission: permission.to_string(),
            pattern: "*".to_string(),
            action: homecode_core::permission::Action::Allow,
        }],
        permissions: PermissionBroker::new(bus.clone(), false),
        questions: QuestionBroker::new(bus.clone()),
        bus,
        store: Store::open_in_memory().expect("in-memory sqlite"),
        companions: Companions::detect(None, None, dir),
        task_runner: None,
        cancel: None,
    }
}

#[tokio::test]
#[ignore = "requires public network access"]
async fn webfetch_fetches_a_public_page_through_the_registry() {
    let tmp = tempdir().expect("tempdir");
    let companions = Companions::detect(None, None, tmp.path());
    let registry = ToolRegistry::with_builtins(&companions, false);
    let tool = registry.get("webfetch").expect("webfetch is a builtin");
    let ctx = ctx_allowing(tmp.path(), "webfetch");

    let out = tool
        .execute(
            json!({ "url": "https://example.com", "maxCharacters": 4000 }),
            &ctx,
        )
        .await
        .expect("webfetch against a public page");

    assert!(
        out.output.contains("Example Domain"),
        "extracted content should contain the page heading, got: {}",
        out.output
    );
}

#[tokio::test]
#[ignore = "binds the default SearXNG port 127.0.0.1:8899"]
async fn websearch_queries_the_default_searxng_and_returns_hits() {
    let Ok(listener) = tokio::net::TcpListener::bind("127.0.0.1:8899").await else {
        eprintln!("skipping: 127.0.0.1:8899 is already in use");
        return;
    };
    let mock = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept search request");
        let mut reader = BufReader::new(stream);
        let mut request = String::new();
        loop {
            let mut line = String::new();
            reader
                .read_line(&mut line)
                .await
                .expect("read request line");
            if line == "\r\n" || line.is_empty() {
                break;
            }
            request.push_str(&line);
        }
        let body = r#"{"results":[{"title":"Rust","url":"https://www.rust-lang.org/","content":"Systems language"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        reader
            .into_inner()
            .write_all(response.as_bytes())
            .await
            .expect("write mock response");
        request
    });

    let tmp = tempdir().expect("tempdir");
    let companions = Companions::detect(None, None, tmp.path());
    let registry = ToolRegistry::with_builtins(&companions, false);
    let tool = registry.get("websearch").expect("websearch is a builtin");
    let ctx = ctx_allowing(tmp.path(), "websearch");

    let out = tool
        .execute(json!({ "query": "Rust", "numResults": 5 }), &ctx)
        .await
        .expect("websearch against the mock SearXNG");

    assert!(
        out.output.contains("https://www.rust-lang.org/"),
        "search output should carry the hit URL, got: {}",
        out.output
    );
    assert_eq!(
        out.metadata.get("provider"),
        Some(&json!("searxng")),
        "the provider that answered must be reported"
    );
    let request = mock.await.expect("mock search task");
    assert!(
        request.starts_with("GET /search?"),
        "got request: {request}"
    );
}
