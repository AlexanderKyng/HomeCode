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

pub fn search_catalog(entries: &[CatalogEntry], query: &str, limit: usize, offset: usize) -> Vec<CatalogEntry> {
    let q = query.trim().to_ascii_lowercase();
    let mut filtered: Vec<&CatalogEntry> = if q.is_empty() {
        entries.iter().collect()
    } else {
        entries
            .iter()
            .filter(|e| {
                e.name.to_ascii_lowercase().contains(&q)
                    || e.description.to_ascii_lowercase().contains(&q)
                    || e.signature.to_ascii_lowercase().contains(&q)
            })
            .collect()
    };

    filtered.sort_by(|a, b| a.name.cmp(&b.name));
    filtered
        .into_iter()
        .skip(offset)
        .take(limit.clamp(1, 50))
        .cloned()
        .collect()
}
