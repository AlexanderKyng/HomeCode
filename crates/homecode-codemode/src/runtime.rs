use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use homecode_tools::{Tool, ToolContext, ToolOutput};
use rquickjs::{Context as JsContext, Function, Runtime as JsRuntime, Value as JsValue};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::runtime::Handle;
use tokio::sync::Semaphore;

use crate::catalog::{CatalogEntry, build_compact_signature, search_catalog};
use crate::trace::TraceLogger;

const MAX_TOOL_CALLS: usize = 32;
const MAX_NESTED_BYTES: usize = 48_000;
const MAX_AGGREGATE_BYTES: usize = 96_000;
const TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Deserialize)]
struct ExecuteArgs {
    code: String,
}

pub struct CodeModeExecuteTool {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    catalog: Vec<CatalogEntry>,
}

impl CodeModeExecuteTool {
    pub fn new(eligible_tools: Vec<Arc<dyn Tool>>) -> Self {
        let mut tools = BTreeMap::new();
        let mut catalog = Vec::new();
        for tool in eligible_tools {
            catalog.push(build_compact_signature(&tool));
            tools.insert(tool.id().to_string(), tool);
        }
        catalog.sort_by(|a, b| a.name.cmp(&b.name));
        Self { tools, catalog }
    }
}

#[async_trait]
impl Tool for CodeModeExecuteTool {
    fn id(&self) -> &'static str {
        "execute"
    }

    fn description(&self) -> String {
        let preview: Vec<String> = self
            .catalog
            .iter()
            .take(16)
            .map(|e| format!("{} // {}", e.signature, e.description))
            .collect();

        let extra = if self.catalog.len() > 16 {
            "\nCatalog excerpt only; call search({ query, limit, offset }) to discover more tools."
        } else {
            ""
        };

        format!(
            "Run one JavaScript program in HomeCode's confined Code Mode sandbox.\n\
            Local-LLM ergonomics:\n\
            - Calling `tools.<name>(args)` works BOTH with or without `await` (forgetting `await` will not fail).\n\
            - Use `parallel([() => tools.read(...), () => tools.grep(...)])` or `Promise.all(...)` for concurrent reads; mutations serialize safely.\n\
            - Use `return ...;` to return a compact JSON result (or evaluate an expression).\n\n\
            Available tools:\n{}{extra}",
            preview.join("\n")
        )
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": "JavaScript program body (supports top-level return, await, parallel([...]), search({query}), console.log)"
                }
            },
            "required": ["code"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        let params: ExecuteArgs = serde_json::from_value(args)
            .map_err(|e| format!("Expected `{{\"code\": \"...\"}}`: {e}"))?;

        let tools = self.tools.clone();
        let catalog = self.catalog.clone();
        let ctx_owned = ctx.clone();
        let handle = Handle::current();
        let code = params.code.clone();

        let mut trace = TraceLogger::new(
            &ctx.paths.data,
            &ctx.session_id,
            &ctx.message_id,
            &ctx.call_id,
        );
        let mut start_fields = Map::new();
        start_fields.insert("program".into(), json!(code));
        trace.write("execution_started", start_fields);

        let execution_id = trace.execution_id.clone();

        let output = tokio::task::spawn_blocking(move || {
            run_sandboxed_js(handle, tools, catalog, ctx_owned, &code, &mut trace)
        })
        .await
        .map_err(|e| format!("Code Mode worker panicked: {e}"))??;

        let mut final_val = json!({
            "executionID": execution_id,
            "result": output,
        });
        let mut final_text =
            serde_json::to_string_pretty(&final_val).unwrap_or_else(|_| output.to_string());

        if final_text.len() > MAX_AGGREGATE_BYTES {
            let trimmed_preview: String = serde_json::to_string(&output)
                .unwrap_or_default()
                .chars()
                .take(MAX_AGGREGATE_BYTES / 2)
                .collect();
            final_val = json!({
                "executionID": execution_id,
                "truncated": true,
                "truncatedAtBytes": MAX_AGGREGATE_BYTES,
                "result": {
                    "ok": output.get("ok").cloned().unwrap_or(json!(true)),
                    "preview": trimmed_preview,
                    "logs": output.get("logs").cloned().unwrap_or_else(|| json!([])),
                    "toolCalls": output.get("toolCalls").cloned().unwrap_or(json!(0)),
                },
            });
            final_text =
                serde_json::to_string_pretty(&final_val).unwrap_or_else(|_| final_val.to_string());
        }

        let mut metadata = BTreeMap::new();
        metadata.insert("codeModeExecutionID".into(), json!(execution_id));

        Ok(ToolOutput {
            title: "Code Mode execution".into(),
            output: final_text,
            metadata,
            ..Default::default()
        })
    }
}

