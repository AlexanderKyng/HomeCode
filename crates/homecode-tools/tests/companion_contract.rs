use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use homecode_core::agent::AgentRegistry;
use homecode_core::bus::Bus;
use homecode_core::config::{CompanionConfig, Config};
use homecode_core::paths::AppPaths;
use homecode_core::permission::PermissionBroker;
use homecode_core::skill::SkillRegistry;
use homecode_storage::Store;
use homecode_tools::tools::grep::GrepTool;
use homecode_tools::{Companions, QuestionBroker, Tool, ToolContext, ToolRegistry};
use serde_json::{Value, json};
use tempfile::tempdir;

fn make_ctx(dir: &std::path::Path, companions: Companions, yolo: bool) -> ToolContext {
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
        session_id: "ses_contract_test".into(),
        message_id: "msg_contract_test".into(),
        call_id: "call_contract_1".into(),
        agent: "build".into(),
        workspace_dir: dir.to_path_buf(),
        worktree: dir.to_path_buf(),
        paths,
        config: Arc::new(cfg.clone()),
        agents: Arc::new(AgentRegistry::build(&cfg, dir, &[])),
        skills: Arc::new(SkillRegistry::default()),
        ruleset: Vec::new(),
        permissions: PermissionBroker::new(bus.clone(), yolo),
        questions: QuestionBroker::new(bus.clone()),
        bus,
        store: Store::open_in_memory().expect("in-memory sqlite"),
        companions,
        task_runner: None,
        cancel: None,
    }
}

