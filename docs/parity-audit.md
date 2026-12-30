# Audit de Parité & Preuves Fonctionnelles — `HomeCode` vs `HomeCode Legacy` (TS)

Ce document recense de manière factuelle l'état de parité vérifié entre `HomeCode`, `HomeCode Legacy` (TypeScript) et les compagnons externes (`HomeGrep`, `HomeMem`), sans lancer de seconde réécriture.

## 1. Bugs critiques et dérives de contrat corrigés pendant l'audit

1. **Contrat `HomeMem` (`crates/homecode-tools/src/companion.rs`, `tools/memory.rs`, `homecode-session/src/engine.rs`)**
   - `homemem serve` (socket Unix NDJSON) exige `"scope"` (requis sur `write`) et `"topic"`, alors que `homemem memory` CLI utilise `"wing"` / `"room"`. `CompanionClient` normalise désormais chaque transport, exécute un handshake `"version"` (`protocol_version == 1`), propage les erreurs domaine (`ok: false`) sans les masquer par un fallback CLI silencieux, et transmet `command`, `tool_name` et `context` sur `policy_check`.
2. **Contrat `HomeGrep` (`crates/homecode-tools/src/companion.rs`, `tools/grep.rs`, `docs/contracts/companions.md`)**
   - `/mnt/Core/Projects/HomeGrep` fournit `homegrep-mcp` (serveur MCP stdio JSON-RPC 2.0 avec `--root <dir>`, outils `search_files` et `inspect_file_symbols`). `CompanionClient` auto-détecte maintenant `homegrep-mcp` (et garde aussi le support du futur daemon NDJSON `homegrep serve`), maintient une session stdio persistante chaude par workspace, supporte les modes `hybrid` et `symbols`, et respecte `config.homegrep.enabled == false`.
3. **LLM / `llama-server` / ATEM / Responses API (`crates/homecode-llm`)**
   - `openai_chat.rs` : un chunk final `finish_reason: "stop"` n'écrase plus les appels d'outils ATEM déjà émis (`saw_tool_call`), les arguments `function.arguments` objet JSON ou chaîne vide `""` sont gérés proprement, et l'historique `Part::Tool` est rejoué en ATEM (`<atem:invoke>`).
   - `llama_server.rs` + `engine.rs` : le lease `SlotGuard` (`id_slot` `0` pour la session principale, `1..N-1` sans collision pour les subagents) est conservé sur toute la durée multi-turn du `run_loop` au lieu d'être relâché après chaque requête HTTP; nettoyage de `prefix_hashes` au `release`.
   - `atem.rs` : prise en charge des canaux directs `<|start|>assistant to=<tool>` et des flottants dans `decode_param_value`.
   - `openai_responses.rs` : suppression du `ReasoningEnd` prématuré sur `output_text.delta` qui perdait `opaque_id`/`encrypted_content` avant `output_item.done`, flush des `text_items` avant `Reasoning`, et support de `response.reasoning_summary.delta`.
   - `config.rs` : ajout des alias JSON/JSONC kebab/camel (`local-openai-chat`, `cachePrompt`, `strictCache`, `code_mode`, `llama_server`).
4. **Moteur `SessionEngine`, permissions & outils (`homecode-session`, `homecode-core`, `homecode-tools`)**
   - Persistance SQLite synchrone des approbations `Reply::Always` (`PermissionBroker::resolve` + `Store::save_permissions`).
   - Rejet effectif du `doom_loop` (ne plus ignorer `Err` de `ask_permission`), garde d'annulation avant exécution d'outils, retry HTTP 429/5xx avec `SessionStatus::Retry`.
   - Validation stricte du `subagent_type` et héritage du modèle parent dans `TaskRunner::run_subtask`.
   - `PlanEnterTool` / `PlanExitTool` : respect effectif d'un refus utilisateur (`No` / `Revise`) sans bascule forcée d'agent ; parsing TODO limité à la section `## TODO`.
   - `apply_patch.rs` : émission de `"files"` dans `metadata` + alimentation de `SessionSummary` (`additions`, `deletions`, `files`, `diffs`) et `Part::Patch`.
   - `bash.rs` : découpage des sous-commandes (`&&`, `||`, `;`, `|`), vérification `assert_in_workspace` sur arguments de chemin, et conservation de la sortie partielle en cas de timeout.
   - Découpage automatique par borne `Part::Compaction` + élagage d'anciennes sorties d'outils volumineuses.
5. **Code Mode (`homecode-codemode`)**
   - Alias `tools.search`, suggestion `Did you mean tools.<closest>?`, retour implicite d'expression finale, timeout actif autour de `tool.execute`, et troncature JSON-safe à 96 Ko sans casser l'enveloppe JSON.
