use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{Map, Value, json};
use uuid::Uuid;

static SENSITIVE_KEY_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(authorization|cookie|password|passwd|secret|token|api[_-]?key|private[_-]?key)",
    )
    .expect("valid regex")
});
static SECRET_TEXT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(\bBearer\s+)[A-Za-z0-9._~+/=-]+|((?:api[_-]?key|access[_-]?token|refresh[_-]?token|password|secret)\s*[:=]\s*)[^\s,;]+")
        .expect("valid regex")
});
const MAX_FIELD_CHARS: usize = 16_384;

pub fn redact(value: &Value, key: &str, depth: usize) -> Value {
    if SENSITIVE_KEY_RE.is_match(key) {
        return Value::String("[REDACTED]".to_string());
    }
    if depth > 12 {
        return Value::String("[DEPTH_LIMIT]".to_string());
    }
    match value {
        Value::String(s) => {
            let masked = SECRET_TEXT_RE
                .replace_all(s, |caps: &regex::Captures| {
                    let prefix = caps
                        .get(1)
                        .or_else(|| caps.get(2))
                        .map(|m| m.as_str())
                        .unwrap_or("");
                    format!("{prefix}[REDACTED]")
                })
                .into_owned();
            if masked.len() > MAX_FIELD_CHARS {
                let prefix: String = masked.chars().take(MAX_FIELD_CHARS).collect();
                Value::String(format!("{prefix} [FIELD_TRUNCATED]"))
            } else {
                Value::String(masked)
            }
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .take(256)
                .map(|item| redact(item, "", depth + 1))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map.iter().take(256) {
                out.insert(k.clone(), redact(v, k, depth + 1));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

pub struct TraceLogger {
    pub execution_id: String,
    session_id: String,
    message_id: String,
    decision_id: String,
    directory: PathBuf,
    file: PathBuf,
    sequence: u64,
}

impl TraceLogger {
    pub fn new(
        root_data_dir: &Path,
        session_id: &str,
        message_id: &str,
        decision_id: &str,
    ) -> Self {
        let execution_id = Uuid::new_v4().to_string();
        let safe_session: String = session_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let directory = root_data_dir.join("codemode-traces").join(safe_session);
        let file = directory.join(format!("{execution_id}.jsonl"));
        Self {
            execution_id,
            session_id: session_id.to_string(),
            message_id: message_id.to_string(),
            decision_id: decision_id.to_string(),
            directory,
            file,
            sequence: 0,
        }
    }

    pub fn write(&mut self, event: &str, fields: Map<String, Value>) {
        self.sequence += 1;
        let mut obj = Map::new();
        obj.insert("version".into(), json!(1));
        obj.insert("executionID".into(), json!(self.execution_id));
        obj.insert("sessionID".into(), json!(self.session_id));
        obj.insert("messageID".into(), json!(self.message_id));
        obj.insert("decisionID".into(), json!(self.decision_id));
        obj.insert("sequence".into(), json!(self.sequence));
        obj.insert("timestamp".into(), json!(Utc::now().to_rfc3339()));
        obj.insert("event".into(), json!(event));
        for (k, v) in fields {
            obj.insert(k, v);
        }

        let redacted = redact(&Value::Object(obj), "", 0);
        if let Ok(line) = serde_json::to_string(&redacted) {
            let _ = append_secure(&self.directory, &self.file, &line);
        }
    }
}

fn append_secure(dir: &Path, file: &Path, line: &str) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    let mut handle = OpenOptions::new().create(true).append(true).open(file)?;
    writeln!(handle, "{line}")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(file, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}
