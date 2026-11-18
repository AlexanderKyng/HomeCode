# Audit de compatibilité du stockage SQLite — HomeCode TypeScript ↔ HomeCode-Rust

## 1. Portée et méthode

Cet audit compare le stockage SQLite de **HomeCode TypeScript** (`/mnt/Core/Projects/HomeCode`, schéma Drizzle, `MessageV2`, `session_message`) et l'implémentation Rust dans **HomeCode-Rust** (`/mnt/Core/Projects/HomeCode-Rust`, `crates/homecode-storage`, `crates/homecode-core`, `crates/homecode-session`).

Contraintes respectées :
- Aucune modification du dépôt `/mnt/Core/Projects/HomeCode`.
- Aucune modification de la base utilisateur réelle (`~/.local/share/homecode/homecode.db`).
- Toute validation sur données réelles exécutée exclusivement sur une copie temporaire isolée (`tempfile::tempdir()`), sans aucune transmission réseau externe.

---

## 2. Matrice de compatibilité des schémas

| Domaine | Table / Structure | Statut | Détails TS vs Rust |
| --- | --- | --- | --- |
| **Projets** | `project` | Compatible | Colonnes TS (`id`, `worktree`, `vcs`, `name`, `icon_url`, `icon_url_override`, `icon_color`, `time_created`, `time_updated`, `time_initialized`, `sandboxes`, `commands`) alignées dans `schema.rs`. `SessionEngine::init_with_paths` résout désormais d'abord le projet existant par `worktree` (`find_project_by_worktree`) avant de générer un ID `prj_...`, et `upsert_project` préserve `sandboxes`. |
| **Workspaces** | `workspace` | Compatible (corrigé) | Schéma TS : `id`, `type`, `name NOT NULL DEFAULT ''`, `branch`, `directory`, `extra`, `project_id`, `time_used NOT NULL DEFAULT 0`. Corrigé dans `schema.rs` + normalisation optionnelle dans `migrate_to_v1()` si une ancienne table Rust (`time_created`/`time_updated`) est présente. |
| **Sessions** | `session` | Compatible | Toutes les colonnes TS présentes (`id`, `project_id`, `workspace_id`, `parent_id`, `slug`, `directory`, `path`, `title`, `version`, `share_url`, `summary_*`, `cost`, `tokens_*`, `revert`, `permission`, `agent`, `model`, `time_*`). |
| **Modèle de session** | `session.model` | Compatible (corrigé) | TS stocke `{"id": "...", "providerID": "..."}` (alors que `message.user.model` utilise `{"modelID": "...", "providerID": "..."}`). `ModelRef::model_id` accepte `#[serde(alias = "id")]`, `decode_session_model` gère objet et chaîne `"provider/model"`, et `encode_session_model` écrit `{id, providerID, variant?}`. |
| **Diffs & Résumés** | `session.summary_*` | Compatible | `summary_additions`, `summary_deletions`, `summary_files`, `summary_diffs` (JSON `FileDiff[]` avec `DiffStatus`). Lecture déclenchée dès qu'au moins un champ résumé est non nul ; erreurs JSON propagées (plus de `.ok()` silencieux). |
| **Messages** | `message.data` | Compatible + Préservé | Décodage bi-format (`codec::decode_message_row`) pour `role = "user" \| "assistant"`, `time: {created, completed?}`, `providerID`/`modelID` ou `model`, `error` structuré (`{ name, data: { message } }`) ou plat. À l'écriture (`save_messages_batch` + `codec::encode_message_payload`), les clés TS existantes hors IR (`format`, `toolFormat`, `tools`, `summary`, `path`, `mode`, etc.) sont fusionnées et préservées sur disque. |
| **Parties connues** | `part.data` (`text`, `reasoning`, `tool`, `file`, `step-start`, `step-finish`, `subtask`, `compaction`, `patch`) | Compatible + Préservé | TS retire `id`, `sessionID`, `messageID` du JSON `part.data` et imbrique `ToolState.time` (`{ start, end, compacted? }`). `codec::decode_part_row` et `encode_part_payload` assurent la bidirectionnalité complète tout en préservant `attachments`, `raw`, `metadata`, `time.compacted`, `tail_start_id`, `source`, etc. |
| **Parties non traduites** | `part.data` (`snapshot`, `agent`, `retry`) | **Préservé sur disque / Non traduit dans `ir::Part`** | `decode_part_row` retourne `DecodedPart::PreservedUnsupported` sans échouer ; les lignes SQLite restent intactes et sont exposées dans `LoadedMessages.preserved_unsupported_parts` (`PreservedPart`). Aucun écrasement lors d'une reprise ou d'une sauvegarde. |
| **Événements de session** | `session_message` | **Compatible en lecture/préservation** | Table ajoutée dans `schema.rs` + lue via `Store::list_session_messages` et `LoadedMessages.session_messages` (`SessionMessageRecord`). Non encore utilisée comme source d'événements UI par le moteur TUI/GUI Rust, mais 100 % préservée. |
| **Tâches (TODO)** | `todo` | Compatible | Schéma identique (`session_id`, `content`, `status`, `priority`, `position`, `time_*`). |
| **Permissions** | `permission` | Compatible | `project_id`, `time_created`, `time_updated`, `data` JSON (`Rule[]`). `SessionEngine::init_with_paths` propage désormais les erreurs de `load_permissions`. |
| **Sous-agents / Parenté** | `session.parent_id`, `part.type = "subtask"` | Compatible | Relations `session.parent_id` et parties `Part::Subtask` conservées et vérifiées sans perte ni orphelin. |
| **Partage & Sync** | `session_share`, `event_sequence`, `event` | **Préservé dans le schéma** | Tables présentes dans `schema.rs` pour ne jamais perdre de données TS existantes ; pas d'API métier Rust dédiée dans `Store` pour `event_sequence` / `event` dans le cadre de cette mission. |

