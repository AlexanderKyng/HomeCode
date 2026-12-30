# HomeCode-Rust

HomeCode is a local-first coding agent written in Rust, with native tools, a TUI, a desktop GUI, and a lightweight HTTP/ACP server. It is designed around three priorities: running with local models, keeping the default setup private and confined, and staying straightforward to build and maintain.

## Local models first

HomeCode is built to work with local inference backends such as `llama-server` and Ollama. The default privacy policy allows only loopback inference endpoints (`localhost`, `127.0.0.0/8`, `::1`), disables network access from Bash, and blocks outbound network tools unless you explicitly opt in from your global configuration. Remote providers can still be enabled deliberately, but repository configuration cannot silently redirect inference or change security-sensitive settings.

See [docs/privacy.md](docs/privacy.md) and [docs/linux-sandbox.md](docs/linux-sandbox.md) for the policy details and sandbox behaviour.

## Security

On Linux, Bash commands run through `homecode-sandbox-helper` and Bubblewrap with user, mount, PID, IPC, UTS, and network namespaces, a seccomp filter, resource limits, and an ephemeral workspace overlay by default. The host home directory, runtime sockets, and network namespace are not exposed.

HomeCode is intended to be used as a supervised development assistant. Autonomous use and untrusted repositories still deserve caution: review commands, keep Git checkpoints, and avoid `--yolo` unless you understand the trade-off.

## Verification status

- Automated workspace tests, formatting, and Clippy are expected to pass.
- Direct validation against real local models is still pending and not yet complete. The harness includes strict live-model checks, but those checks are ignored by default because they require a running inference server, and broad qualification across models has not been done yet.

## Companions

HomeCode works better with [HomeMem](https://github.com/AlexanderKyng/HomeMem), its persistent memory companion.

HomeGrep is included as the companion search path and is detected at runtime, but it is still under active development. When HomeGrep is unavailable, HomeCode falls back to its built-in exact grep implementation.

Companion and MCP integrations are opt-in by default (`privacy.allow_external_integrations = false`) because they run outside the Bash sandbox.

## Build and run

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
```

Install `homecode-sandbox-helper` beside `homecode` for sandboxed Bash on Linux; the Linux package builds include both binaries.

## Contributing

Contributions are welcome. Bug reports, documentation fixes, test improvements, and pull requests are all appreciated. If you are planning a larger change, please open an issue first so the design can be discussed.

See [CONTRIBUTING.md](CONTRIBUTING.md) for development commands and guidelines, and [SECURITY.md](SECURITY.md) for private vulnerability reporting.

## License

HomeCode is licensed under the MIT License. See [LICENSE](LICENSE). Third-party notices are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
