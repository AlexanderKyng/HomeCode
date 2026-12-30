# Linux command sandbox

On Linux, Bash runs through `homecode-sandbox-helper` and Bubblewrap. The helper creates user, mount, PID, IPC, UTS, and network namespaces; exposes system programs and libraries read-only; mounts the selected Git worktree through an ephemeral overlay; and gives the command a temporary home and `/tmp`. The host home directory, runtime sockets, and network namespace are not exposed. Rust toolchains and Cargo dependency caches are mounted read-only when present.

By default the worktree overlay is writable only inside the command's mount namespace: builds and tests work in place, but writes to tracked files, `.git`, and build outputs are discarded when the command exits. Set `sandbox.workspace_write = true` in the user configuration (global config only; project configuration cannot enable it) when a command must persist workspace changes.

Seccomp is installed by Bubblewrap for the command and its descendants. The filter blocks network connection and socket operations, namespace and mount changes, `io_uring`, process tracing, and selected kernel interfaces. Common environment files, Cargo project credentials/configuration, Git remotes, and Git hooks are masked from the shell. If Bubblewrap is unavailable, lacks a required option (including `--overlay-src`/`--tmp-overlay` for the default ephemeral workspace), or cannot establish namespaces, the command fails instead of running unsandboxed.

Resource limits are applied to every sandboxed command with shell `ulimit` before the user command runs:

```jsonc
{
  "sandbox": {
    "workspace_write": false,
    "cpu_seconds": 300,
    "memory_mb": 4096,
    "processes": 4096,
    "file_size_mb": 512
  }
}
```

`homecode --yolo` (or the existing `--dangerously-skip-permissions` spelling) skips eligible permission prompts. The sandbox remains enabled. YOLO denies external-directory requests and sensitive file access through the read/edit tools. Grep uses its built-in exact search and omits common credential files in YOLO mode.

This is the Linux development profile: network access from Bash is disabled and workspace writes are ephemeral by default. Network-backed HomeCode tools, MCP servers, and companion daemons run outside the Bash sandbox, so they require explicit opt-in in the trusted user configuration (`privacy.allow_network_tools` and `privacy.allow_external_integrations`). macOS and Windows do not yet have an equivalent managed shell sandbox.

Install `homecode-sandbox-helper` beside `homecode`; Linux package builds include both binaries. Bubblewrap must support the required user namespace, seccomp, environment, process-lifecycle, and overlay options.

SQLite storage uses `rusqlite` 0.41 / `libsqlite3-sys` 0.39.1 (bundled SQLite 3.54.1), which fixes RUSTSEC-2026-0459 (CVE-2026-119375).