fn run_sandboxed_js(
    handle: Handle,
    tools: BTreeMap<String, Arc<dyn Tool>>,
    catalog: Vec<CatalogEntry>,
    ctx: ToolContext,
    code: &str,
    trace: &mut TraceLogger,
) -> Result<Value, String> {
    let rt = JsRuntime::new().map_err(|e| format!("Failed to init QuickJS runtime: {e}"))?;
    rt.set_memory_limit(64 * 1024 * 1024);
    rt.set_max_stack_size(512 * 1024);

    let timed_out = Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    let timed_out_flag = Arc::clone(&timed_out);
    rt.set_interrupt_handler(Some(Box::new(move || {
        if start.elapsed() > Duration::from_secs(TIMEOUT_SECS) {
            timed_out_flag.store(true, Ordering::Relaxed);
            true
        } else {
            false
        }
    })));

    let js_ctx = JsContext::full(&rt).map_err(|e| format!("Failed to create JS context: {e}"))?;
    let call_count = Arc::new(AtomicUsize::new(0));
    let mutation_sem = Arc::new(Semaphore::new(1));
    let logs: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));

    let resolved_box = Arc::new(std::sync::Mutex::new(None::<Result<String, String>>));
    let box_clone = Arc::clone(&resolved_box);
    let timed_out_js = Arc::clone(&timed_out);

    let setup_res: Result<(), String> = js_ctx.with(|qctx| {
        let globals = qctx.globals();

        // Expose `console.log`
        let logs_ref = Arc::clone(&logs);
        let log_fn = Function::new(qctx.clone(), move |msg: String| {
            if let Ok(mut g) = logs_ref.lock()
                && g.len() < 128
            {
                g.push(msg);
            }
        })
        .map_err(|e| e.to_string())?;
        let console_obj = rquickjs::Object::new(qctx.clone()).map_err(|e| e.to_string())?;
        console_obj.set("log", log_fn).map_err(|e| e.to_string())?;
        globals.set("console", console_obj).map_err(|e| e.to_string())?;

        // Expose `search({ query, limit, offset })`
        let catalog_search = catalog.clone();
        let search_fn = Function::new(qctx.clone(), move |raw_json: String| -> String {
            let v: Value = serde_json::from_str(&raw_json).unwrap_or(Value::Null);
            let query = v.get("query").and_then(Value::as_str).unwrap_or("");
            let limit = v.get("limit").and_then(Value::as_u64).unwrap_or(16) as usize;
            let offset = v.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let hits = search_catalog(&catalog_search, query, limit, offset);
            serde_json::to_string(&hits).unwrap_or_else(|_| "[]".into())
        })
        .map_err(|e| e.to_string())?;
        globals.set("__hc_search", search_fn).map_err(|e| e.to_string())?;

        // Expose `__hc_invoke(toolName, argsJson)` bridge
        let tools_map = tools.clone();
        let catalog_ref = catalog.clone();
        let ctx_ref = ctx.clone();
        let handle_ref = handle.clone();
        let count_ref = Arc::clone(&call_count);
        let mut_sem = Arc::clone(&mutation_sem);

        let invoke_fn = Function::new(
            qctx.clone(),
            move |tool_name: String, args_json: String| -> String {
                let n = count_ref.fetch_add(1, Ordering::SeqCst) + 1;
                if n > MAX_TOOL_CALLS {
                    return json!({
                        "ok": false,
                        "error": format!("Tool call limit exceeded ({MAX_TOOL_CALLS} calls max)")
                    })
                    .to_string();
                }
                let Some(tool) = tools_map.get(&tool_name) else {
                    let hint = crate::catalog::closest_tool_name(&catalog_ref, &tool_name)
                        .map(|c| format!(" Did you mean `tools.{c}`?"))
                        .unwrap_or_default();
                    return json!({
                        "ok": false,
                        "error": format!("Unknown tool '{tool_name}'.{hint} Call search({{ query: \"{tool_name}\" }}) to list valid tools.")
                    })
                    .to_string();
                };

                let parsed_args: Value = match serde_json::from_str(&args_json) {
                    Ok(v) => v,
                    Err(e) => {
                        return json!({ "ok": false, "error": format!("Invalid JSON args: {e}") })
                            .to_string();
                    }
                };

                let mutating = matches!(
                    tool_name.as_str(),
                    "edit" | "write" | "apply_patch" | "bash"
                );
                let tool_clone = Arc::clone(tool);
                let mut child_ctx = ctx_owned_for_nested(&ctx_ref, n);
                let sem_clone = Arc::clone(&mut_sem);
                let parent_call_id = ctx_ref.call_id.clone();

                let timeout_flag = Arc::clone(&timed_out_js);
                let tool_name_async = tool_name.clone();
                let exec_res = handle_ref.block_on(async move {
                    let _permit = if mutating {
                        Some(sem_clone.acquire().await.ok())
                    } else {
                        None
                    };
                    child_ctx.call_id = format!("{parent_call_id}:{n}");
                    match tokio::time::timeout(
                        Duration::from_secs(TIMEOUT_SECS),
                        tool_clone.execute(parsed_args, &child_ctx),
                    )
                    .await
                    {
                        Ok(res) => res,
                        Err(_) => {
                            timeout_flag.store(true, Ordering::Relaxed);
                            Err(format!(
                                "Nested tool '{tool_name_async}' timed out after {TIMEOUT_SECS}s"
                            ))
                        }
                    }
                });

                match exec_res {
                    Ok(out) => {
                        let mut output_str = out.output;
                        let mut truncated = false;
                        if output_str.len() > MAX_NESTED_BYTES {
                            output_str = format!(
                                "{} [nested tool output truncated]",
                                output_str.chars().take(36_000).collect::<String>()
                            );
                            truncated = true;
                        }
                        json!({
                            "ok": true,
                            "title": out.title,
                            "output": output_str,
                            "metadata": out.metadata,
                            "truncated": truncated,
                        })
                        .to_string()
                    }
                    Err(err) => {
                        let sig = catalog_ref
                            .iter()
                            .find(|c| c.name == tool_name)
                            .map(|c| c.signature.as_str())
                            .unwrap_or("");
                        json!({
                            "ok": false,
                            "error": err,
                            "expectedSignature": sig,
                        })
                        .to_string()
                    }
                }
            },
        )
        .map_err(|e| e.to_string())?;
        globals.set("__hc_invoke", invoke_fn).map_err(|e| e.to_string())?;

        // Build JS `tools`, `search`, `parallel`, `batch` shims
        let tool_names_json =
            serde_json::to_string(&tools.keys().collect::<Vec<_>>()).unwrap_or_else(|_| "[]".into());
        let prelude = format!(
            r#"
            const __origLog = console.log;
            console.log = (...args) => __origLog(args.map(a => typeof a === 'string' ? a : JSON.stringify(a)).join(' '));
            const search = (opts) => JSON.parse(__hc_search(JSON.stringify(opts || {{}})));
            const __toolsTarget = {{ search }};
            for (const __name of {tool_names_json}) {{
                __toolsTarget[__name] = (args) => {{
                    const res = JSON.parse(__hc_invoke(__name, JSON.stringify(args || {{}})));
                    if (!res.ok) {{
                        const hint = res.expectedSignature ? ` (Expected: ${{res.expectedSignature}})` : '';
                        throw new Error((res.error || 'Tool failed') + hint);
                    }}
                    return res;
                }};
            }}
            const tools = new Proxy(__toolsTarget, {{
                get(target, prop) {{
                    if (typeof prop === 'string' && !(prop in target) && prop !== 'then') {{
                        return (args) => {{
                            const res = JSON.parse(__hc_invoke(prop, JSON.stringify(args || {{}})));
                            throw new Error(res.error || `Unknown tool '${{prop}}'`);
                        }};
                    }}
                    return target[prop];
                }}
            }});
            const parallel = (tasks) => {{
                if (!Array.isArray(tasks)) throw new Error('parallel expects an array of functions or values');
                return tasks.map(t => typeof t === 'function' ? t() : t);
            }};
            const batch = (obj) => {{
                if (!obj || typeof obj !== 'object') throw new Error('batch expects an object');
                const out = {{}};
                for (const [k, v] of Object.entries(obj)) {{
                    out[k] = typeof v === 'function' ? v() : v;
                }}
                return out;
            }};
            "#
        );
        qctx.eval::<(), _>(prelude).map_err(|e| format!("Prelude error: {e}"))?;

        let resolve_fn = Function::new(qctx.clone(), move |ok: bool, payload: String| {
            if let Ok(mut slot) = box_clone.lock() {
                *slot = Some(if ok { Ok(payload) } else { Err(payload) });
            }
        })
        .map_err(|e| e.to_string())?;
        globals
            .set("__hc_resolve", resolve_fn)
            .map_err(|e| e.to_string())?;

        let prepared_code = prepare_program_body(code);
        let wrapped = format!("(async () => {{\n{prepared_code}\n}})()");
        let promise_val: JsValue = qctx
            .eval(wrapped)
            .map_err(|e| format_quickjs_error(&qctx, e))?;

        let then_attach: Function = qctx
            .eval(
                "(p) => Promise.resolve(p).then(\
                    v => __hc_resolve(true, JSON.stringify(v === undefined ? null : v)),\
                    e => __hc_resolve(false, e && e.message ? String(e.message) : String(e))\
                )",
            )
            .map_err(|e| e.to_string())?;
        then_attach
            .call::<_, ()>((promise_val,))
            .map_err(|e| e.to_string())
    });

    let result_json_str: Result<String, String> = match setup_res {
        Err(e) => Err(e),
        Ok(()) => {
            let mut job_err = None;
            while rt.is_job_pending() {
                if let Err(e) = rt.execute_pending_job() {
                    job_err = Some(format!("Async job error: {e:?}"));
                    break;
                }
            }
            if let Some(e) = job_err {
                Err(e)
            } else {
                resolved_box
                    .lock()
                    .ok()
                    .and_then(|mut g| g.take())
                    .unwrap_or_else(|| Err("Code Mode program did not settle".into()))
            }
        }
    };

    if timed_out.load(Ordering::Relaxed) {
        let mut f = Map::new();
        f.insert("error".into(), json!("TimeoutExceeded (60s)"));
        trace.write("execution_failed", f);
        return Err("Code Mode execution timed out after 60s".into());
    }

    let collected_logs = logs.lock().map(|g| g.clone()).unwrap_or_default();

    match result_json_str {
        Ok(json_str) => {
            let val: Value = serde_json::from_str(&json_str).unwrap_or(Value::String(json_str));
            let mut f = Map::new();
            f.insert("ok".into(), json!(true));
            f.insert(
                "toolCalls".into(),
                json!(call_count.load(Ordering::Relaxed)),
            );
            f.insert("logs".into(), json!(collected_logs));
            trace.write("aggregate_returned", f);
            Ok(json!({
                "ok": true,
                "value": val,
                "logs": collected_logs,
                "toolCalls": call_count.load(Ordering::Relaxed),
            }))
        }
        Err(err) => {
            let mut f = Map::new();
            f.insert("error".into(), json!(err));
            f.insert("logs".into(), json!(collected_logs));
            trace.write("execution_failed", f);
            Ok(json!({
                "ok": false,
                "error": err,
                "logs": collected_logs,
                "toolCalls": call_count.load(Ordering::Relaxed),
            }))
        }
    }
}

