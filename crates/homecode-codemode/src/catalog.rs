use std::sync::Arc;

use homecode_tools::Tool;
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Serialize)]
pub struct CatalogEntry {
    pub name: String,
    pub signature: String,
    pub description: String,
}

pub fn build_compact_signature(tool: &Arc<dyn Tool>) -> CatalogEntry {
    let schema = tool.parameters_schema();
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut params = Vec::new();
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (k, v) in props {
            let ty = v.get("type").and_then(Value::as_str).unwrap_or("any");
            let opt = if required.contains(&k.as_str()) {
                ""
            } else {
                "?"
            };
            params.push(format!("{k}{opt}: {ty}"));
        }
    }

    let sig = if params.is_empty() {
        format!("tools.{}()", tool.id())
    } else {
        format!("tools.{}({{ {} }})", tool.id(), params.join(", "))
    };
    let short_desc: String = tool
        .description()
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(140)
        .collect();

    CatalogEntry {
        name: tool.id().to_string(),
        signature: sig,
        description: short_desc,
    }
}

pub fn search_catalog(
    entries: &[CatalogEntry],
    query: &str,
    limit: usize,
    offset: usize,
) -> Vec<CatalogEntry> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        let mut sorted: Vec<CatalogEntry> = entries.to_vec();
        sorted.sort_by(|a, b| a.name.cmp(&b.name));
        return sorted
            .into_iter()
            .skip(offset)
            .take(limit.clamp(1, 50))
            .collect();
    }

    let q_tokens: Vec<String> = split_tokens(&q);
    let mut scored: Vec<(i32, &CatalogEntry)> = entries
        .iter()
        .filter_map(|e| {
            let name_l = e.name.to_ascii_lowercase();
            let desc_l = e.description.to_ascii_lowercase();
            let sig_l = e.signature.to_ascii_lowercase();
            let mut score = 0i32;
            if name_l == q {
                score += 100;
            } else if name_l.starts_with(&q) {
                score += 60;
            } else if name_l.contains(&q) {
                score += 40;
            }
            for tok in &q_tokens {
                if name_l.contains(tok.as_str()) {
                    score += 20;
                }
                if desc_l.contains(tok.as_str()) {
                    score += 8;
                }
                if sig_l.contains(tok.as_str()) {
                    score += 4;
                }
            }
            (score > 0).then_some((score, e))
        })
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    scored
        .into_iter()
        .skip(offset)
        .take(limit.clamp(1, 50))
        .map(|(_, e)| e.clone())
        .collect()
}

pub fn closest_tool_name<'a>(entries: &'a [CatalogEntry], query: &str) -> Option<&'a str> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return None;
    }
    entries
        .iter()
        .filter_map(|e| {
            let n = e.name.to_ascii_lowercase();
            let score = if n.starts_with(&q) || q.starts_with(&n) {
                30 + (n.len().min(q.len()) as i32)
            } else if n.contains(&q) || q.contains(&n) {
                20
            } else {
                let common = q.chars().filter(|c| n.contains(*c)).count() as i32;
                if common * 2 >= q.len() as i32 {
                    common
                } else {
                    0
                }
            };
            (score > 0).then_some((score, e.name.as_str()))
        })
        .max_by_key(|(s, _)| *s)
        .map(|(_, name)| name)
}

fn split_tokens(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in input.chars() {
        if !ch.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur).to_ascii_lowercase());
            }
            continue;
        }
        if ch.is_uppercase() && !cur.is_empty() {
            out.push(std::mem::take(&mut cur).to_ascii_lowercase());
        }
        cur.push(ch);
    }
    if !cur.is_empty() {
        out.push(cur.to_ascii_lowercase());
    }
    out
}
