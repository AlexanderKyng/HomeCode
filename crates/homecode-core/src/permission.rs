use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use globset::GlobBuilder;
use phf::phf_map;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::bus::{Bus, BusEvent};
use crate::id::{self, Prefix};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Once,
    Always,
    Reject,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Rule {
    pub permission: String,
    pub pattern: String,
    pub action: Action,
}

pub type Ruleset = Vec<Rule>;

pub fn from_config_value(val: &Value) -> Ruleset {
    let Some(obj) = val.as_object() else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for (perm, spec) in obj {
        if let Some(action_str) = spec.as_str() {
            if let Some(action) = parse_action(action_str) {
                rules.push(Rule {
                    permission: perm.clone(),
                    pattern: "*".to_string(),
                    action,
                });
            }
        } else if let Some(map) = spec.as_object() {
            for (pattern, action_val) in map {
                if let Some(action_str) = action_val.as_str()
                    && let Some(action) = parse_action(action_str)
                {
                    rules.push(Rule {
                        permission: perm.clone(),
                        pattern: pattern.clone(),
                        action,
                    });
                }
            }
        }
    }
    rules
}

fn parse_action(s: &str) -> Option<Action> {
    match s {
        "allow" => Some(Action::Allow),
        "ask" => Some(Action::Ask),
        "deny" => Some(Action::Deny),
        _ => None,
    }
}

pub fn merge(sets: &[&[Rule]]) -> Ruleset {
    let mut merged = Vec::new();
    for set in sets {
        merged.extend(set.iter().cloned());
    }
    merged
}

pub fn evaluate(permission: &str, pattern: &str, ruleset: &[Rule]) -> Rule {
    let mut matched: Option<&Rule> = None;
    for rule in ruleset {
        if wildcard_match(permission, &rule.permission) && wildcard_match(pattern, &rule.pattern) {
            matched = Some(rule);
        }
    }
    matched.cloned().unwrap_or(Rule {
        permission: permission.to_string(),
        pattern: "*".to_string(),
        action: Action::Ask,
    })
}

pub fn wildcard_match(input: &str, pattern: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if !pattern.contains('*') && !pattern.contains('?') {
        return input == pattern;
    }
    GlobBuilder::new(pattern)
        .literal_separator(false)
        .build()
        .map(|g| g.compile_matcher().is_match(input))
        .unwrap_or_else(|_| input == pattern)
}

#[derive(Debug, Clone)]
pub struct AskRequest {
    pub session_id: String,
    pub permission: String,
    pub patterns: Vec<String>,
    pub always: Vec<String>,
    pub metadata: Value,
    pub ruleset: Ruleset,
}

#[derive(Debug, Clone)]
pub struct AskDecision {
    pub reply: Reply,
    pub message: Option<String>,
}

struct PendingAsk {
    session_id: String,
    tx: oneshot::Sender<AskDecision>,
    permission: String,
    always: Vec<String>,
}

#[derive(Clone)]
pub struct PermissionBroker {
    bus: Bus,
    pending: Arc<Mutex<HashMap<String, PendingAsk>>>,
    approved_always: Arc<Mutex<Ruleset>>,
    skip_all: bool,
}

impl PermissionBroker {
    pub fn new(bus: Bus, skip_all: bool) -> Self {
        Self {
            bus,
            pending: Arc::new(Mutex::new(HashMap::new())),
            approved_always: Arc::new(Mutex::new(Vec::new())),
            skip_all,
        }
    }

    pub fn is_yolo(&self) -> bool {
        self.skip_all
    }

    pub fn load_approved(&self, rules: Ruleset) {
        if let Ok(mut guard) = self.approved_always.lock() {
            *guard = rules;
        }
    }

