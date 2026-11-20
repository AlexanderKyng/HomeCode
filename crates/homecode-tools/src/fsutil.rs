use std::path::{Path, PathBuf};
use std::sync::Arc;

use dashmap::DashMap;
use once_cell::sync::Lazy;
use tokio::sync::Mutex;

use homecode_core::id::{self, Prefix};

static FILE_LOCKS: Lazy<DashMap<PathBuf, Arc<Mutex<()>>>> = Lazy::new(DashMap::new);

/// Process-wide per-file async lock. All mutating tools (`edit`, `write`,
/// `apply_patch`) must hold this lock for a path for the whole
/// read-modify-write cycle so concurrent mutations of the same file
/// serialize instead of interleaving.
pub fn file_lock(path: &Path) -> Arc<Mutex<()>> {
    FILE_LOCKS
        .entry(path.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Acquire locks for several paths at once. Paths are sorted and locked in
/// that order so concurrent multi-file operations cannot deadlock.
pub async fn file_locks(paths: &[PathBuf]) -> Vec<tokio::sync::OwnedMutexGuard<()>> {
    let mut v: Vec<PathBuf> = paths.to_vec();
    v.sort();
    v.dedup();
    let mut guards = Vec::with_capacity(v.len());
    for p in v {
        guards.push(file_lock(&p).lock_owned().await);
    }
    guards
}

/// Write `content` to `path` atomically: write to a temp file in the same
/// directory, then rename over the target. A crash mid-write can never leave
/// a partially written file at `path`.
pub async fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("Failed to create dir '{}': {e}", parent.display()))?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        id::ascending(Prefix::Tool)
    ));
    let write_res = async {
        tokio::fs::write(&tmp, content)
            .await
            .map_err(|e| format!("Failed to write temp file '{}': {e}", tmp.display()))?;
        tokio::fs::rename(&tmp, path)
            .await
            .map_err(|e| format!("Failed to rename temp file to '{}': {e}", path.display()))
    }
    .await;
    if write_res.is_err() {
        let _ = tokio::fs::remove_file(&tmp).await;
    }
    write_res
}

pub async fn read_to_string(path: &Path) -> Result<String, String> {
    tokio::fs::read(path)
        .await
        .map_err(|e| format!("Failed to read '{}': {e}", path.display()))
        .and_then(|bytes| {
            String::from_utf8(bytes)
                .map_err(|_| format!("File '{}' is not valid UTF-8", path.display()))
        })
}
