# Local-first privacy policy

HomeCode defaults to loopback-only inference and no outbound tool network access. The policy lives in the trusted user configuration (`$XDG_CONFIG_HOME/homecode/homecode.jsonc` or `~/.config/homecode/homecode.jsonc`), never in repository files.

```jsonc
{
  "privacy": {
    "allow_remote_providers": false,
    "allow_network_tools": false,
    "allow_external_integrations": false
  }
}
```

- `allow_remote_providers`: when false (default), `provider.<id>.baseURL` and provider defaults must use `localhost`, `127.0.0.0/8`, or `::1`. Requests to remote endpoints fail before any network I/O with an explicit policy error.
- `allow_network_tools`: when false (default), `webfetch`, `websearch`, `codesearch`, `github`, and `repo_clone` fail before making requests.
- `allow_external_integrations`: when false (default), HomeCode does not spawn MCP servers, HomeMem, or HomeGrep companion processes outside the Bash sandbox.

## Untrusted project configuration

Workspace files (`homecode.json`, `homecode.jsonc`, `.homecode/*.json[c]`) are treated as untrusted input. HomeCode ignores security-sensitive keys from project configuration: `provider`, `model`, `small_model`, `model_aliases`, `mcp`, `homemem`, `homegrep`, `privacy`, `permission`, `sandbox`, plus `permission`/`model` overrides under `agent.*` and `model` under `command.*`. Project configuration also does not expand `{env:...}` or `{file:...}` interpolation, so a repository cannot read host files or inject environment secrets into prompts or requests.

Security-sensitive settings therefore belong in user/global configuration, environment overrides, or explicit CLI flags.