    pub fn approved_rules(&self) -> Ruleset {
        self.approved_always
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn check(&self, permission: &str, pattern: &str, session_ruleset: &[Rule]) -> Rule {
        if self.skip_all && permission == "external_directory" {
            return Rule {
                permission: permission.to_string(),
                pattern: pattern.to_string(),
                action: Action::Deny,
            };
        }
        let approved = self
            .approved_always
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let combined = merge(&[session_ruleset, &approved]);
        let res = evaluate(permission, pattern, &combined);
        if self.skip_all && res.action == Action::Ask {
            return Rule {
                action: yolo_action(permission, pattern),
                ..res
            };
        }
        res
    }

    pub async fn ask(&self, req: AskRequest) -> Result<AskDecision, String> {
        if self.skip_all && req.permission == "external_directory" {
            return Err("Permission denied by the YOLO sandbox profile (external directories are unavailable)".into());
        }
        let approved = self
            .approved_always
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let combined = merge(&[&req.ruleset, &approved]);

        let mut needs_ask = false;
        for pattern in &req.patterns {
            let rule = evaluate(&req.permission, pattern, &combined);
            match rule.action {
                Action::Deny => {
                    return Err(format!(
                        "Permission denied by rule ({}: {})",
                        rule.permission, rule.pattern
                    ));
                }
                Action::Ask if self.skip_all => {
                    if yolo_action(&req.permission, pattern) == Action::Deny {
                        return Err(format!(
                            "Permission denied by the YOLO sandbox profile ({}: {})",
                            req.permission, pattern
                        ));
                    }
                }
                Action::Ask => needs_ask = true,
                Action::Allow => {}
            }
        }

        if !needs_ask {
            return Ok(AskDecision {
                reply: Reply::Once,
                message: None,
            });
        }

        let id = id::ascending(Prefix::Permission);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(
                id.clone(),
                PendingAsk {
                    session_id: req.session_id.clone(),
                    tx,
                    permission: req.permission.clone(),
                    always: req.always.clone(),
                },
            );
        }

        self.bus.publish(BusEvent::PermissionAsked {
            id: id.clone(),
            session_id: req.session_id.clone(),
            permission: req.permission.clone(),
            patterns: req.patterns.clone(),
            metadata: req.metadata.clone(),
            always: req.always.clone(),
        });

        let decision = rx
            .await
            .map_err(|_| "Permission request was cancelled".to_string())?;

        let reply_str = match decision.reply {
            Reply::Once => "once",
            Reply::Always => "always",
            Reply::Reject => "reject",
        };
        self.bus.publish(BusEvent::PermissionReplied {
            session_id: req.session_id,
            request_id: id,
            reply: reply_str.to_string(),
        });

        if decision.reply == Reply::Reject {
            return Err(decision.message.unwrap_or_else(|| {
                "The user rejected permission for this tool call.".to_string()
            }));
        }

        Ok(decision)
    }

    pub fn resolve(&self, request_id: &str, decision: AskDecision) -> bool {
        let entry = self
            .pending
            .lock()
            .ok()
            .and_then(|mut map| map.remove(request_id));
        if let Some(pending) = entry {
            if decision.reply == Reply::Always
                && let Ok(mut guard) = self.approved_always.lock()
            {
                for pat in pending.always {
                    guard.push(Rule {
                        permission: pending.permission.clone(),
                        pattern: pat,
                        action: Action::Allow,
                    });
                }
            }
            let _ = pending.tx.send(decision);
            true
        } else {
            false
        }
    }

    pub fn cancel_session(&self, session_id: &str) -> usize {
        let Ok(mut map) = self.pending.lock() else {
            return 0;
        };
        let ids: Vec<String> = map
            .iter()
            .filter(|(_, p)| p.session_id == session_id)
            .map(|(id, _)| id.clone())
            .collect();
        let count = ids.len();
        for id in ids {
            map.remove(&id);
        }
        count
    }
}

fn yolo_action(permission: &str, pattern: &str) -> Action {
    if permission == "external_directory"
        || (matches!(permission, "read" | "edit") && is_sensitive_path(pattern))
    {
        Action::Deny
    } else if matches!(permission, "bash" | "read" | "edit" | "grep" | "task") {
        Action::Allow
    } else {
        // `doom_loop` deliberately falls through to Deny (P0-4): auto-approving
        // it in YOLO let three identical consecutive calls run to the step
        // budget. A deny surfaces a visible tool error and breaks the loop.
        Action::Deny
    }
}

pub fn is_sensitive_path(raw: &str) -> bool {
    let components: Vec<&str> = raw.split(['/', '\\']).collect();
    components.windows(2).any(|pair| {
        matches!(pair, [".git", "config" | "config.worktree" | "hooks"])
            || matches!(pair, [".cargo", "config" | "config.toml"])
    }) || components.iter().any(|component| {
        *component == ".env"
            || component.ends_with(".env")
            || (component.starts_with(".env.")
                && !matches!(*component, ".env.example" | ".env.sample" | ".env.template"))
            || matches!(
                *component,
                ".npmrc" | ".pypirc" | ".netrc" | ".git-credentials"
            )
    })
}

