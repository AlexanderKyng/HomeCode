use std::env;
use std::path::PathBuf;

use directories::ProjectDirs;

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data: PathBuf,
    pub config: PathBuf,
    pub cache: PathBuf,
    pub state: PathBuf,
    pub log: PathBuf,
    pub repos: PathBuf,
}

impl AppPaths {
    pub fn resolve() -> Self {
        let proj = ProjectDirs::from("", "", "homecode");

        let data = env_path("HOMECODE_DATA_DIR")
            .or_else(|| env_path("OPENCODE_DATA_DIR"))
            .or_else(|| env_path("XDG_DATA_HOME").map(|p| p.join("homecode")))
            .or_else(|| proj.as_ref().map(|p| p.data_local_dir().to_path_buf()))
            .unwrap_or_else(|| PathBuf::from(".homecode-data"));

        let config = env_path("HOMECODE_CONFIG_DIR")
            .or_else(|| env_path("OPENCODE_CONFIG_DIR"))
            .or_else(|| env_path("XDG_CONFIG_HOME").map(|p| p.join("homecode")))
            .or_else(|| proj.as_ref().map(|p| p.config_dir().to_path_buf()))
            .unwrap_or_else(|| PathBuf::from(".homecode-config"));

        let cache = env_path("HOMECODE_CACHE_DIR")
            .or_else(|| env_path("XDG_CACHE_HOME").map(|p| p.join("homecode")))
            .or_else(|| proj.as_ref().map(|p| p.cache_dir().to_path_buf()))
            .unwrap_or_else(|| data.join("cache"));

        let state = env_path("HOMECODE_STATE_DIR")
            .or_else(|| env_path("XDG_STATE_HOME").map(|p| p.join("homecode")))
            .or_else(|| {
                proj.as_ref()
                    .and_then(|p| p.state_dir().map(|s| s.to_path_buf()))
            })
            .unwrap_or_else(|| data.join("state"));

        let log = data.join("log");
        let repos = cache.join("repos");

        Self {
            data,
            config,
            cache,
            state,
            log,
            repos,
        }
    }

    pub fn database_path(&self) -> PathBuf {
        if let Some(override_path) = env_path("HOMECODE_DB").or_else(|| env_path("OPENCODE_DB")) {
            return override_path;
        }
        self.data.join("homecode.db")
    }

    pub fn auth_path(&self) -> PathBuf {
        self.data.join("auth.json")
    }
}

fn env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}