---

## 3. Corrections apportées

- [crates/homecode-core/src/ir.rs](file:///mnt/Core/Projects/HomeCode-Rust/crates/homecode-core/src/ir.rs) : ajout de `#[serde(alias = "id")]` sur `ModelRef::model_id`.
- [crates/homecode-storage/src/schema.rs](file:///mnt/Core/Projects/HomeCode-Rust/crates/homecode-storage/src/schema.rs) :
  - version de schéma explicite `CURRENT_SCHEMA_VERSION = 1` ;
  - alignement complet du DDL `workspace`, ajout de `session_message`, `event_sequence`, `event` et index ;
  - `validate_existing_schema` refusant toute version future (`user_version > CURRENT_SCHEMA_VERSION`) ou table corrompue/incomplète ;
  - `apply_readonly_pragmas`, `table_exists`, `table_columns`.
- [crates/homecode-storage/src/codec.rs](file:///mnt/Core/Projects/HomeCode-Rust/crates/homecode-storage/src/codec.rs) :
  - codec bidirectionnel TS `MessageV2` ↔ `ir` (`decode_session_model`, `encode_session_model`, `decode_message_row`, `encode_message_payload`, `decode_part_row`, `encode_part_payload`, `decode_usage`) avec fusion JSON non destructive.
- [crates/homecode-storage/src/migrate.rs](file:///mnt/Core/Projects/HomeCode-Rust/crates/homecode-storage/src/migrate.rs) :
  - audit en lecture seule `Store::inspect_compatibility()` ;
  - migration transactionnelle et idempotente `Store::migrate_to_v1()` (refuse les avertissements/orphelins/schémas corrompus ou futurs, complète les totaux de sessions nuls depuis `message.data` sans altérer `time_updated`, marque `data_migration = 'homecode_rust_compat_v1'` et `PRAGMA user_version = 1`).
- [crates/homecode-storage/src/store.rs](file:///mnt/Core/Projects/HomeCode-Rust/crates/homecode-storage/src/store.rs) et [crates/homecode-storage/src/lib.rs](file:///mnt/Core/Projects/HomeCode-Rust/crates/homecode-storage/src/lib.rs) :
  - ajout de `Store::open_readonly`, `find_project_by_worktree`, `get_project`, `list_projects`, `list_all_sessions`, `list_session_messages`, `load_messages_with_report` ;
  - suppression des `.ok()` silencieux dans `map_session_row` ; préservation de `project.sandboxes` et des JSON `message.data` / `part.data` lors des upserts.
- [crates/homecode-session/src/engine.rs](file:///mnt/Core/Projects/HomeCode-Rust/crates/homecode-session/src/engine.rs) :
  - réutilisation du projet existant par `worktree` au lieu de créer un doublon `prj_...` ;
  - propagation des erreurs de `load_permissions` et d'enregistrement des messages/sessions (plus de `let _ =` sur l'écriture du message utilisateur ni sur le flush final).

---

## 4. Validation sur fixtures et sur copie isolée de la base réelle

### 4.1 Tests de non-régression (fixtures TS + reprise `SessionEngine`)
- [crates/homecode-storage/tests/ts_compat_and_migration.rs](file:///mnt/Core/Projects/HomeCode-Rust/crates/homecode-storage/tests/ts_compat_and_migration.rs) :
  - Couvre les 10 scénarios exigés : session textuelle simple (avec clés `format`/`toolFormat`/`tools`/`summary` et part `snapshot` + `session_message`), tool calls avec `attachments` et `error` structuré + backfill d'usage nul, reasoning multi-tour avec `opaque_id`/`encrypted_content`, Code Mode (`execute`), sous-agents (`parent_id` + `subtask`), permissions projet, TODO + diff + patch + compaction (`overflow` + `tail_start_id`), message volumineux (`160 KiB`), reprise après interruption (`pending`), et double migration idempotente (`already_migrated == true` au 2e passage).
  - Vérifie le refus strict des bases à version future (`user_version = 99`) et des lignes orphelines lors de `migrate_to_v1()`.
- [crates/homecode-session/tests/ts_session_resume.rs](file:///mnt/Core/Projects/HomeCode-Rust/crates/homecode-session/tests/ts_session_resume.rs) :
  - `resumes_ts_session_cleanly_preserving_prior_history_and_project_id` : valide la résolution du projet TS par `worktree`, la préservation de `sandboxes`, la reprise d'historique via un serveur HTTP local `/v1/responses`, la persistance du nouveau tour et la préservation de la part `snapshot`.

### 4.2 Validation fonctionnelle et performance sur copie isolée de `~/.local/share/homecode/homecode.db`
Exécutée via `cargo test --release -p homecode-session --test ts_session_resume validate_and_benchmark_isolated_real_db_copy -- --ignored --nocapture` sur une copie temporaire de `72 572 928` octets (~69,2 MiB) :

- **Inventaire vérifié** :
  - `projects = 4`, `sessions = 76`, `messages = 3090`, `parts = 12166`, `todos = 86`, `permissions = 0`, `session_messages = 57`.
  - `untranslated_part_types = {}` (100 % des `12 166` parts décodées sans aucune part non traduite ni avertissement).
  - Tous les `parent_id` de session vérifiés sans aucun orphelin ; `pre_msg_counts` et `pre_part_counts` identiques avant et après double migration.
- **Migration idempotente** :
  - 1re migration (`migrate_to_v1`) : `already_migrated = false`, `backfilled_session_usage = 0`, `warnings = []` en `287.34 ms`.
  - 2e migration (`migrate_to_v1`) : `already_migrated = true`, `backfilled_session_usage = 0`, `warnings = []` en `143.52 ms`.
- **Reprise réelle de session (`SessionEngine::prompt` sur serveur local éphémère)** :
  - Session représentative de `14` messages reprise ; l'historique TS a été rejoué vers `/v1/responses`, la compaction Rust s'est même déclenchée proprement sur l'historique TS (`added_messages_summary = [(User, None, 1), (Assistant, Some("compaction"), 2), (Assistant, Some("stop"), 1), (Assistant, Some("stop"), 0)]`, total `18` messages après ajout du message de benchmark), et les `14` messages antérieurs (IDs, rôles, `parent_id`, nombres de parts) sont restés strictement identiques à la réouverture en lecture seule.
- **Performances mesurées (`--release`)** :
  - Ouverture lecture seule (`Store::open_readonly`) : **`0.46 ms`**
  - Ouverture lecture/écriture (`Store::open`) : **`0.39 ms`**
  - Inspection complète de la base (`inspect_compatibility`, 76 sessions / 3 090 messages / 12 166 parts) : **`163.37 ms`**
  - Lecture de la session la plus longue (`339` messages, `1 186` parts) : **`3.72 ms`** (`load_messages_with_report`), **`4.30 ms`** (`load_messages`)
  - Reprise d'un tour complet (`SessionEngine::prompt` avec compaction sur localhost) : **`1.88 ms`**
  - Sauvegarde unitaire d'un message (`save_messages_batch`) : **`0.019 ms`** (`19 µs`)
  - RSS processus (`/proc/self/status`) : `VmRSS` initial `6 548 kB`, après chargement complet + initialisation `SessionEngine` `55 612 kB` (~54,3 MiB), pic `VmHWM` `146 128 kB` (~142,7 MiB).
  - **Analyse de régression** : la fusion JSON dans `save_messages_batch` n'effectue un `SELECT data` supplémentaire que sur des lignes existantes mises à jour (requête indexée par `PRIMARY KEY`) et reste à `0.019 ms` par lot ; l'ouverture (< `0.5 ms`) et la lecture d'une session longue (`< 5 ms` pour `339` messages) restent dans le domaine de quelques millisecondes.

---

## 5. Limites et incompatibilités restantes connues

1. Les types de `part` TypeScript `snapshot`, `agent` et `retry` ne disposent pas encore de variantes dans `homecode_core::ir::Part` : ils sont conservés intacts dans SQLite et signalés via `LoadedMessages.preserved_unsupported_parts`, mais ne sont pas rendus ni interprétés par `SessionEngine` lors de la reconstruction du prompt LLM.
2. Les champs `message.data` spécifiques à TS absents de `ir::Message` (`format`, `toolFormat`, `tools`, `summary` au niveau message) sont préservés sur disque par fusion JSON lors des écritures, sans être exposés dans la structure Rust `ir::Message`.
3. `session_message` est décodable et exposée via `Store::list_session_messages` et `LoadedMessages.session_messages`, mais pas encore injectée dans les événements temps réel du moteur de session Rust.

---

## 6. Verdict

**Verdict : `GO` (pour une lecture/reprise compatible sur copie ou nouvelle base gérée par HomeCode-Rust, avec sauvegarde préalable conservée en règle d'or).**

Justification :
- `0` erreur et `0` avertissement sur l'ensemble des `76` sessions, `3 090` messages et `12 166` parts de la base réelle isolée.
- Migration transactionnelle explicite, versionnée (`CURRENT_SCHEMA_VERSION = 1`), idempotente et qui refuse toute base corrompue, orpheline ou à version future.
- Reprise fonctionnelle vérifiée de bout en bout avec `SessionEngine` sans aucune altération ni troncature de l'historique TS antérieur.
- Les 3 éléments listés en section 5 sont documentés explicitement et préservés sans perte silencieuse.
