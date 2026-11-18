use std::collections::BTreeMap;

use homecode_core::ir::{
    DiffStatus, Message, MessageRole, ModelRef, Part, TodoItem, TodoPriority, TodoStatus,
    ToolStateKind, Usage,
};
use homecode_core::permission::{Action, Rule};
use homecode_storage::{StorageError, Store};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use tempfile::tempdir;

/// Builds an exact replica of the TypeScript Drizzle SQLite schema & representative
/// fixtures covering all 10 required compatibility scenarios.
fn create_ts_fixture_db(path: &std::path::Path) -> Vec<String> {
    let conn = Connection::open(path).expect("open ts fixture db");
    conn.execute_batch(
        r#"
        PRAGMA journal_mode = WAL;
        PRAGMA foreign_keys = ON;
        CREATE TABLE "__drizzle_migrations" (
            id INTEGER PRIMARY KEY,
            hash text NOT NULL,
            created_at numeric,
            name text,
            applied_at TEXT
        );
        CREATE TABLE project (
            id text PRIMARY KEY,
            worktree text NOT NULL,
            vcs text,
            name text,
            icon_url text,
            icon_color text,
            time_created integer NOT NULL,
            time_updated integer NOT NULL,
            time_initialized integer,
            sandboxes text NOT NULL,
            commands text,
            icon_url_override text
        );
        CREATE TABLE workspace (
            id text PRIMARY KEY,
            type text NOT NULL,
            name text DEFAULT '' NOT NULL,
            branch text,
            directory text,
            extra text,
            project_id text NOT NULL,
            time_used integer NOT NULL DEFAULT 0,
            FOREIGN KEY (project_id) REFERENCES project(id) ON DELETE CASCADE
        );
        CREATE TABLE session (
            id text PRIMARY KEY,
            project_id text NOT NULL,
            parent_id text,
            slug text NOT NULL,
            directory text NOT NULL,
            title text NOT NULL,
            version text NOT NULL,
            share_url text,
            summary_additions integer,
            summary_deletions integer,
            summary_files integer,
            summary_diffs text,
            revert text,
            permission text,
            time_created integer NOT NULL,
            time_updated integer NOT NULL,
            time_compacting integer,
            time_archived integer,
            workspace_id text,
            path text,
            agent text,
            model text,
            cost real DEFAULT 0 NOT NULL,
            tokens_input integer DEFAULT 0 NOT NULL,
            tokens_output integer DEFAULT 0 NOT NULL,
            tokens_reasoning integer DEFAULT 0 NOT NULL,
            tokens_cache_read integer DEFAULT 0 NOT NULL,
            tokens_cache_write integer DEFAULT 0 NOT NULL,
            FOREIGN KEY (project_id) REFERENCES project(id) ON DELETE CASCADE
        );
        CREATE TABLE message (
            id text PRIMARY KEY,
            session_id text NOT NULL,
            time_created integer NOT NULL,
            time_updated integer NOT NULL,
            data text NOT NULL,
            FOREIGN KEY (session_id) REFERENCES session(id) ON DELETE CASCADE
        );
        CREATE TABLE part (
            id text PRIMARY KEY,
            message_id text NOT NULL,
            session_id text NOT NULL,
            time_created integer NOT NULL,
            time_updated integer NOT NULL,
            data text NOT NULL,
            FOREIGN KEY (message_id) REFERENCES message(id) ON DELETE CASCADE
        );
        CREATE TABLE session_message (
            id text PRIMARY KEY,
            session_id text NOT NULL,
            type text NOT NULL,
            time_created integer NOT NULL,
            time_updated integer NOT NULL,
            data text NOT NULL,
            FOREIGN KEY (session_id) REFERENCES session(id) ON DELETE CASCADE
        );
        CREATE TABLE todo (
            session_id text NOT NULL,
            content text NOT NULL,
            status text NOT NULL,
            priority text NOT NULL,
            position integer NOT NULL,
            time_created integer NOT NULL,
            time_updated integer NOT NULL,
            PRIMARY KEY (session_id, position),
            FOREIGN KEY (session_id) REFERENCES session(id) ON DELETE CASCADE
        );
        CREATE TABLE permission (
            project_id text PRIMARY KEY,
            time_created integer NOT NULL,
            time_updated integer NOT NULL,
            data text NOT NULL,
            FOREIGN KEY (project_id) REFERENCES project(id) ON DELETE CASCADE
        );
        CREATE TABLE data_migration (
            name text PRIMARY KEY,
            time_completed integer NOT NULL
        );
        "#,
    )
    .expect("create ts tables");

    let base_ts = 1_780_000_000_000i64;
    let project_id = "466e025cfa82623bc86537a4bea7e27e9fa72948";
    conn.execute(
        "INSERT INTO project (id, worktree, vcs, name, time_created, time_updated, sandboxes, commands)
         VALUES (?1, ?2, 'git', 'HomeCode', ?3, ?3, ?4, ?5)",
        params![
            project_id,
            "/tmp/ts-repo",
            base_ts,
            json!(["/tmp/ts-repo-sandbox"]).to_string(),
            json!({ "start": "bun dev" }).to_string(),
        ],
    )
    .unwrap();

    // 6. Persisted project permissions
    conn.execute(
        "INSERT INTO permission (project_id, time_created, time_updated, data) VALUES (?1, ?2, ?2, ?3)",
        params![
            project_id,
            base_ts,
            json!([{ "permission": "read", "pattern": "*", "action": "allow" }]).to_string()
        ],
    )
    .unwrap();

    // Helper to insert a session (uses TS `session.model` shape `{ id, providerID }`)
    let insert_session = |id: &str, parent_id: Option<&str>, title: &str, with_zero_usage: bool| {
        let model_json =
            json!({ "id": "gpt-5", "providerID": "openai", "variant": "high" }).to_string();
        let diff_json = json!([{ "file": "src/lib.rs", "additions": 10, "deletions": 2, "status": "modified" }]).to_string();
        let perm_json =
            json!([{ "permission": "bash", "pattern": "cargo *", "action": "allow" }]).to_string();
        conn.execute(
            "INSERT INTO session (
                id, project_id, parent_id, slug, directory, title, version, share_url,
                summary_additions, summary_deletions, summary_files, summary_diffs,
                permission, agent, model, cost, tokens_input, tokens_output,
                time_created, time_updated
             ) VALUES (
                ?1, ?2, ?3, ?4, '/tmp/ts-repo', ?5, '0.0.0-ts', 'https://share.example/s1',
                10, 2, 1, ?6, ?7, 'build', ?8, ?9, ?10, ?11, ?12, ?13
             )",
            params![
                id,
                project_id,
                parent_id,
                id,
                title,
                diff_json,
                perm_json,
                model_json,
                if with_zero_usage { 0.0 } else { 0.25 },
                if with_zero_usage { 0 } else { 100 },
                if with_zero_usage { 0 } else { 50 },
                base_ts,
                base_ts + 1000,
            ],
        )
        .unwrap();
    };

    // Session IDs for scenarios 1..=9
    let s1 = "ses_01_simple_text";
    let s2 = "ses_02_tools";
    let s3 = "ses_03_reasoning";
    let s4 = "ses_04_codemode";
    let s5_parent = "ses_05_parent";
    let s5_child = "ses_05_child";
    let s7_compaction = "ses_07_todo_diff_compact";
    let s8_large = "ses_08_large";
    let s9_interrupted = "ses_09_interrupted";

    insert_session(s1, None, "Simple text TS", false);
    insert_session(s2, None, "Tool calls TS", true); // zero usage -> triggers backfill check!
    insert_session(s3, None, "Multi-turn reasoning TS", false);
    insert_session(s4, None, "CodeMode TS", false);
    insert_session(s5_parent, None, "Parent with subagent", false);
    insert_session(
        s5_child,
        Some(s5_parent),
        "Explore subagent (@explore)",
        false,
    );
    insert_session(s7_compaction, None, "TODO diff & compaction", false);
    insert_session(s8_large, None, "Large message session", false);
    insert_session(s9_interrupted, None, "Interrupted session", false);

    // Note TS omits id/sessionID inside message.data & strips id/sessionID/messageID from part.data!
    let insert_msg = |mid: &str, sid: &str, ts: i64, data: Value| {
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES (?1, ?2, ?3, ?3, ?4)",
            params![mid, sid, ts, data.to_string()],
        )
        .unwrap();
    };
    let insert_part = |pid: &str, mid: &str, sid: &str, ts: i64, data: Value| {
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
            params![pid, mid, sid, ts, data.to_string()],
        )
        .unwrap();
    };

    // 1. Simple text + session_message + untouched User fields (format, toolFormat, tools, summary)
    insert_msg(
        "msg_1a",
        s1,
        base_ts + 1,
        json!({
            "role": "user",
            "time": { "created": base_ts + 1 },
            "agent": "build",
            "model": { "providerID": "openai", "modelID": "gpt-5" },
            "format": { "type": "text" },
            "toolFormat": "json",
            "tools": { "bash": true },
            "summary": { "title": "Simple hello", "diffs": [] }
        }),
    );
    insert_part(
        "prt_1a",
        "msg_1a",
        s1,
        base_ts + 1,
        json!({ "type": "text", "text": "Hello from TS", "time": { "start": base_ts + 1 } }),
    );
    insert_msg(
        "msg_1b",
        s1,
        base_ts + 2,
        json!({
            "role": "assistant",
            "time": { "created": base_ts + 2, "completed": base_ts + 50 },
            "parentID": "msg_1a",
            "providerID": "openai",
            "modelID": "gpt-5",
            "agent": "build",
            "mode": "build",
            "path": { "cwd": "/tmp/ts-repo", "root": "/tmp/ts-repo" },
            "cost": 0.01,
            "tokens": { "input": 10, "output": 5, "reasoning": 0, "cache": { "read": 2, "write": 0 } },
            "finish": "stop"
        }),
    );
    insert_part(
        "prt_1b",
        "msg_1b",
        s1,
        base_ts + 2,
        json!({ "type": "text", "text": "Hi cleanly!", "metadata": { "custom": 1 } }),
    );
    // TS-only snapshot part MUST be preserved intact in SQLite and reported!
    insert_part(
        "prt_1b_snap",
        "msg_1b",
        s1,
        base_ts + 3,
        json!({ "type": "snapshot", "snapshot": "tree_abc123" }),
    );
    conn.execute(
        "INSERT INTO session_message (id, session_id, type, time_created, time_updated, data) VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
        params![
            "evt_1",
            s1,
            "agent-switched",
            base_ts + 4,
            json!({ "agent": "plan", "time": { "created": base_ts + 4 } }).to_string(),
        ],
    )
    .unwrap();

    // 2. Tool calls (completed with attachments + error) & zero-usage backfill check
    insert_msg(
        "msg_2a",
        s2,
        base_ts + 10,
        json!({ "role": "user", "time": { "created": base_ts + 10 }, "agent": "build", "model": { "providerID": "openai", "modelID": "gpt-5" } }),
    );
    insert_part(
        "prt_2a",
        "msg_2a",
        s2,
        base_ts + 10,
        json!({ "type": "text", "text": "Read foo.rs" }),
    );
    insert_msg(
        "msg_2b",
        s2,
        base_ts + 11,
        json!({
            "role": "assistant",
            "time": { "created": base_ts + 11, "completed": base_ts + 30 },
            "parentID": "msg_2a",
            "providerID": "openai",
            "modelID": "gpt-5",
            "agent": "build",
            "mode": "build",
            "path": { "cwd": "/tmp/ts-repo", "root": "/tmp/ts-repo" },
            "cost": 0.12,
            "tokens": { "input": 40, "output": 20, "reasoning": 5, "cache": { "read": 10, "write": 3 } },
            "finish": "stop",
            "error": { "name": "APIError", "data": { "message": "temporary issue", "statusCode": 503, "isRetryable": true } }
        }),
    );
    insert_part(
        "prt_2b_tool",
        "msg_2b",
        s2,
        base_ts + 12,
        json!({
            "type": "tool",
            "callID": "call_read_ts",
            "tool": "read",
            "metadata": { "tsMeta": true },
            "state": {
                "status": "completed",
                "input": { "filePath": "foo.rs" },
                "title": "Read foo.rs",
                "output": "1|abc|fn main() {}",
                "metadata": { "lines": 1 },
                "time": { "start": base_ts + 12, "end": base_ts + 15, "compacted": base_ts + 100 },
                "attachments": [{ "id": "att_1", "sessionID": s2, "messageID": "msg_2b", "type": "file", "mime": "text/plain", "url": "file:///tmp/ts-repo/foo.rs" }]
            }
        }),
    );

    // 3. Multi-turn reasoning with time & metadata
    insert_msg(
        "msg_3a",
        s3,
        base_ts + 20,
        json!({ "role": "user", "time": { "created": base_ts + 20 }, "agent": "build", "model": { "providerID": "openai", "modelID": "gpt-5" } }),
    );
    insert_part(
        "prt_3a",
        "msg_3a",
        s3,
        base_ts + 20,
        json!({ "type": "text", "text": "Think deeply" }),
    );
    insert_msg(
        "msg_3b",
        s3,
        base_ts + 21,
        json!({
            "role": "assistant",
            "time": { "created": base_ts + 21, "completed": base_ts + 25 },
            "parentID": "msg_3a",
            "providerID": "openai",
            "modelID": "gpt-5",
            "agent": "build",
            "mode": "build",
            "path": { "cwd": "/tmp/ts-repo", "root": "/tmp/ts-repo" },
            "cost": 0.0,
            "tokens": { "input": 5, "output": 5, "reasoning": 12, "cache": { "read": 0, "write": 0 } }
        }),
    );
    insert_part(
        "prt_3b_reas",
        "msg_3b",
        s3,
        base_ts + 21,
        json!({
            "type": "reasoning",
            "text": "Evaluating constraints step by step.",
            "time": { "start": base_ts + 21, "end": base_ts + 23 },
            "metadata": { "opaque_id": "rs_ts_999", "encrypted_content": "enc_blob" }
        }),
    );

    // 4. Code Mode session
    insert_msg(
        "msg_4a",
        s4,
        base_ts + 30,
        json!({ "role": "user", "time": { "created": base_ts + 30 }, "agent": "build", "model": { "providerID": "llama", "modelID": "glimmer" } }),
    );
    insert_part(
        "prt_4a",
        "msg_4a",
        s4,
        base_ts + 30,
        json!({ "type": "text", "text": "Batch inspect" }),
    );
    insert_msg(
        "msg_4b",
        s4,
        base_ts + 31,
        json!({
            "role": "assistant",
            "time": { "created": base_ts + 31, "completed": base_ts + 35 },
            "parentID": "msg_4a",
            "providerID": "llama",
            "modelID": "glimmer",
            "agent": "build",
            "mode": "build",
            "path": { "cwd": "/tmp/ts-repo", "root": "/tmp/ts-repo" },
            "cost": 0.0,
            "tokens": { "input": 10, "output": 10, "reasoning": 0, "cache": { "read": 0, "write": 0 } }
        }),
    );
    insert_part(
        "prt_4b_cm",
        "msg_4b",
        s4,
        base_ts + 31,
        json!({
            "type": "tool",
            "callID": "call_cm_ts",
            "tool": "execute",
            "metadata": { "codeModeExecutionID": "exec_123" },
            "state": {
                "status": "completed",
                "input": { "code": "return tools.read({ filePath: 'src/lib.rs' });" },
                "title": "Code Mode",
                "output": "{\"ok\":true}",
                "metadata": { "toolCalls": 1 },
                "time": { "start": base_ts + 31, "end": base_ts + 34 }
            }
        }),
    );

    // 5. Subagent relationship (parent + child messages)
    insert_msg(
        "msg_5p",
        s5_parent,
        base_ts + 40,
        json!({ "role": "assistant", "time": { "created": base_ts + 40 }, "parentID": "msg_5p_u", "providerID": "openai", "modelID": "gpt-5", "agent": "build", "mode": "build", "path": { "cwd": "/tmp/ts-repo", "root": "/tmp/ts-repo" }, "cost": 0.0, "tokens": { "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } } }),
    );
    insert_part(
        "prt_5p_sub",
        "msg_5p",
        s5_parent,
        base_ts + 40,
        json!({ "type": "subtask", "prompt": "Find all tests", "description": "Explore tests", "agent": "explore" }),
    );
    insert_msg(
        "msg_5c",
        s5_child,
        base_ts + 41,
        json!({ "role": "user", "time": { "created": base_ts + 41 }, "agent": "explore", "model": { "providerID": "openai", "modelID": "gpt-5" } }),
    );
    insert_part(
        "prt_5c",
        "msg_5c",
        s5_child,
        base_ts + 41,
        json!({ "type": "text", "text": "Find all tests" }),
    );

    // 7. TODO + Diff + Patch + Compaction (overflow + tail_start_id)
    conn.execute(
        "INSERT INTO todo (session_id, content, status, priority, position, time_created, time_updated)
         VALUES (?1, 'Verify lossless migration', 'in_progress', 'high', 0, ?2, ?2)",
        params![s7_compaction, base_ts + 50],
    )
    .unwrap();
    insert_msg(
        "msg_7a",
        s7_compaction,
        base_ts + 51,
        json!({ "role": "assistant", "time": { "created": base_ts + 51 }, "parentID": "msg_7u", "providerID": "openai", "modelID": "gpt-5", "agent": "build", "mode": "build", "path": { "cwd": "/tmp/ts-repo", "root": "/tmp/ts-repo" }, "cost": 0.0, "tokens": { "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } } }),
    );
    insert_part(
        "prt_7_patch",
        "msg_7a",
        s7_compaction,
        base_ts + 51,
        json!({ "type": "patch", "hash": "deadbeef", "files": ["src/lib.rs"] }),
    );
    insert_part(
        "prt_7_comp",
        "msg_7a",
        s7_compaction,
        base_ts + 52,
        json!({ "type": "compaction", "auto": true, "overflow": true, "tail_start_id": "msg_7a" }),
    );

    // 8. Large payload (>150 KB output)
    let large_text = "x".repeat(160 * 1024);
    insert_msg(
        "msg_8a",
        s8_large,
        base_ts + 60,
        json!({ "role": "user", "time": { "created": base_ts + 60 }, "agent": "build", "model": { "providerID": "openai", "modelID": "gpt-5" } }),
    );
    insert_part(
        "prt_8a",
        "msg_8a",
        s8_large,
        base_ts + 60,
        json!({ "type": "text", "text": large_text }),
    );

    // 9. Interrupted session (pending/running tool without completion)
    insert_msg(
        "msg_9a",
        s9_interrupted,
        base_ts + 70,
        json!({ "role": "assistant", "time": { "created": base_ts + 70 }, "parentID": "msg_9u", "providerID": "openai", "modelID": "gpt-5", "agent": "build", "mode": "build", "path": { "cwd": "/tmp/ts-repo", "root": "/tmp/ts-repo" }, "cost": 0.0, "tokens": { "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } } }),
    );
    insert_part(
        "prt_9_pend",
        "msg_9a",
        s9_interrupted,
        base_ts + 70,
        json!({
            "type": "tool",
            "callID": "call_interrupted",
            "tool": "bash",
            "state": { "status": "pending", "input": { "command": "cargo test" }, "raw": "{\"command\":\"cargo test\"}" }
        }),
    );

    vec![
        s1.into(),
        s2.into(),
        s3.into(),
        s4.into(),
        s5_parent.into(),
        s5_child.into(),
        s7_compaction.into(),
        s8_large.into(),
        s9_interrupted.into(),
    ]
}

#[test]
fn readonly_open_and_idempotent_double_migration_preserve_all_ts_sessions() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("ts-fixture.db");
    let session_ids = create_ts_fixture_db(&db_path);

    // 1. Read-only inspection performs ZERO mutations and decodes every session/message/part!
    let ro = Store::open_readonly(&db_path).expect("open_readonly");
    let pre = ro.inspect_compatibility().expect("inspect_compatibility");
    assert_eq!(pre.sessions_count, session_ids.len());
    assert_eq!(pre.messages_count, 13);
    assert_eq!(pre.parts_count, 15);
    assert_eq!(pre.todos_count, 1);
    assert_eq!(pre.permissions_count, 1);
    assert_eq!(pre.session_messages_count, 1);
    assert!(pre.warnings.is_empty(), "warnings: {:?}", pre.warnings);
    assert_eq!(
        pre.untranslated_part_types,
        BTreeMap::from([("snapshot".to_string(), 1usize)])
    );

    // Verify model { id, providerID } decoded cleanly
    let s1 = ro.get_session("ses_01_simple_text").unwrap().unwrap();
    assert_eq!(
        s1.model,
        Some(ModelRef {
            provider_id: "openai".into(),
            model_id: "gpt-5".into(),
            variant: Some("high".into()),
        })
    );
    let summary = s1.summary.expect("summary decoded");
    assert_eq!(summary.additions, 10);
    assert_eq!(summary.diffs[0].status, Some(DiffStatus::Modified));

    // Verify tool state attachments & time, reasoning opaque_id, compaction, error, large payload
    let s2_loaded = ro.load_messages_with_report("ses_02_tools").unwrap();
    assert_eq!(s2_loaded.messages.len(), 2);
    assert_eq!(
        s2_loaded.messages[1].error.as_deref(),
        Some("APIError: temporary issue")
    );
    let Part::Tool { state, .. } = &s2_loaded.messages[1].parts[0] else {
        panic!("expected Tool part");
    };
    assert_eq!(state.status, ToolStateKind::Completed);
    assert!(state.time_start.is_some() && state.time_end.is_some());

    let s3_msgs = ro.load_messages("ses_03_reasoning").unwrap();
    assert!(matches!(
        &s3_msgs[1].parts[0],
        Part::Reasoning { opaque_id: Some(id), encrypted_content: Some(enc), .. }
        if id == "rs_ts_999" && enc == "enc_blob"
    ));

    let s7_todos = ro.list_todos("ses_07_todo_diff_compact").unwrap();
    assert_eq!(
        s7_todos,
        vec![TodoItem {
            content: "Verify lossless migration".into(),
            status: TodoStatus::InProgress,
            priority: TodoPriority::High,
        }]
    );

    let s8_msgs = ro.load_messages("ses_08_large").unwrap();
    assert!(matches!(&s8_msgs[0].parts[0], Part::Text { text, .. } if text.len() == 160 * 1024));

    let s9_msgs = ro.load_messages("ses_09_interrupted").unwrap();
    assert!(matches!(
        &s9_msgs[0].parts[0],
        Part::Tool { state, .. } if state.status == ToolStateKind::Pending
    ));
    drop(ro);

    // 2. Explicit migration #1 (idempotent + backfills s2 zero session usage + sets user_version=1)
    let rw = Store::open(&db_path).expect("open rw");
    let m1 = rw.migrate_to_v1().expect("first migration");
    assert!(!m1.already_migrated);
    assert_eq!(m1.schema_version, 1);
    assert_eq!(m1.backfilled_session_usage, 1);

    let s2_after = rw.get_session("ses_02_tools").unwrap().unwrap();
    assert_eq!(s2_after.tokens.input, 40);
    assert_eq!(s2_after.tokens.output, 20);
    assert_eq!(s2_after.tokens.cache.read, 10);

    // 3. Double migration (#2): strictly idempotent, ZERO extra changes!
    let m2 = rw.migrate_to_v1().expect("second migration");
    assert!(m2.already_migrated);
    assert_eq!(m2.backfilled_session_usage, 0);
    assert_eq!(m2.sessions_count, m1.sessions_count);
    assert_eq!(m2.messages_count, m1.messages_count);
    assert_eq!(m2.parts_count, m1.parts_count);

    // 4. Updating existing TS message/session preserves extra TS fields & snapshot parts untouched!
    let mut s1_msgs = rw.load_messages("ses_01_simple_text").unwrap();
    if let Part::Text { text, .. } = &mut s1_msgs[0].parts[0] {
        *text = "Hello updated from Rust".into();
    }
    rw.save_messages_batch(&[s1_msgs[0].clone()]).unwrap();

    // Append new message in s1 and ensure snapshot part & User `format`/`tools` survived!
    let mut new_msg = Message {
        id: "msg_1c_rust".into(),
        session_id: "ses_01_simple_text".into(),
        role: MessageRole::User,
        parent_id: None,
        agent: Some("build".into()),
        model: Some(ModelRef {
            provider_id: "openai".into(),
            model_id: "gpt-5".into(),
            variant: None,
        }),
        system: None,
        finish_reason: None,
        error: None,
        cost: 0.0,
        tokens: Usage::default(),
        time_created: 1_780_000_000_500,
        time_completed: None,
        parts: Vec::new(),
    };
    new_msg.parts.push(Part::Text {
        id: "prt_1c_rust".into(),
        session_id: "ses_01_simple_text".into(),
        message_id: "msg_1c_rust".into(),
        text: "Follow up from Rust".into(),
        synthetic: false,
        ignored: false,
    });
    rw.save_messages_batch(&[new_msg]).unwrap();

    let s1_reloaded = rw.load_messages_with_report("ses_01_simple_text").unwrap();
    assert_eq!(s1_reloaded.messages.len(), 3);
    assert_eq!(s1_reloaded.preserved_unsupported_parts.len(), 1);
    assert_eq!(s1_reloaded.preserved_unsupported_parts[0].kind, "snapshot");
    assert_eq!(s1_reloaded.session_messages.len(), 1);

    // Inspect raw message.data JSON for msg_1a to verify TS-only keys `format`, `toolFormat`, `tools`, `summary` survived!
    drop(rw);
    let raw_conn = Connection::open(&db_path).unwrap();
    let msg_1a_json: Value = serde_json::from_str(
        &raw_conn
            .query_row("SELECT data FROM message WHERE id='msg_1a'", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
    )
    .unwrap();
    assert_eq!(msg_1a_json["format"]["type"], json!("text"));
    assert_eq!(msg_1a_json["toolFormat"], json!("json"));
    assert_eq!(msg_1a_json["tools"]["bash"], json!(true));
    assert_eq!(msg_1a_json["summary"]["title"], json!("Simple hello"));

    // Verify permission ruleset survived
    let ro2 = Store::open_readonly(&db_path).unwrap();
    let perms = ro2
        .load_permissions("466e025cfa82623bc86537a4bea7e27e9fa72948")
        .unwrap();
    assert_eq!(
        perms,
        vec![Rule {
            permission: "read".into(),
            pattern: "*".into(),
            action: Action::Allow,
        }]
    );
}

#[test]
fn refuses_future_schema_version_and_corrupt_or_ambiguous_databases() {
    let dir = tempdir().unwrap();

    // Case 1: Unsupported future schema version
    let future_db = dir.path().join("future.db");
    {
        let conn = Connection::open(&future_db).unwrap();
        conn.execute_batch("PRAGMA user_version = 99;").unwrap();
    }
    let err = Store::open(&future_db).err().expect("must refuse v99");
    assert!(matches!(err, StorageError::IncompatibleSchema(_)), "{err}");

    // Case 2: Broken/orphaned part row refused cleanly during migration
    let broken_db = dir.path().join("orphaned.db");
    create_ts_fixture_db(&broken_db);
    {
        let conn = Connection::open(&broken_db).unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
             VALUES ('prt_orphan', 'msg_missing', 'ses_01_simple_text', 1, 1, '{\"type\":\"text\",\"text\":\"x\"}');",
        )
        .unwrap();
    }
    let st = Store::open(&broken_db).unwrap();
    let mig_err = st.migrate_to_v1().expect_err("must refuse orphaned part");
    assert!(
        matches!(mig_err, StorageError::IncompatibleSchema(_)),
        "{mig_err}"
    );
}