#[tokio::test]
async fn homemem_real_binary_daemon_contract() {
    let candidates = [
        "/mnt/Core/Projects/homemem/target/release/homemem",
        "/mnt/Core/Projects/HomeCode/packages/homecode/dist/homecode-linux-x64/bin/homemem",
    ];
    let Some(bin_path) = candidates.iter().map(PathBuf::from).find(|p| p.is_file()) else {
        eprintln!("skipping homemem live binary contract test: binary not present on disk");
        return;
    };

    let tmp = tempdir().expect("tempdir");
    let private_dir = tmp.path().join("homemem_private");
    fs::create_dir_all(&private_dir).expect("private dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&private_dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    let db_path = private_dir.join("homemem-contract.sqlite3");
    let sock_path = private_dir.join("homemem-contract.sock");

    let hm_cfg = CompanionConfig {
        enabled: Some(true),
        command: vec![bin_path.display().to_string()],
        database: Some(db_path.display().to_string()),
        socket: Some(sock_path.display().to_string()),
        automatic: Some(false),
        token_budget: None,
        env: Default::default(),
    };

    let companions = Companions::detect(Some(&hm_cfg), None, tmp.path());
    assert!(companions.homemem.is_available());
    let ctx = make_ctx(tmp.path(), companions.clone(), true);
    let registry = ToolRegistry::with_builtins(&companions, false);
    let mem_tool = registry
        .get("memory")
        .expect("detected HomeMem should register the native memory tool");

    // 1. write via Unix socket daemon (auto-spawns `homemem serve`, verifies handshake + `scope`/`topic`)
    let write_out = mem_tool
        .execute(
            json!({
                "subtool": "write",
                "scope": "contract-suite",
                "topic": "ipc-check",
                "content": "Contract verification marker token: HOMEMEM_UNIX_OK_42"
            }),
            &ctx,
        )
        .await
        .expect("homemem write should succeed over Unix socket");
    let write_json: Value = serde_json::from_str(&write_out.output).expect("valid JSON");
    assert_eq!(write_json["stored"], json!(true));
    assert!(
        sock_path.exists(),
        "Unix daemon socket should have been created cleanly"
    );

    // 2. search scoped cleanly
    let search_out = mem_tool
        .execute(
            json!({
                "subtool": "search",
                "scope": "contract-suite",
                "query": "HOMEMEM_UNIX_OK_42",
                "limit": 5
            }),
            &ctx,
        )
        .await
        .expect("homemem search");
    let search_json: Value = serde_json::from_str(&search_out.output).expect("valid JSON");
    assert!(
        search_json["results"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "search must find the freshly written scoped observation: {search_json}"
    );

    // 3. policy_check forwards `command`, `tool_name`, `context`, and `scope`
    let policy_out = mem_tool
        .execute(
            json!({
                "subtool": "policy_check",
                "scope": "contract-suite",
                "tool_name": "bash",
                "command": "cargo test --workspace",
                "context": "contract check"
            }),
            &ctx,
        )
        .await
        .expect("policy_check");
    let policy_json: Value = serde_json::from_str(&policy_out.output).expect("valid JSON");
    assert!(policy_json.get("policies").is_some());

    let policy_evaluate = mem_tool
        .execute(
            json!({
                "subtool": "policy_evaluate",
                "scope": "contract-suite",
                "tool_name": "bash",
                "context": "native alias check"
            }),
            &ctx,
        )
        .await
        .expect("policy_evaluate alias");
    assert!(
        serde_json::from_str::<Value>(&policy_evaluate.output)
            .expect("valid JSON")
            .get("policies")
            .is_some()
    );

    let policy_list = mem_tool
        .execute(
            json!({ "subtool": "policies", "scope": "contract-suite" }),
            &ctx,
        )
        .await
        .expect("policies alias");
    assert!(
        serde_json::from_str::<Value>(&policy_list.output)
            .expect("valid JSON")
            .get("policies")
            .is_some()
    );

    let skill_list = mem_tool
        .execute(
            json!({ "subtool": "skills", "scope": "contract-suite" }),
            &ctx,
        )
        .await
        .expect("skills alias");
    assert!(
        serde_json::from_str::<Value>(&skill_list.output)
            .expect("valid JSON")
            .get("skills")
            .is_some()
    );

    // 4. status
    let status_out = mem_tool
        .execute(json!({ "subtool": "status" }), &ctx)
        .await
        .expect("status");
    let status_json: Value = serde_json::from_str(&status_out.output).expect("valid JSON");
    assert!(status_json.get("status").is_some());

    for subtool in ["ping", "version", "metrics"] {
        let out = mem_tool
            .execute(json!({ "subtool": subtool }), &ctx)
            .await
            .unwrap_or_else(|error| panic!("{subtool}: {error}"));
        let response: Value = serde_json::from_str(&out.output).expect("valid JSON");
        assert!(!response.is_null(), "{subtool} should return a result");
    }

    let observation = json!({
        "id": "homecode-native-observation-1",
        "occurred_at_ms": 1_800_000_000_000_i64,
        "sequence": 1,
        "stream": {
            "producer": "homecode-rust-contract",
            "workspace_id": "contract-suite",
            "session_id": "ses_contract_test"
        },
        "correlation_id": null,
        "kind": {
            "type": "explicit_memory_observed",
            "content": "Native observe operation marker",
            "scope": "contract-suite",
            "topic": "native-api",
            "author": "contract-test"
        }
    });
    let observe_out = mem_tool
        .execute(
            json!({ "subtool": "observe", "payload": observation }),
            &ctx,
        )
        .await
        .expect("observe");
    assert_eq!(
        serde_json::from_str::<Value>(&observe_out.output).expect("valid JSON")["ingested"],
        json!(1)
    );

    let recall_request = json!({
        "package": "homecode-contract",
        "package_version": "0.1.0",
        "diagnostic_fingerprint": "contract-fingerprint",
        "symbol": "MemoryTool",
        "token_budget": 128
    });
    let shadow_out = mem_tool
        .execute(
            json!({
                "subtool": "shadow",
                "payload": { "observations": [], "request": recall_request }
            }),
            &ctx,
        )
        .await
        .expect("shadow");
    assert!(
        serde_json::from_str::<Value>(&shadow_out.output)
            .expect("valid JSON")
            .get("retrieval")
            .is_some()
    );

    let recall_out = mem_tool
        .execute(
            json!({ "subtool": "recall", "payload": recall_request }),
            &ctx,
        )
        .await
        .expect("recall");
    assert!(
        serde_json::from_str::<Value>(&recall_out.output)
            .expect("valid JSON")
            .get("retrieval")
            .is_some()
    );

    let compile_out = mem_tool
        .execute(
            json!({ "subtool": "compile", "payload": { "full": true } }),
            &ctx,
        )
        .await
        .expect("compile");
    assert!(
        serde_json::from_str::<Value>(&compile_out.output)
            .expect("valid JSON")
            .get("episodes")
            .is_some()
    );

    let delete_id = write_json["observation_id"]
        .as_str()
        .expect("write returned observation id");
    let delete_out = mem_tool
        .execute(
            json!({ "subtool": "delete_observation", "payload": { "id": delete_id } }),
            &ctx,
        )
        .await
        .expect("delete_observation");
    assert_eq!(
        serde_json::from_str::<Value>(&delete_out.output).expect("valid JSON")["deleted"],
        json!(true)
    );

    let expire_out = mem_tool
        .execute(
            json!({
                "subtool": "expire_observations_before",
                "payload": { "cutoff_ms": 9_000_000_000_000_000_i64 }
            }),
            &ctx,
        )
        .await
        .expect("expire_observations_before");
    assert!(
        serde_json::from_str::<Value>(&expire_out.output)
            .expect("valid JSON")
            .get("deleted")
            .is_some()
    );

    // 5. Domain error (`write` with missing content) MUST surface directly from daemon without silent retry
    let domain_err = companions
        .homemem
        .request("write", json!({ "scope": "contract-suite" }))
        .await;
    assert!(
        domain_err.is_err(),
        "daemon RPC domain errors must propagate directly"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn homegrep_mcp_stdio_contract_and_disabled_fallback() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempdir().expect("tempdir");
    fs::write(
        tmp.path().join("alpha.rs"),
        "pub fn compute_widget() -> i32 { 7 }\n",
    )
    .unwrap();

    // Create an executable script named `homegrep-mcp` simulating the exact
    // `HomeGrep` MCP stdio server contract: a single `search` tool that
    // rejects neural modes when no embedding model is available (exercising
    // the hybrid→lexical degradation path).
    let mock_bin = tmp.path().join("homegrep-mcp");
    let call_log = tmp.path().join("mcp-calls.log");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys

log_path = {log_path:?}
argv = sys.argv[1:]
with open(log_path, "a") as f:
    f.write("ARGV:" + " ".join(argv) + "\n")

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    with open(log_path, "a") as f:
        f.write("METHOD:" + str(method) + "\n")
    if req_id is None:
        continue
    if method == "initialize":
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": "2024-11-05", "capabilities": {{"tools": {{}}}}, "serverInfo": {{"name": "homegrep-mcp", "version": "0.1.0"}}}}}}
    elif method == "tools/call":
        params = msg.get("params", {{}})
        tname = params.get("name")
        targs = params.get("arguments", {{}})
        if tname == "search":
            mode = targs.get("mode", "vector_primary")
            if mode in ("hybrid", "vector", "vector_primary"):
                resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{"isError": True, "content": [{{"type": "text", "text": "vector-primary, vector, or hybrid search requires a local embedding model and vector index"}}]}}}}
            else:
                resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{"structuredContent": {{"query": targs.get("query", ""), "mode": "lexical", "results": [{{"path": "alpha.rs", "symbol": "compute_widget", "kind": "function", "start_line": 1, "end_line": 1, "excerpt": "pub fn compute_widget() -> i32 {{ 7 }}", "exact_match": True, "retrieval_score": 12.5}}], "diagnostics": {{}}}}}}}}
        else:
            resp = {{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32601, "message": "unknown tool"}}}}
    else:
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
        log_path = call_log.display().to_string()
    );
    fs::write(&mock_bin, script).unwrap();
    let mut perms = fs::metadata(&mock_bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&mock_bin, perms).unwrap();

    let hg_cfg = CompanionConfig {
        enabled: Some(true),
        command: vec![mock_bin.display().to_string()],
        database: None,
        socket: None,
        automatic: Some(false),
        token_budget: None,
        env: Default::default(),
    };
    let companions = Companions::detect(None, Some(&hg_cfg), tmp.path());
    assert!(companions.homegrep.is_available());
    assert!(companions.homegrep.uses_homegrep_mcp_stdio());

    // YOLO context — the actual rollout configuration: hybrid HomeGrep
    // search is authorized in YOLO (user decision 2026-12-07), so the MCP
    // stdio contract must be exercised exactly as autonomous runs use it.
    let ctx = make_ctx(tmp.path(), companions, true);
    let grep = GrepTool;

    // 1. hybrid search routes through persistent `homegrep-mcp` `search`;
    //    the mock rejects neural modes so the lexical degradation must kick in
    let search_res = grep
        .execute(
            json!({ "query": "compute widget", "mode": "hybrid", "limit": 10 }),
            &ctx,
        )
        .await
        .expect("homegrep-mcp hybrid search");
    assert!(search_res.output.contains("alpha.rs"));
    assert!(search_res.output.contains("compute_widget"));
    assert_eq!(
        search_res.metadata.get("companion"),
        Some(&json!("homegrep"))
    );

    // 2. symbol inspection is not part of the real homegrep-mcp contract
    let sym_err = grep
        .execute(
            json!({ "query": "compute", "mode": "symbols", "path": "alpha.rs" }),
            &ctx,
        )
        .await;
    assert!(sym_err.is_err_and(|e| e.contains("`search` tool")));

    // Verify `initialize` happened only ONCE (persistent process reused across tool calls!)
    let logged = fs::read_to_string(&call_log).unwrap();
    let init_count = logged.lines().filter(|l| *l == "METHOD:initialize").count();
    assert_eq!(
        init_count, 1,
        "expected 1 warm MCP session, got log:\n{logged}"
    );

    // 3. When `config.homegrep.enabled = false`, built-in exact search runs without spawning HomeGrep
    let disabled_cfg = CompanionConfig {
        enabled: Some(false),
        command: vec![mock_bin.display().to_string()],
        database: None,
        socket: None,
        automatic: None,
        token_budget: None,
        env: Default::default(),
    };
    let disabled_companions = Companions::detect(None, Some(&disabled_cfg), tmp.path());
    assert!(!disabled_companions.homegrep.is_available());
    let disabled_ctx = make_ctx(tmp.path(), disabled_companions, true);
    let exact_res = grep
        .execute(
            json!({ "query": "compute_widget", "mode": "hybrid" }),
            &disabled_ctx,
        )
        .await
        .expect("disabled homegrep exact search");
    assert!(
        exact_res
            .output
            .contains("alpha.rs:1:pub fn compute_widget")
    );
}