fn prepare_program_body(code: &str) -> String {
    let trimmed = code.trim();
    if trimmed.is_empty() || trimmed.contains("return ") || trimmed.contains("return;") {
        return code.to_string();
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    let Some(last_idx) = lines
        .iter()
        .rposition(|l| !l.trim().is_empty() && !l.trim_start().starts_with("//"))
    else {
        return code.to_string();
    };
    let last_trim = lines[last_idx].trim().trim_end_matches(';').trim();
    let non_expr_prefixes = [
        "const ",
        "let ",
        "var ",
        "function ",
        "async function",
        "class ",
        "for ",
        "for(",
        "while ",
        "while(",
        "if ",
        "if(",
        "try",
        "catch",
        "finally",
        "switch",
        "throw ",
    ];
    if last_trim.is_empty()
        || last_trim.ends_with('{')
        || last_trim.ends_with('}')
        || non_expr_prefixes.iter().any(|p| last_trim.starts_with(p))
    {
        return code.to_string();
    }
    let mut out = lines[..last_idx].join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&format!("return ({last_trim});"));
    out
}

fn ctx_owned_for_nested(base: &ToolContext, order: usize) -> ToolContext {
    let mut c = base.clone();
    c.call_id = format!("{}:{order}", base.call_id);
    c
}

