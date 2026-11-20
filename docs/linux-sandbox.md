# Linux command sandbox

On Linux, Bash runs through `homecode-sandbox-helper` and Bubblewrap. The helper creates user, mount, PID, IPC, UTS, and network namespaces; exposes system programs and libraries read-only; mounts the selected Git worktree read-write; and gives the command a temporary home and `/tmp`. The host home directory, runtime sockets, and network namespace are not exposed. Rust toolchains and Cargo dependency caches are mounted read-only when present.

Seccomp is installed by Bubblewrap for the command and its descendants. The filter blocks network connection and socket operations, namespace and mount changes, `io_uring`, process tracing, and selected kernel interfaces. Common environment files, Cargo project credentials/configuration, Git remotes, and Git hooks are masked from the shell. If Bubblewrap is unavailable, lacks a required option, or cannot establish namespaces, the command fails instead of running unsandboxed.

`homecode --yolo` (or the existing `--dangerously-skip-permissions` spelling) skips eligible permission prompts. The sandbox remains enabled. YOLO denies external-directory requests and sensitive file access through the read/edit tools. Grep uses its built-in exact search and omits common credential files in YOLO mode.

This is the initial Linux development profile: the selected worktree is writable, while network access from Bash is disabled. Commands can still delete or alter anything inside that worktree, including build scripts and Git configuration. This does not impose CPU, memory, process-count, or GPU limits. Network-backed HomeCode tools, MCP servers, and companion daemons run outside the Bash sandbox and are not confined by it. macOS and Windows do not yet have an equivalent managed shell sandbox.

Install `homecode-sandbox-helper` beside `homecode`; Linux package builds include both binaries. Bubblewrap must support the required user namespace, seccomp, environment, and process-lifecycle options.