/// Live headless verification against the real `homegrep-mcp` release binary,
/// including simultaneous rollouts: two independent workspaces spawn two
/// concurrent MCP server processes exactly as parallel GRPO rollouts would.
#[cfg(unix)]
#[tokio::test]
async fn homegrep_real_binary_mcp_headless_and_concurrent_rollouts() {
    let candidates = ["/mnt/Core/Projects/HomeGrep/target/release/homegrep-mcp"];
    let Some(bin_path) = candidates.iter().map(PathBuf::from).find(|p| p.is_file()) else {
        eprintln!("skipping homegrep live binary headless test: binary not present on disk");
        return;
    };

    let rollout = |bin: String, marker: String| async move {
        let tmp = tempdir().expect("tempdir");
        fs::create_dir_all(tmp.path().join("src")).expect("src dir");
        fs::write(
            tmp.path().join("src/widget.rs"),
            format!("pub fn compute_widget() -> i32 {{ {marker} }}\n"),
        )
        .expect("workspace file");

        let hg_cfg = CompanionConfig {
            enabled: Some(true),
            command: vec![bin],
            database: None,
            socket: None,
            automatic: Some(false),
            token_budget: None,
            env: Default::default(),
        };
        let companions = Companions::detect(None, Some(&hg_cfg), tmp.path());
        assert!(companions.homegrep.is_available());
        assert!(companions.homegrep.uses_homegrep_mcp_stdio());

        // YOLO context: the autonomous rollout configuration
        let ctx = make_ctx(tmp.path(), companions, true);
        let grep = GrepTool;
        let res = grep
            .execute(
                json!({ "query": "compute widget", "mode": "hybrid", "limit": 5 }),
                &ctx,
            )
            .await
            .expect("real homegrep-mcp hybrid search");
        assert_eq!(res.metadata.get("companion"), Some(&json!("homegrep")));
        (res.output, tmp)
    };

    // Two simultaneous rollouts on separate workspaces → two live MCP processes
    let (a, b) = tokio::join!(
        rollout(
            bin_path.display().to_string(),
            "HOMEGREP_LIVE_A_42".to_string()
        ),
        rollout(
            bin_path.display().to_string(),
            "HOMEGREP_LIVE_B_42".to_string()
        )
    );
    let (out_a, _keep_a) = a;
    let (out_b, _keep_b) = b;

    assert!(
        out_a.contains("widget.rs") && out_a.contains("compute_widget"),
        "rollout A must find its own symbol, got:\n{out_a}"
    );
    assert!(
        out_b.contains("widget.rs") && out_b.contains("compute_widget"),
        "rollout B must find its own symbol, got:\n{out_b}"
    );
}

