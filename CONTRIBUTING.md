# Contributing to HomeCode

Thanks for your interest in HomeCode. Bug reports, documentation improvements, tests, and pull requests are welcome.

## Development setup

HomeCode requires Rust `1.95.0`, pinned in `rust-toolchain.toml`, with the `clippy` and `rustfmt` components. On Linux, sandboxed Bash requires Bubblewrap (`bwrap`) and the `homecode-sandbox-helper` binary, which is built by the workspace.

```bash
cargo build --workspace --bins
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo audit
```

Some live integration tests are marked `#[ignore]` because they require a local inference server, Ollama, network access, or external companion binaries. Run them explicitly only when the corresponding service is available:

```bash
cargo test -p homecode-session --test agentic_integration -- --ignored --nocapture
```

## Engineering guidelines

- `unsafe_code` is forbidden across the workspace.
- Avoid `.unwrap()` and `.expect()` in non-test code; propagate typed errors with `thiserror` or `anyhow`.
- Keep modules cohesive and single-purpose. Prefer direct `tokio`, `Arc`, and `serde` over unnecessary abstractions.
- Preserve the local-first security model: loopback-only inference by default, no network tools without opt-in, and no unsandboxed companion or MCP processes without explicit user configuration.
- Do not weaken sandbox restrictions or security-sensitive configuration handling to make a test pass.
- Add or update tests for behaviour changes, and keep comments focused on non-obvious decisions and invariants.

## Pull requests

- Keep changes focused and explain the motivation and user-visible impact.
- Include the commands you ran to validate the change.
- Update documentation when configuration, security behaviour, or user-facing commands change.
- Do not commit credentials, local databases, generated build output, or personal agent workspace directories.

## Security issues

Please do not report vulnerabilities in public issues. Follow [SECURITY.md](SECURITY.md) instead.

By contributing, you agree that your contributions are licensed under the project's [MIT License](LICENSE).
