use std::fs;
use std::path::Path;

use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::post;
use axum::{Json, Router};
use futures::stream;
use homecode_core::ir::{ModelRef, Part};
use homecode_core::paths::AppPaths;
use homecode_session::SessionEngine;
use homecode_storage::Store;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::net::TcpListener;

fn setup_ts_project_and_session(db_path: &Path, worktree: &Path) -> (String, String) {
    let conn = Connection::open(db_path).expect("open db");
    conn.execute_batch(
        r#"
        PRAGMA journal_mode = WAL;
        PRAGMA foreign_keys = ON;
        CREATE TABLE project (
            id text PRIMARY KEY, worktree text NOT NULL, vcs text, name text,
            icon_url text, icon_color text, time_created integer NOT NULL,
            time_updated integer NOT NULL, time_initialized integer,
            sandboxes text NOT NULL, commands text, icon_url_override text
        );
        CREATE TABLE session (
            id text PRIMARY KEY, project_id text NOT NULL, parent_id text, slug text NOT NULL,
            directory text NOT NULL, title text NOT NULL, version text NOT NULL, share_url text,
            summary_additions integer, summary_deletions integer, summary_files integer,
            summary_diffs text, revert text, permission text, time_created integer NOT NULL,
            time_updated integer NOT NULL, time_compacting integer, time_archived integer,
            workspace_id text, path text, agent text, model text,
            cost real DEFAULT 0 NOT NULL, tokens_input integer DEFAULT 0 NOT NULL,
            tokens_output integer DEFAULT 0 NOT NULL, tokens_reasoning integer DEFAULT 0 NOT NULL,
            tokens_cache_read integer DEFAULT 0 NOT NULL, tokens_cache_write integer DEFAULT 0 NOT NULL,
            FOREIGN KEY (project_id) REFERENCES project(id) ON DELETE CASCADE
        );
        CREATE TABLE message (
            id text PRIMARY KEY, session_id text NOT NULL, time_created integer NOT NULL,
            time_updated integer NOT NULL, data text NOT NULL,
            FOREIGN KEY (session_id) REFERENCES session(id) ON DELETE CASCADE
        );
        CREATE TABLE part (
            id text PRIMARY KEY, message_id text NOT NULL, session_id text NOT NULL,
            time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL,
            FOREIGN KEY (message_id) REFERENCES message(id) ON DELETE CASCADE
        );
        CREATE TABLE todo (
            session_id text NOT NULL, content text NOT NULL, status text NOT NULL,
            priority text NOT NULL, position integer NOT NULL, time_created integer NOT NULL,
            time_updated integer NOT NULL, PRIMARY KEY (session_id, position),
            FOREIGN KEY (session_id) REFERENCES session(id) ON DELETE CASCADE
        );
        CREATE TABLE permission (
            project_id text PRIMARY KEY, time_created integer NOT NULL,
            time_updated integer NOT NULL, data text NOT NULL,
            FOREIGN KEY (project_id) REFERENCES project(id) ON DELETE CASCADE
        );
        "#,
    )
    .unwrap();

    let ts = 1_780_000_000_000i64;
    let project_id = "466e025cfa82623bc86537a4bea7e27e9fa72948".to_string();
    let session_id = "ses_ts_resume_001".to_string();
    let wt_canon = fs::canonicalize(worktree).unwrap();
    let wt_str = wt_canon.display().to_string();

    conn.execute(
        "INSERT INTO project (id, worktree, vcs, name, time_created, time_updated, sandboxes)
         VALUES (?1, ?2, 'git', 'HomeCode', ?3, ?3, ?4)",
        params![
            project_id,
            wt_str,
            ts,
            json!(["/tmp/preserved-sandbox"]).to_string(),
        ],
    )
    .unwrap();

    conn.execute(
        "INSERT INTO session (id, project_id, slug, directory, title, version, agent, model, time_created, time_updated)
         VALUES (?1, ?2, 'ts-resume', ?3, 'Prior TS Session', '0.0.0-ts', 'build', ?4, ?5, ?5)",
        params![
            session_id,
            project_id,
            wt_str,
            json!({ "id": "gpt-5", "providerID": "openai" }).to_string(),
            ts,
        ],
    )
    .unwrap();

    conn.execute(
        "INSERT INTO message (id, session_id, time_created, time_updated, data)
         VALUES ('msg_ts_u1', ?1, ?2, ?2, ?3)",
        params![
            session_id,
            ts + 1,
            json!({
                "role": "user",
                "time": { "created": ts + 1 },
                "agent": "build",
                "model": { "providerID": "openai", "modelID": "gpt-5" },
                "tools": { "bash": true }
            })
            .to_string(),
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
         VALUES ('prt_ts_u1', 'msg_ts_u1', ?1, ?2, ?2, ?3)",
        params![
            session_id,
            ts + 1,
            json!({ "type": "text", "text": "Initial TS question" }).to_string(),
        ],
    )
    .unwrap();

    conn.execute(
        "INSERT INTO message (id, session_id, time_created, time_updated, data)
         VALUES ('msg_ts_a1', ?1, ?2, ?2, ?3)",
        params![
            session_id,
            ts + 2,
            json!({
                "role": "assistant",
                "time": { "created": ts + 2, "completed": ts + 10 },
                "parentID": "msg_ts_u1",
                "providerID": "openai",
                "modelID": "gpt-5",
                "agent": "build",
                "mode": "build",
                "path": { "cwd": wt_str, "root": wt_str },
                "cost": 0.05,
                "tokens": { "input": 20, "output": 10, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
                "finish": "stop"
            })
            .to_string(),
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
         VALUES ('prt_ts_a1', 'msg_ts_a1', ?1, ?2, ?2, ?3)",
        params![
            session_id,
            ts + 2,
            json!({ "type": "text", "text": "Initial TS answer" }).to_string(),
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
         VALUES ('prt_ts_a1_snap', 'msg_ts_a1', ?1, ?2, ?2, ?3)",
        params![
            session_id,
            ts + 3,
            json!({ "type": "snapshot", "snapshot": "ts_snap_hash" }).to_string(),
        ],
    )
    .unwrap();

    (project_id, session_id)
}

#[tokio::test]
async fn resumes_ts_session_cleanly_preserving_prior_history_and_project_id() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("workspace");
    fs::create_dir_all(ws.join(".git")).unwrap();

    let paths = AppPaths {
        data: dir.path().join("data"),
        config: dir.path().join("config"),
        cache: dir.path().join("cache"),
        state: dir.path().join("state"),
        log: dir.path().join("log"),
        repos: dir.path().join("repos"),
    };
    fs::create_dir_all(&paths.data).unwrap();
    fs::create_dir_all(&paths.config).unwrap();

    let db_path = paths.database_path();
    let (ts_project_id, ts_session_id) = setup_ts_project_and_session(&db_path, &ws);

    let app = Router::new().route(
        "/v1/responses",
        post(|Json(body): Json<Value>| async move {
            // Confirm TS history was replayed to the LLM when resuming!
            let serialized = serde_json::to_string(&body).unwrap();
            assert!(
                serialized.contains("Initial TS question")
                    && serialized.contains("Initial TS answer"),
                "resumed prompt must include historical TS conversation: {serialized}"
            );
            let s = stream::iter([
                Ok::<Event, std::convert::Infallible>(
                    Event::default()
                        .data(json!({ "type": "response.output_text.delta", "delta": "Resumed cleanly in Rust!" }).to_string()),
                ),
                Ok(Event::default().data(
                    json!({
                        "type": "response.completed",
                        "response": { "status": "completed", "usage": { "input_tokens": 50, "output_tokens": 12 } }
                    })
                    .to_string(),
                )),
            ]);
            Sse::new(s).keep_alive(KeepAlive::default()).into_response()
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    fs::write(
        paths.config.join("homecode.jsonc"),
        serde_json::to_string_pretty(&json!({
            "model": "openai/gpt-5",
            "agent": { "build": { "codeMode": false } },
            "provider": { "openai": { "baseURL": format!("http://{addr}/v1"), "apiKey": "sk-test" } }
        }))
        .unwrap(),
    )
    .unwrap();

    let engine = SessionEngine::init_with_paths(paths.clone(), ws.clone(), true)
        .await
        .expect("init engine on TS DB");

    // 1. Project matched by worktree -> reuses TS git SHA project ID & preserves sandboxes!
    assert_eq!(engine.project.id, ts_project_id);
    assert_eq!(
        engine.project.sandboxes,
        vec!["/tmp/preserved-sandbox".to_string()]
    );

    // 2. Listing project sessions finds the historical TS session!
    let sessions = engine
        .store
        .list_sessions(Some(&ts_project_id), 20)
        .unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, ts_session_id);
    assert_eq!(
        sessions[0].model,
        Some(ModelRef {
            provider_id: "openai".into(),
            model_id: "gpt-5".into(),
            variant: None
        })
    );

    // 3. Resume the TS session with a new prompt!
    let reply = engine
        .prompt(&ts_session_id, "Continue from TS turn", None, None)
        .await
        .expect("resume prompt");
    assert!(reply.parts.iter().any(|p| matches!(
        p,
        Part::Text { text, .. } if text.contains("Resumed cleanly in Rust!")
    )));

    // 4. Reopen strictly read-only and verify all 4 messages, untouched snapshot part, and session totals
    let ro = Store::open_readonly(&db_path).unwrap();
    let loaded = ro.load_messages_with_report(&ts_session_id).unwrap();
    assert_eq!(loaded.messages.len(), 4);
    assert_eq!(loaded.preserved_unsupported_parts.len(), 1);
    assert_eq!(loaded.preserved_unsupported_parts[0].kind, "snapshot");
    let reloaded_session = ro.get_session(&ts_session_id).unwrap().unwrap();
    assert_eq!(reloaded_session.title, "Prior TS Session");
    assert_eq!(reloaded_session.tokens.input, 50);
}

fn read_proc_status_kb(key: &str) -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            let num = rest
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse::<u64>()
                .ok();
            if num.is_some() {
                return num;
            }
        }
    }
    None
}

/// Validates lossless compatibility, double migration, session resume, and performance
/// strictly against an isolated temporary copy of `~/.local/share/homecode/homecode.db`.
/// Never modifies the original database and never sends data outside localhost.
#[tokio::test]
#[ignore = "requires local ~/.local/share/homecode/homecode.db for isolated copy validation"]
async fn validate_and_benchmark_isolated_real_db_copy() {
    use std::collections::{BTreeMap, HashSet};
    use std::time::Instant;

    let home = std::env::var("HOME").expect("HOME env");
    let src_dir = Path::new(&home).join(".local/share/homecode");
    let src_db = src_dir.join("homecode.db");
    assert!(src_db.exists(), "missing source db {}", src_db.display());

    let iso_dir = tempdir().unwrap();
    let ws = iso_dir.path().join("workspace");
    fs::create_dir_all(ws.join(".git")).unwrap();

    let paths = AppPaths {
        data: iso_dir.path().join("data"),
        config: iso_dir.path().join("config"),
        cache: iso_dir.path().join("cache"),
        state: iso_dir.path().join("state"),
        log: iso_dir.path().join("log"),
        repos: iso_dir.path().join("repos"),
    };
    fs::create_dir_all(&paths.data).unwrap();
    fs::create_dir_all(&paths.config).unwrap();

    let dst_db = paths.database_path();
    fs::copy(&src_db, &dst_db).expect("copy homecode.db");
    for suffix in ["-wal", "-shm"] {
        let s = src_dir.join(format!("homecode.db{suffix}"));
        if s.exists() {
            fs::copy(&s, paths.data.join(format!("homecode.db{suffix}"))).expect("copy sidecar");
        }
    }

    let db_bytes = fs::metadata(&dst_db).unwrap().len();
    let rss_before_kb = read_proc_status_kb("VmRSS:");

    // 1. Read-only open + compatibility audit on isolated copy
    let t_open = Instant::now();
    let ro = Store::open_readonly(&dst_db).expect("open_readonly isolated real copy");
    let open_ro_ms = t_open.elapsed().as_secs_f64() * 1000.0;

    let t_inspect = Instant::now();
    let pre = ro.inspect_compatibility().expect("inspect_compatibility");
    let inspect_ms = t_inspect.elapsed().as_secs_f64() * 1000.0;

    assert!(
        pre.warnings.is_empty(),
        "unexpected compatibility warnings: {:?}",
        pre.warnings
    );

    let pre_projects = ro.list_projects().expect("list_projects");
    let pre_sessions = ro.list_all_sessions(None, 1000).expect("list_all_sessions");
    assert_eq!(pre_sessions.len(), pre.sessions_count);

    let pre_session_ids: Vec<String> = pre_sessions.iter().map(|s| s.id.clone()).collect();
    let session_id_set: HashSet<&str> = pre_session_ids.iter().map(String::as_str).collect();
    let mut parent_links: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut pre_msg_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut pre_part_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut pre_preserved_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_msgs_loaded = 0usize;
    let mut total_parts_loaded = 0usize;
    let mut longest_session: Option<(String, usize, usize)> = None;
    let mut rep_session: Option<(String, String, String, usize)> = None;

    for s in &pre_sessions {
        if let Some(pid) = s.parent_id.as_deref() {
            assert!(
                session_id_set.contains(pid),
                "orphaned parent_id {pid} in session {}",
                s.id
            );
        }
        parent_links.insert(s.id.clone(), s.parent_id.clone());
        let loaded = ro
            .load_messages_with_report(&s.id)
            .expect("load_messages_with_report");
        let part_count: usize = loaded.messages.iter().map(|m| m.parts.len()).sum();
        total_msgs_loaded += loaded.messages.len();
        total_parts_loaded += part_count + loaded.preserved_unsupported_parts.len();
        pre_msg_counts.insert(s.id.clone(), loaded.messages.len());
        pre_part_counts.insert(s.id.clone(), part_count);
        pre_preserved_counts.insert(s.id.clone(), loaded.preserved_unsupported_parts.len());

        if longest_session
            .as_ref()
            .is_none_or(|(_, m, _)| loaded.messages.len() > *m)
        {
            longest_session = Some((s.id.clone(), loaded.messages.len(), part_count));
        }
        // Pick a compact representative session with at least 2 messages and a real text reply
        if rep_session.is_none() && loaded.messages.len() >= 2 && loaded.messages.len() <= 20 {
            let first_text = loaded.messages[0].parts.iter().find_map(|p| match p {
                Part::Text { text, .. } if text.trim().len() >= 8 => {
                    Some(text.chars().take(24).collect::<String>())
                }
                _ => None,
            });
            if let Some(needle) = first_text {
                rep_session = Some((
                    s.id.clone(),
                    s.directory.clone(),
                    needle,
                    loaded.messages.len(),
                ));
            }
        }
    }
    assert_eq!(total_msgs_loaded, pre.messages_count);
    assert_eq!(total_parts_loaded, pre.parts_count);

    let (long_id, long_msgs, long_parts) = longest_session.clone().unwrap();
    let t_long = Instant::now();
    let long_loaded = ro.load_messages_with_report(&long_id).unwrap();
    let long_read_ms = t_long.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(long_loaded.messages.len(), long_msgs);
    let t_long_plain = Instant::now();
    let long_plain = ro.load_messages(&long_id).unwrap();
    let long_read_plain_ms = t_long_plain.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(long_plain.len(), long_msgs);

    let (rep_id, _rep_dir, rep_needle, rep_msg_before) =
        rep_session.expect("at least one multi-message session in real DB");
    let rep_before_sig: Vec<_> = ro
        .load_messages(&rep_id)
        .unwrap()
        .into_iter()
        .map(|m| (m.id, m.role, m.parent_id, m.parts.len()))
        .collect();
    drop(ro);

    // 2. RW open + migration #1 + idempotent migration #2
    let t_open_rw = Instant::now();
    let rw = Store::open(&dst_db).expect("open rw");
    let open_rw_ms = t_open_rw.elapsed().as_secs_f64() * 1000.0;

    let t_m1 = Instant::now();
    let m1 = rw.migrate_to_v1().expect("migrate_to_v1 #1");
    let mig1_ms = t_m1.elapsed().as_secs_f64() * 1000.0;
    assert!(!m1.already_migrated);
    assert!(m1.warnings.is_empty());

    let t_m2 = Instant::now();
    let m2 = rw.migrate_to_v1().expect("migrate_to_v1 #2");
    let mig2_ms = t_m2.elapsed().as_secs_f64() * 1000.0;
    assert!(m2.already_migrated);
    assert_eq!(m2.backfilled_session_usage, 0);
    assert_eq!(m2.sessions_count, pre.sessions_count);
    assert_eq!(m2.messages_count, pre.messages_count);
    assert_eq!(m2.parts_count, pre.parts_count);
    assert_eq!(m2.todos_count, pre.todos_count);
    assert_eq!(m2.permissions_count, pre.permissions_count);
    assert_eq!(m2.session_messages_count, pre.session_messages_count);

    // Verify all parent links, message counts, and part counts survived identically after migration
    let post_sessions = rw.list_all_sessions(None, 1000).unwrap();
    assert_eq!(post_sessions.len(), pre_sessions.len());
    for s in &post_sessions {
        assert_eq!(parent_links.get(&s.id), Some(&s.parent_id));
        let loaded = rw.load_messages_with_report(&s.id).unwrap();
        let part_count: usize = loaded.messages.iter().map(|m| m.parts.len()).sum();
        assert_eq!(pre_msg_counts.get(&s.id), Some(&loaded.messages.len()));
        assert_eq!(pre_part_counts.get(&s.id), Some(&part_count));
        assert_eq!(
            pre_preserved_counts.get(&s.id),
            Some(&loaded.preserved_unsupported_parts.len())
        );
    }
    drop(rw);

    // 3. Resume a representative real TS session via SessionEngine + local ephemeral /v1/responses
    let needle_clone = rep_needle.clone();
    let app = Router::new().route(
        "/v1/responses",
        post(move |Json(body): Json<Value>| {
            let needle = needle_clone.clone();
            async move {
                let serialized = serde_json::to_string(&body).unwrap();
                assert!(
                    serialized.contains(&needle),
                    "resumed real TS session must include prior message snippet"
                );
                let s = stream::iter([
                    Ok::<Event, std::convert::Infallible>(
                        Event::default().data(
                            json!({
                                "type": "response.output_text.delta",
                                "delta": "Resumed isolated session OK"
                            })
                            .to_string(),
                        ),
                    ),
                    Ok(Event::default().data(
                        json!({
                            "type": "response.completed",
                            "response": {
                                "status": "completed",
                                "usage": { "input_tokens": 30, "output_tokens": 6 }
                            }
                        })
                        .to_string(),
                    )),
                ]);
                Sse::new(s).keep_alive(KeepAlive::default()).into_response()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    fs::write(
        paths.config.join("homecode.jsonc"),
        serde_json::to_string_pretty(&json!({
            "model": "openai/gpt-5",
            "agent": { "build": { "codeMode": false } },
            "provider": { "openai": { "baseURL": format!("http://{addr}/v1"), "apiKey": "sk-test" } }
        }))
        .unwrap(),
    )
    .unwrap();

    let engine = SessionEngine::init_with_paths(paths.clone(), ws.clone(), true)
        .await
        .expect("SessionEngine::init_with_paths on isolated real copy");

    let t_resume = Instant::now();
    let reply = engine
        .prompt(
            &rep_id,
            "Validation ping",
            None,
            Some(ModelRef {
                provider_id: "openai".into(),
                model_id: "gpt-5".into(),
                variant: None,
            }),
        )
        .await
        .expect("resume real TS session");
    let resume_turn_ms = t_resume.elapsed().as_secs_f64() * 1000.0;
    assert!(reply.parts.iter().any(|p| matches!(
        p,
        Part::Text { text, .. } if text.contains("Resumed isolated session OK")
    )));

    // Benchmark standalone batch save on cloned reply message
    let mut bench_msg = reply.clone();
    bench_msg.id = "msg_bench_save_only".into();
    bench_msg.parts.clear();
    let t_save = Instant::now();
    engine
        .store
        .save_messages_batch(std::slice::from_ref(&bench_msg))
        .expect("save bench msg");
    let save_batch_ms = t_save.elapsed().as_secs_f64() * 1000.0;

    // Reopen strictly read-only to confirm persistence without loss of existing messages
    drop(engine);
    let ro_after = Store::open_readonly(&dst_db).unwrap();
    let reloaded = ro_after.load_messages_with_report(&rep_id).unwrap();
    let rep_after_prefix: Vec<_> = reloaded.messages[..rep_msg_before]
        .iter()
        .map(|m| {
            (
                m.id.clone(),
                m.role.clone(),
                m.parent_id.clone(),
                m.parts.len(),
            )
        })
        .collect();
    assert_eq!(rep_after_prefix, rep_before_sig);
    let added_roles: Vec<_> = reloaded.messages[rep_msg_before..]
        .iter()
        .map(|m| (&m.role, m.finish_reason.as_deref(), m.parts.len()))
        .collect();
    println!("added_messages_summary={added_roles:?}");
    assert!(
        reloaded.messages.len() >= rep_msg_before + 3,
        "expected >= {} messages, got {}",
        rep_msg_before + 3,
        reloaded.messages.len()
    );
    assert_eq!(
        ro_after.list_all_sessions(None, 1000).unwrap().len(),
        pre.sessions_count
    );

    let rss_after_kb = read_proc_status_kb("VmRSS:");
    let hwm_kb = read_proc_status_kb("VmHWM:");

    println!("=== ISOLATED REAL DB VALIDATION REPORT ===");
    println!("db_file_bytes={db_bytes}");
    println!(
        "projects={} sessions={} messages={} parts={} todos={} permissions={} session_messages={}",
        pre_projects.len(),
        pre.sessions_count,
        pre.messages_count,
        pre.parts_count,
        pre.todos_count,
        pre.permissions_count,
        pre.session_messages_count
    );
    println!("untranslated_part_types={:?}", pre.untranslated_part_types);
    println!(
        "migrated_1: already_migrated={} backfilled_session_usage={} warnings={:?}",
        m1.already_migrated, m1.backfilled_session_usage, m1.warnings
    );
    println!(
        "migrated_2: already_migrated={} backfilled_session_usage={} warnings={:?}",
        m2.already_migrated, m2.backfilled_session_usage, m2.warnings
    );
    println!(
        "longest_session: messages={} decoded_parts={} read_report_ms={long_read_ms:.2} read_plain_ms={long_read_plain_ms:.2}",
        long_msgs, long_parts
    );
    println!(
        "rep_session_resumed: msg_before={} msg_after_turn_plus_bench={} resume_turn_ms={resume_turn_ms:.2} save_batch_ms={save_batch_ms:.3}",
        rep_msg_before,
        reloaded.messages.len()
    );
    println!(
        "timings_ms: open_ro={open_ro_ms:.2} inspect={inspect_ms:.2} open_rw={open_rw_ms:.2} migrate_1={mig1_ms:.2} migrate_2={mig2_ms:.2}"
    );
    println!(
        "memory_kb: rss_before={rss_before_kb:?} rss_after={rss_after_kb:?} vm_hwm={hwm_kb:?}"
    );
}