6. **ACP, TUI et GUI (`homecode-server`, `homecode-tui`, `homecode-gui`)**
   - `acp.rs` : implémentation réelle de `session/load`, `session/list`, `session/set_model`, `session/set_mode`, streaming live `session/update`, gestion concurrente `session/request_permission` / `session/permission_reply` (correction du buffer `line` non vidé qui empêchait de parser les réponses client).
   - `homecode-tui` : modal interactif pour `BusEvent::QuestionAsked` (évite tout blocage sur `question`/`plan_enter`/`plan_exit`).
   - `homecode-gui` : persistance du changement de modèle/agent sur la session active, suppression de session dans la barre latérale, remontée des `SessionSummary::diffs` réels, et format de réponse `[[answer]]` pour `QuestionAsked`.

## 2. Preuves fonctionnelles d'intégration (`cargo test --workspace`)

- **`crates/homecode-tools/tests/companion_contract.rs`**
  - `homemem_real_binary_daemon_and_cli_contract` : testé contre le vrai binaire Rust `/mnt/Core/Projects/homemem/target/release/homemem` (auto-spawn `serve --database ... --socket ...`, handshake `version`, `write`/`search`/`policy_check`/`status`, et vérification que les erreurs domaine daemon ne basculent pas silencieusement en CLI).
  - `homegrep_mcp_stdio_contract_and_disabled_fallback` : processus `homegrep-mcp` persistant JSON-RPC 2.0 (`initialize` appelé 1 seule fois pour `search_files` + `inspect_file_symbols`), et dégradation propre sur `exact_search` quand `enabled: false`.
- **`crates/homecode-session/tests/agentic_integration.rs`**
  - `multi_turn_responses_api_tool_loop_diffs_and_persistence` : session multi-turn `/v1/responses` (`reasoning` + `read` FNV hash + `apply_patch` + `todowrite`), vérification `SessionSummary` et réouverture SQLite à froid.
  - `local_chat_atem_slots_subagent_and_429_retry` : HTTP 429 + `SessionStatus::Retry`, épinglage exclusif `id_slot=0` vs subagent `explore` (`id_slot != 0`), rejeu `<atem:invoke>` multi-turn.
  - `permission_always_persistence_doom_loop_and_plan_decline` : persistance `Reply::Always` entre redémarrages moteur, blocage effectif au 3e appel identique (`doom_loop`), et refus `plan_enter` conservant l'agent `build`.
  - `codemode_local_llm_session_end_to_end` : boucle LLM locale appelant `execute` (`tools.search`, `tools.read` synchrone, `tools.write`, retour implicite, trace JSONL `0600`).
  - `live_ollama_local_llm_agentic_smoke` (`#[ignore]`) : smoke test réel sur Ollama local (`lfm2.5-thinking:latest`).
- **`crates/homecode-server/tests/server_and_acp.rs`**
  - `http_sse_session_and_permission_roundtrip` : cycle HTTP complet (`POST /session`, SSE `GET /event`, `prompt_async`, `POST /permission/{id}/reply`, `DELETE /session/{id}`).
  - `acp_ndjson_load_streaming_and_permission_roundtrip` : dialogue duplex NDJSON `initialize` -> `session/new` -> `session/load` -> `session/prompt` avec notifications streamées et aller-retour `session/request_permission` / `session/permission_reply`.

## 3. Écarts assumés / chantier restant avant remplacement complet de `HomeCode Legacy` (TS)

Les éléments suivants ont été identifiés par l'audit et ne sont **pas** encore à parité 1:1 :

- **Schéma SQLite partagé inter-versions** : `HomeCode` lit les sessions existantes pour les champs principaux, mais `ir::Session`/`ir::Message`/`Part` sérialisent encore certains champs à plat (`timeCreated`, `parts` embarqués, `ModelRef.modelID`) vs le format `MessageV2` / `session_message` de TS. Ne pas pointer `HomeCode Legacy` (TS) et `HomeCode` en écriture concurrente sur le même `homecode.db` sans couche de compatibilité bidirectionnelle.
- **Routes HTTP étendues (~18 routes sur ~80+)** : l'API core SSE/session/permission/question/auth/config est opérationnelle ; les routes étendues (`/pty/*`, `/vcs/*`, `/tui/*`, `/global/config`, `/mcp/:name/auth`, `/session/:id/{fork,revert,share}`, middleware Basic Auth) restent à ajouter si un client web historique en dépend.
- **MCP HTTP/SSE OAuth2 & PTY** : seul MCP `stdio` est supporté ; pas encore de transport HTTP/SSE OAuth2 ni de terminal WebSocket PTY.
- **LSP avancé & Retrieval** : 5 serveurs LSP de base sans boucle `publishDiagnostics` ni `callHierarchy` ; recherche web native sans cache SQLite retrieval ni rendu Playwright SPA.
- **Code Mode asynchrone natif & GUI avancé** : `parallel()`/`batch()` QuickJS s'exécutent via le bridge synchrone (la parallélisation réelle sur Tokio via `rquickjs` `futures` reste à activer) ; le composer GUI Iced utilise encore `text_input` monoligne et affiche les stats `Edits` sans visionneuse de hunks unifiés ligne par ligne.
