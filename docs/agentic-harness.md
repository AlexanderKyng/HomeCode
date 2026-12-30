# Agentic harness configuration

The agent loop implements the behavioural improvements audited from Mistral
Vibe 2.26.0–3.2.9 without depending on Vibe or Python at runtime. Every
mechanism can be disabled or tuned from `homecode.json` / `homecode.jsonc`.

## Model profiles and aliases

Known model facts live in `homecode-core::model_profile`. The Mistral 5 family
(`mistral-5-nano`, `mistral-5-0-nano`, `mistral-nano-5-0`, `mistral-nano-5-0-2`,
and their Flash counterparts) gets:

- low / high / max reasoning levels, reasoning cannot be turned off;
- model-selected sampling: explicit `temperature`/`top_p` are rejected and
  omitted from requests;
- text and image input, 3,080 tokens per image, at most 8 recent images per
  chat request;
- the `mistral_5` compaction instruction;
- theoretical window 1,048,576 tokens for the public API only. A local or custom
  provider does not inherit the API window: set the served window explicitly.

```jsonc
{
  "model_aliases": {
    "/models/nemochonk-nano-q4": "mistral-5-nano"
  },
  "provider": {
    "local": {
      "protocol": "local_openai_chat",
      "baseURL": "http://127.0.0.1:8080/v1",
      "context_window": 131072,
      "models": {
        "/models/nemochonk-nano-q4": {
          "max_output_tokens": 8192,
          "reasoning_effort": "max",
          "context_window": 131072
        }
      }
    }
  }
}
```

Reasoning effort follows `ModelRef.variant` (`provider/model@max`,
`homecode run --variant max`, or `/model provider/model@max` in the TUI), then
the agent variant, then `provider.models.<id>.reasoning_effort`, then
`provider.models.<id>.reasoning`. Unsupported levels are rejected before any
request is sent.

`model_profiles.<id>` overrides any fact (`context_window`,
`max_output_tokens`, `input_modalities`, `reasoning_levels`,
`reasoning_can_turn_off`, `picks_own_sampling`, `replay_reasoning`,
`image_cost_tokens`, `max_images`, `compaction_prompt`).
`model_system_prompts.<id>` appends a configurable prompt suffix.

## Recovery

```jsonc
{
  "recovery": {
    "output_limit": { "enabled": true, "max_retries": 6 },
    "text_tool_call": { "enabled": true, "max_retries": 3 },
    "max_identical_tool_failures": null
  }
}
```

- `recovery.output_limit`: a `length` stop discards the whole candidate before
  dispatch, saves it under `<data>/diagnostics/<session>/`, sends feedback
  tailored to whether reasoning, a tool call, or the answer was cut, retries up
  to `max_retries` per turn, and reports exhaustion explicitly. Cut-off tool
  calls never execute.
- `recovery.text_tool_call`: detects tool calls written as prose (template
  markers, JSON name+arguments, `tool{...}`), excluding code blocks, inline
  code and reasoning; discards and asks for a native call at most
  `max_retries` consecutive times, then accepts the next candidate without ever
  executing prose. The counter resets after an accepted candidate.
- `recovery.max_identical_tool_failures`: when set to N > 0, stops the turn
  after N consecutive calls with the same tool, normalized arguments and result
  failure.

Malformed structured calls (invalid/incomplete JSON, missing fields, wrong
types, unknown tools, duplicate call ids, interrupted streams) return a
correlated error result naming the call id and cause; they are never dispatched.

## Context, compaction and large outputs

```jsonc
{
  "compaction": {
    "enabled": true,
    "threshold": null,
    "model": null,
    "prompt": null,
    "chars_per_token": 4,
    "max_summary_attempts": 2,
    "preserve_recent_messages": 4
  },
  "large_output": {
    "enabled": true,
    "max_output_tokens": 4000,
    "model_visible_output_tokens": 2000,
    "hard_inline_tokens": 25000,
    "max_saved_bytes": 52428800,
    "prune_old_outputs": true,
    "prune_visible_tokens": 500
  },
  "vision": {
    "enabled": true,
    "max_images_per_request": null,
    "max_image_bytes": 10485760
  }
}
```

The compaction threshold defaults to
`clamp(min(256000, W - 60000), max(10000, min(50000, W // 2)), W - min(24000, ceil(W / 4)))`
where `W` is the effective context window. Counting includes system blocks,
history, tool schemas, tool results, image costs and the response reserve.
Summaries are produced tool-free by `compaction.model` (else `small_model`, else
the active model) with a prompt selected from the summarizer model (`compaction.prompt`
overrides it explicitly); the Mistral
5 prompt contains the nine handoff sections from Vibe. Recent messages and user
constraints are preserved, and a failed or invalid summary leaves the previous
history untouched.

Large tool outputs keep the start and end, report the omitted volume, and save
the full text in a private per-session `tool-results/` file with owner-only
permissions. Pruning old results preserves the head, tail, and saved-file
reference. Long lines, Unicode and structured JSON are handled; storage or save
failures degrade to a bounded inline receipt.

## Subagents

```jsonc
{
  "subagents": {
    "enabled": true,
    "max_depth": 2,
    "max_concurrent": 8,
    "children_wake_parent": true,
    "wait_timeout_ms": 60000,
    "max_wait_timeout_ms": 300000
  }
}
```

Tools: `agents_list_configs`, `agents_list`, `agents_spawn`,
`agents_send_message`, `agents_interrupt`, and `wait`. Children have explicit
paths (`/root/name`, nested paths), statuses (running, completed, interrupted,
failed), depth and concurrency limits. Spawn supports generic, named and forked
contexts. Results queue as messages, wake an idle parent when enabled, and
`wait` blocks on a real notification with a bounded timeout. The legacy `task`
tool remains available.
