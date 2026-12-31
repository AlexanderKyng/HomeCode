# HomeCode Android & Core integration

HomeCode Core now runs the mobile integration layer (`crates/homecode-mobile`) in-process with the single authoritative `SessionEngine`. Android is a remote client of that Core through versioned `/api/v1` endpoints, Server-Sent Events, and WebSocket PTYs; it does not have a separate agent runtime or conversation database.

## Implemented Core behaviour

### Transport and protocol

- **HTTPS/WSS listener** with TLS 1.3 only, a persistent host identity generated under `<state>/mobile-host-*.der` and an SPKI SHA-256 certificate pin (`sha256/<base64>`).
- **REST** for commands and snapshots under `/api/v1/...`, including the Android contract plus `POST /terminals` for creating interactive shells.
- **SSE** at `/api/v1/events` with `Last-Event-ID` replay, dense per-session sequence numbers, global replay rows, bounded history (20,000 events), heartbeat comments every 15 s, and `snapshot.required` when a cursor has been evicted. Token deltas are streamed live without being persisted per token; durable events (sessions, messages, tools, interactions, plans, subagents, terminal lifecycle) are persisted in `<state>/mobile.sqlite`.
- **WebSocket PTY** at `/api/v1/sessions/{sessionId}/terminals/{terminalId}/ws` attaches to an existing PTY, sends `attached` with byte offset, replays bounded output from the ring buffer (512 KiB), accepts raw UTF-8 input, resize and signals, sends ANSI output as binary frames and emits one `exit` frame when the process ends.
- **Idempotency** for session creation, message send and interaction response via `Idempotency-Key`; replayed keys return the stored response, conflicting bodies return `409 IDEMPOTENCY_CONFLICT`.
- **Structured errors** in the `{ "error": { code, message, requestId, retryable, details } }` envelope.

### Authorization and security

- Pairing challenges are random, short-lived (120 s), single-use and rate-limited. Exchange validates a P-256 SPKI public key, timestamp window and nonce, issues a random device token stored only as a SHA-256 hash, and returns the host certificate pin.
- Every protected endpoint and SSE/WebSocket connection requires a valid Bearer token, matching `X-Device-Id`, protocol version header and the required scope (`sessions:read`, `sessions:write`, `approvals:write`, `terminal:attach`).
- Device revocation marks the registry entry revoked, immediately broadcasts a revocation to open SSE/WS connections (they close), and rejects subsequent requests with `403 DEVICE_REVOKED`.
- Provider API keys and auth files are never returned by mobile endpoints. Tool execution still goes through the engine permission broker, sandbox and policies; Android approval responses use the same `PermissionBroker`/`QuestionBroker` as the Desktop GUI.
- Terminals are only created inside the project worktree with a minimal environment (`PATH`, `TERM`, `LANG`, `HOME`, no provider credentials). Device scopes gate terminal access. Interactive shells are intentionally not delegated to the model permission prompt; revoke devices to cut access.

### Synchronization and state

- `MobileHub` subscribes to the engine `Bus` and maps engine events to Android event types (`session.*`, `message.*`, `tool.*`, `interaction.*`, `subagent.*`, `plan.updated`, `diff.updated`, terminal lifecycle).
- Top-level session lists hard-filter `parent_id.is_some()` so SubAgents never appear as conversations; `/subagents` returns the nested execution tree with messages, tool calls, terminal output and results.
- Execution metadata (`executionId`, origin device/type, start/completion timestamps, status) is persisted separately from conversation creation. The Android chronometer uses execution origin/start time when present.
- Snapshots are built atomically against the event log (retry if an event arrives mid-snapshot), and include session usage (context tokens, context window, cumulative input/output/cache tokens), plans from todos, MCP servers actually used, modified files and diffs, pending/resolved interactions, subagents and terminals.
- Attachments with inline base64 content up to 5 MiB each / 10 MiB total are validated and stored under `.homecode/mobile-attachments/` with sanitized names and `0600` permissions; the message text points the agent to the saved workspace path.

## Desktop device management

Settings → **Mobile devices** contains:

- enable/disable toggle and listener status;
- bind address, host display name and relay configuration fields (Save & restart);
- **Generate pairing QR** producing a scannable QR image plus a selectable manual URI fallback (single-use, expiry countdown);
- diagnostics (LAN URL, relay URL, relay tunnel state, active connections, certificate pin);
- paired device list with identity, scopes, status, last connection info and individual **Revoke** buttons.

Closing the Desktop window while mobile is enabled (or while runs/questions/permissions are active) hides the window and keeps the Core process, mobile listener, terminals, pending interactions and executions running. Launching `homecode gui` again signals the running instance through `<state>/gui-instance.sock` and reopens the window. Use `HomeCode → Quit` semantics only by disabling mobile and letting active work finish, or stop the service/process explicitly.

## Pairing workflow