/// Nominal hybrid search: with the Jina embedding model configured through
/// `CompanionConfig.env`, `homegrep-mcp` must answer hybrid requests with the
/// neural pipeline (response mode `hybrid`, vector candidates > 0) — the
/// lexical fallback must NOT kick in.
#[cfg(unix)]
#[tokio::test]
async fn homegrep_real_binary_hybrid_with_embedding_models() {
    let bin_candidates = ["/mnt/Core/Projects/HomeGrep/target/release/homegrep-mcp"];
    let Some(bin_path) = bin_candidates
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
    else {
        eprintln!("skipping homegrep live binary hybrid-models test: binary not present on disk");
        return;
    };
    let model_candidates = [
        "/mnt/Core/models/jinaai/jina-embeddings-v2-base-code",
        "/models/jina-embeddings-v2-base-code",
    ];
    let Some(model_dir) = model_candidates
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_dir())
    else {
        eprintln!("skipping homegrep hybrid-models test: Jina embedding model not present on disk");
        return;
    };

    let tmp = tempdir().expect("tempdir");
    fs::create_dir_all(tmp.path().join("src")).expect("src dir");
    fs::write(
        tmp.path().join("src/widget.rs"),
        "pub fn compute_widget() -> i32 { 7 }\n",
    )
    .expect("workspace file");

    let hg_cfg = CompanionConfig {
        enabled: Some(true),
        command: vec![bin_path.display().to_string()],
        database: None,
        socket: None,
        automatic: Some(false),
        token_budget: None,
        env: [
            (
                "HOMEGREP_JINA_MODEL_DIR".to_string(),
                model_dir.display().to_string(),
            ),
            (
                "HOMEGREP_CACHE_DIR".to_string(),
                tmp.path().join("homegrep-cache").display().to_string(),
            ),
        ]
        .into_iter()
        .collect(),
    };
    let companions = Companions::detect(None, Some(&hg_cfg), tmp.path());
    assert!(companions.homegrep.is_available());

    let response = companions
        .homegrep
        .request(
            "search.hybrid",
            json!({ "query": "compute widget", "limit": 5 }),
        )
        .await
        .expect("real homegrep-mcp hybrid search with models");

    assert_eq!(
        response.get("mode").and_then(Value::as_str),
        Some("hybrid"),
        "hybrid must be served by the neural pipeline, not the lexical fallback: {response}"
    );
    let diagnostics = response.get("diagnostics");
    let vector_candidates = diagnostics
        .and_then(|d| d.get("vector_candidates"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    assert!(
        vector_candidates > 0,
        "vector channel must have contributed candidates: {response}"
    );
    let results = response
        .get("results")
        .and_then(Value::as_array)
        .expect("SearchResponse results");
    assert!(
        results
            .iter()
            .any(|hit| hit.get("symbol").and_then(Value::as_str) == Some("compute_widget"))
    );
}
