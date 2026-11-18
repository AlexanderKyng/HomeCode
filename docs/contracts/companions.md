# HomeCode-Rust <-> Standalone Companion Contracts (v1)

`HomeCode-Rust` does **not** embed the indexing engine of `HomeGrep` or the database/policy engine of `HomeMem`. Both remain standalone, independently installable binaries detected at runtime via `CompanionClient`.

## 1. HomeMem (`homemem`)

- **Discovery order**: `config.homemem.command` -> `$HOMEMEM_BIN` / `$HOME_MEM_PATH` -> adjacent executable `homemem` -> `$PATH`.
- **Database default**: `$XDG_STATE_HOME/homemem/homemem.sqlite3` or `~/.local/state/homemem/homemem.sqlite3`.
- **Unix socket path**: `$XDG_RUNTIME_DIR/homemem-<sha256("\0" + db)[..16]>.sock`.
- **Primary transport (Unix NDJSON daemon)**:
  - Auto-spawn: `homemem serve --database <db> --socket <sock>`.
  - Mandatory handshake on connect: `{"id":1,"method":"version","params":{}}` -> expects `{"ok":true,"result":{"protocol_version":1,...}}`.
  - Envelope: `{"id":u64,"method":str,"params":object}` -> `{"id":u64,"ok":bool,"result":any,"error":str?}`.
  - Methods & parameters:
    - `search`: `{ query, scope?, limit? (1..=10) }`
    - `write`: `{ content, scope (required), topic?, author?, session_id?, producer? }`
    - `read`: `{ scope?, limit? (1..=100) }`
    - `status`: `{}`
    - `policy_list`: `{ scope? }`
    - `policy_check`: `{ scope?, command?, tool_name?, context? }`
    - `skill_list`: `{ scope? }`
  - Domain errors (`ok: false`) MUST propagate as errors and MUST NOT silently re-run via CLI.
- **Portable CLI fallback** (only when Unix socket transport is unavailable):
  - `homemem memory --database <db>` reading single JSON request from `stdin`, auto-mapping `scope -> wing`, `topic -> room`, and `subtool` (`policy_evaluate -> policy_check`).

## 2. HomeGrep (`homegrep-mcp` / `homegrep`)

- **Discovery order**: `config.homegrep.command` -> `$HOMEGREP_BIN` / `$HOME_GREP_PATH` -> adjacent executable `homegrep-mcp` / `homegrep` / `hg` -> `$PATH`.
- **Transport A (Current `homegrep-mcp` stdio JSON-RPC 2.0)**:
  - Detected when executable basename contains `homegrep-mcp`.
  - Spawned once lazily per workspace with `--root <workspace_root>` and kept warm across tool calls.
  - Sequence: `initialize` -> `notifications/initialized` -> `tools/call`:
    - `search_files`: `{ query, limit (1..=100) }` -> returns `files: [{ path, file_id, score, rank, metadata_status, analysis_status, content_indexed }]`.
    - `inspect_file_symbols`: `{ path, mode ("ranked" | "inventory"), query?, offset?, page_size? }` -> returns `symbols: [{ symbol_id, name, qualified_name, category, start_line, end_line, score, rank }]`.
- **Transport B (Target NDJSON daemon `homegrep serve`, aligned with `HomeMem`)**:
  - Socket: `$XDG_RUNTIME_DIR/homegrep-<sha256("\0" + root)[..16]>.sock`, spawned with `homegrep serve --root <workspace_root> --socket <sock>`.
  - Methods: `search.hybrid` (`{ root, query, globs?, limit }`), `search.structural` (`{ root, query, limit }`) returning `items: [{ path, startLine, endLine, content }]`.
- **Degradation contract**:
  - If `HomeGrep` is absent or disabled (`config.homegrep.enabled == false`), `grep` uses built-in `grep-searcher` + `ignore` (`mode: "exact"`).
  - If `HomeGrep` IS active and explicitly fails on a `hybrid` query, `grep` surfaces the error instead of silently pretending hybrid ran.
