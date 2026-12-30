# Third-party notices

## Mistral Vibe

Portions of the agentic harness behaviour in HomeCode are adapted from Mistral Vibe
(`https://github.com/mistralai/mistral-vibe`), public releases v2.26.0 through v3.2.9
(commits `dd2c04ce7`, `c4b1c91aa`, `c3b1461b2`, `d2fb53228`, `41cad90b8`).

Mistral Vibe is distributed under the Apache License, Version 2.0. A copy of that
license is included in `third_party/mistral-vibe-APACHE-2.0.txt`.

Adapted behaviours in this repository:

- `crates/homecode-core/src/model_profile.rs`: completion profiles and alias
  resolution for the Mistral 5 family (including the four Nano aliases), derived
  from `completion_profile/known_models.py`.
- `crates/homecode-core/src/recovery.rs`: output-limit recovery and textual
  tool-call recovery, ported from `output_limit_recovery.rs` and
  `text_tool_call_recovery.rs`.
- `crates/homecode-core/src/context_budget.rs`: compaction threshold bounds,
  ported from `completion_profile/bounds.py`.
- `crates/homecode-core/src/large_output.rs`: head + tail preservation and
  saved-output receipts, adapted from the `large_output` feature.
- `crates/homecode-core/src/prompts.rs`: Mistral 5 compaction prompt text from
  `vibe/_instructions.py`, and behavioural guidance adapted from the Vibe CLI
  prompts and default prompts catalogue.
- `crates/homecode-session/src/engine.rs` and `subagents.rs`: LLM compaction,
  recovered tool-call handling, and subagent lifecycle/coordination behaviour
  adapted to HomeCode's native Rust architecture.

All adaptations are reimplemented for HomeCode and keep HomeCode's own
permissions, sandbox, Hashline editing, and native tool implementation. No
Mistral Vibe runtime or Python dependency is used by HomeCode.