fn format_quickjs_error<'js>(ctx: &rquickjs::Ctx<'js>, err: rquickjs::Error) -> String {
    if let rquickjs::Error::Exception = err {
        let exc = ctx.catch();
        if let Some(obj) = exc.as_object()
            && let Ok(msg) = obj.get::<_, String>("message")
        {
            return format!("JavaScript error: {msg}");
        }
        return format!("JavaScript exception: {exc:?}");
    }
    format!("JavaScript error: {err}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use homecode_core::agent::AgentRegistry;
    use homecode_core::bus::Bus;
    use homecode_core::config::Config;
    use homecode_core::paths::AppPaths;
    use homecode_core::permission::PermissionBroker;
    use homecode_core::skill::SkillRegistry;
    use homecode_storage::Store;
    use homecode_tools::{Companions, QuestionBroker, ToolRegistry};
    use tempfile::tempdir;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn executes_sync_and_await_tool_calls_with_parallel_helper() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello world").unwrap();

        let paths = AppPaths {
            data: dir.path().join("data"),
            config: dir.path().join("cfg"),
            cache: dir.path().join("cache"),
            state: dir.path().join("state"),
            log: dir.path().join("log"),
            repos: dir.path().join("repos"),
        };
        let cfg = Arc::new(Config::default());
        let companions = Companions::detect(None, None, dir.path());
        let reg = ToolRegistry::with_builtins(&companions, false);
        let exec_tool = CodeModeExecuteTool::new(reg.all());

        let bus = Bus::default();
        let ctx = ToolContext {
            session_id: "ses_test".into(),
            message_id: "msg_test".into(),
            call_id: "call_1".into(),
            agent: "build".into(),
            workspace_dir: dir.path().to_path_buf(),
            worktree: dir.path().to_path_buf(),
            paths,
            agents: Arc::new(AgentRegistry::build(&cfg, dir.path(), &[])),
            skills: Arc::new(SkillRegistry::default()),
            config: cfg,
            ruleset: vec![],
            permissions: PermissionBroker::new(bus.clone(), true),
            questions: QuestionBroker::new(bus.clone()),
            bus,
            store: Store::open_in_memory().unwrap(),
            companions,
            task_runner: None,
            cancel: None,
        };

        // Mixes non-awaited `tools.read(...)` and `parallel([...])` as local LLMs often do.
        let out = exec_tool
            .execute(
                json!({
                    "code": r#"
                        const r1 = tools.read({ filePath: "a.txt" });
                        const r2 = await tools.read({ filePath: "a.txt" });
                        const batch = parallel([() => tools.read({ filePath: "a.txt" })]);
                        return { hasA: r1.output.includes("hello world"), same: r1.output === r2.output, count: batch.length };
                    "#
                }),
                &ctx,
            )
            .await
            .unwrap();

        assert!(out.output.contains("\"hasA\": true"));
        assert!(out.output.contains("\"same\": true"));
        assert!(out.output.contains("\"count\": 1"));
    }
}