1. Start HomeCode Desktop (or `homecode serve --mobile -d <workspace>`).
2. Open Settings → Mobile devices, set a reachable bind address (`0.0.0.0:8443` for LAN), enable mobile connectivity and Save & restart.
3. Click **Generate pairing QR**.
4. On Android, open Pairing, scan the QR (or paste the manual URI) and confirm.
5. Android exchanges the single-use challenge over the pinned TLS connection and stores the device token in Android Keystore-encrypted storage.

The host certificate is self-signed and pinned by SPKI in the QR; Android's corrected client trusts exactly that key for the pinned connection rather than blindly accepting certificates or disabling verification.

## Remote access architecture

- **LAN**: Android connects directly to `https://<lan-ip>:8443`; TLS 1.3 terminates inside HomeCode Core.
- **Remote relay**: Core acts as an outbound tunnel client to a relay (`relay.control_url`, `relay.public_url`, `relay.node_id`, `relay.token` in mobile settings). Android connects to `https://<node-id>.<relay-domain>:<public-port>`. The relay public listener peeks the TLS ClientHello SNI, routes to the host's registered outbound WebSocket tunnel, and forwards raw TLS bytes. The relay never terminates TLS and cannot decrypt prompts, tokens, diffs or terminal output.
- **Relay server**: `homecode relay --public-listen 0.0.0.0:8443 --control-listen 127.0.0.1:8444 --domain relay.example --token <secret>`. Expose port 8443 directly (raw TLS passthrough, DNS wildcard `*.relay.example`). Put the control listener behind a TLS reverse proxy (`wss://...`) when it is internet-facing; the control protocol authenticates the host node ID and shared token.
- No router port forwarding is required on the Linux host and Android uses no `VpnService`, so NordVPN or another Android VPN can stay active.
- **Not implemented**: an in-house STUN/ICE/UDP hole-punching path (`direct remote` P2P) and a public hosted relay deployment are not included. Remote connectivity currently requires deploying the included relay (or an equivalent TLS-passthrough reverse tunnel) and configuring its URL. The connection type reported by Android is LAN or relay.

## Headless persistent Core (systemd user service)

A sample unit is provided at `packaging/linux/homecode.service`. Copy it to `~/.config/systemd/user/`, adjust `WorkingDirectory` and paths, then:

```bash
systemctl --user daemon-reload
systemctl --user enable --now homecode.service
journalctl --user -u homecode.service -f
```

`homecode serve --mobile` runs the headless HTTP/SSE server and the mobile TLS listener in one Core process. Do not run a second Desktop Core against the same workspace simultaneously; either keep the Desktop process alive (hidden) or use the headless service as the single Core.

## Android-side corrections required for full operation

Changes made in `/mnt/Core/Projects/homecode-android` (reference client):

- `network/HttpClientFactory.kt`: added `PinnedKeyTrustManager` and pinned-key hostname/trust configuration so self-signed / SNI-relay pinned host certificates verify against the pairing pin instead of failing system CA validation. Verification is never disabled on a missing pin.
- `ui/components/PairingDialog.kt`: added ZXing-based CameraX `ImageAnalysis` QR decoding (no Google Play Services) and automatic submission of decoded `homecode://pair` URIs.
- `protocol/HomeCodeModels.kt`: added execution origin/start fields to `SessionDto`, `reasoning` to `MessageDto`, `dataBase64` to `AttachmentDto`, and `CreateTerminalRequest`.
- `notifications/MobileTimerCalculator.kt`: chronometer now anchors to the oldest active execution whose `executionOriginDeviceId` matches this phone, using `executionStartedAtMs`, falling back to conversation fields.
- `data/repository/HomeCodeRepository.kt`: handles `message.created`, preserves reasoning separately, reconciles snapshots on `snapshot.required` for known sessions, only advances the persisted SSE cursor for durable events, attaches real base64 content from Android URIs, and creates terminals via Core.
- `network/HomeCodeApi.kt`, `ui/.../RightContextPanel.kt`, `HomeCodeApp.kt`: added a **New terminal** action that creates a PTY on Core and opens the terminal dialog.

## Qualification status

Executed locally (Rust workspace):

- `cargo test -p homecode-mobile --test mobile_integration` — pairing/auth/TLS, single-use challenge, device revocation closing active SSE, structured question answer + idempotency/conflict, permission approval, SSE event order/deltas/completion, snapshot, subagent isolation, valid cursor replay, unknown cursor `snapshot.required`, PTY WebSocket output/resize/terminate/history, and relay TLS passthrough over an outbound-only host tunnel.
- `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --check`.

Not executed here (remaining real-device/external qualification):

- Physical Pixel/GrapheneOS pairing with the built APK, notifications/chronometer, Wi-Fi ↔ 4G/5G handoff with NordVPN active, long-running build/training command across network changes, and an actually deployed public relay. Android Gradle compilation could not be run in this offline environment because the Kotlin Compose plugin cache was unavailable; the Kotlin changes were reviewed against the existing APIs but still need `./gradlew :app:assembleDebug` and device qualification.
- Multi-project execution: Core exposes all stored projects for discovery, but because HomeCode's engine is bound to one workspace, session creation is restricted to the active project.