static BASH_ARITY: phf::Map<&'static str, usize> = phf_map! {
    "cat" => 1, "cd" => 1, "chmod" => 1, "chown" => 1, "cp" => 1,
    "echo" => 1, "env" => 1, "export" => 1, "grep" => 1, "kill" => 1,
    "killall" => 1, "ln" => 1, "ls" => 1, "mkdir" => 1, "mv" => 1,
    "ps" => 1, "pwd" => 1, "rm" => 1, "rmdir" => 1, "sleep" => 1,
    "source" => 1, "tail" => 1, "touch" => 1, "unset" => 1, "which" => 1,
    "aws" => 3, "az" => 3, "bazel" => 2, "brew" => 2, "bun" => 2,
    "bun run" => 3, "bun x" => 3, "cargo" => 2, "cargo add" => 3,
    "cargo run" => 3, "cdk" => 2, "cf" => 2, "cmake" => 2, "composer" => 2,
    "consul" => 2, "consul kv" => 3, "crictl" => 2, "deno" => 2,
    "deno task" => 3, "doctl" => 3, "docker" => 2, "docker builder" => 3,
    "docker compose" => 3, "docker container" => 3, "docker image" => 3,
    "docker network" => 3, "docker volume" => 3, "eksctl" => 2,
    "eksctl create" => 3, "firebase" => 2, "flyctl" => 2, "gcloud" => 3,
    "gh" => 3, "git" => 2, "git config" => 3, "git remote" => 3,
    "git stash" => 3, "go" => 2, "gradle" => 2, "helm" => 2, "heroku" => 2,
    "hugo" => 2, "ip" => 2, "ip addr" => 3, "ip link" => 3, "ip netns" => 3,
    "ip route" => 3, "kind" => 2, "kind create" => 3, "kubectl" => 2,
    "kubectl kustomize" => 3, "kubectl rollout" => 3, "kustomize" => 2,
    "make" => 2, "mc" => 2, "mc admin" => 3, "minikube" => 2,
    "mongosh" => 2, "mysql" => 2, "mvn" => 2, "ng" => 2, "npm" => 2,
    "npm exec" => 3, "npm init" => 3, "npm run" => 3, "npm view" => 3,
    "nvm" => 2, "nx" => 2, "openssl" => 2, "openssl req" => 3,
    "openssl x509" => 3, "pip" => 2, "pipenv" => 2, "pnpm" => 2,
    "pnpm dlx" => 3, "pnpm exec" => 3, "pnpm run" => 3, "poetry" => 2,
    "podman" => 2, "podman container" => 3, "podman image" => 3,
    "psql" => 2, "pulumi" => 2, "pulumi stack" => 3, "pyenv" => 2,
    "python" => 2, "rake" => 2, "rbenv" => 2, "redis-cli" => 2,
    "rustup" => 2, "serverless" => 2, "sfdx" => 3, "skaffold" => 2,
    "sls" => 2, "sst" => 2, "swift" => 2, "systemctl" => 2,
    "terraform" => 2, "terraform workspace" => 3, "tmux" => 2,
    "turbo" => 2, "ufw" => 2, "vault" => 2, "vault auth" => 3,
    "vault kv" => 3, "vercel" => 2, "volta" => 2, "wp" => 2,
    "yarn" => 2, "yarn dlx" => 3, "yarn run" => 3,
};

pub fn bash_prefix<'a>(tokens: &'a [&'a str]) -> &'a [&'a str] {
    for len in (1..=tokens.len().min(3)).rev() {
        let joined = tokens[..len].join(" ");
        if let Some(&arity) = BASH_ARITY.get(joined.as_str()) {
            let take = arity.min(tokens.len());
            return &tokens[..take];
        }
    }
    if tokens.is_empty() { &[] } else { &tokens[..1] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_matching_rule_wins() {
        let rules = merge(&[
            &[Rule {
                permission: "*".into(),
                pattern: "*".into(),
                action: Action::Allow,
            }],
            &[Rule {
                permission: "read".into(),
                pattern: "*.env".into(),
                action: Action::Ask,
            }],
        ]);
        assert_eq!(
            evaluate("read", "src/main.rs", &rules).action,
            Action::Allow
        );
        assert_eq!(evaluate("read", ".env", &rules).action, Action::Ask);
    }

    #[test]
    fn yolo_denies_doom_loop_and_external_directories() {
        // P0-4: YOLO must not auto-approve doom-loop detection, or three
        // identical consecutive tool calls run to the step budget in
        // unattended sessions.
        assert_eq!(yolo_action("doom_loop", "*"), Action::Deny);
        assert_eq!(yolo_action("external_directory", "/tmp"), Action::Deny);
        assert_eq!(yolo_action("bash", "cargo test"), Action::Allow);
        assert_eq!(yolo_action("read", "src/main.rs"), Action::Allow);
    }

    #[test]
    fn bash_arity_prefix_matches_subcommands() {
        assert_eq!(bash_prefix(&["git", "status", "-s"]), &["git", "status"]);
        assert_eq!(
            bash_prefix(&["cargo", "run", "--bin", "app"]),
            &["cargo", "run", "--bin"]
        );
        assert_eq!(bash_prefix(&["ls", "-la"]), &["ls"]);
    }
}
