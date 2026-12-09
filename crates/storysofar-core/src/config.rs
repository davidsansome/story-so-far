use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub data_dir: PathBuf,
    pub server_host: String,
    pub server_port: u16,
    pub ollama_base_url: String,
    pub default_ollama_model: String,
    pub claude_cli_path: String,
    pub agy_cli_path: String,
    pub default_claude_model: String,
    pub default_agy_model: String,
    pub default_chunk_char_limit: usize,
    pub api_token: String,
    pub close_to_tray: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        let default_data_dir = std::env::var("STORYSOFAR_DATA_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_app_data_dir);

        Self {
            data_dir: default_data_dir,
            server_host: std::env::var("STORYSOFAR_HOST").unwrap_or_else(|_| "0.0.0.0".to_string()),
            server_port: std::env::var("STORYSOFAR_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(8000),
            ollama_base_url: std::env::var("OLLAMA_BASE_URL")
                .unwrap_or_else(|_| "http://localhost:11434".to_string()),
            default_ollama_model: std::env::var("STORYSOFAR_OLLAMA_MODEL")
                .unwrap_or_else(|_| "llama3.1:8b".to_string()),
            claude_cli_path: std::env::var("STORYSOFAR_CLAUDE_CLI")
                .unwrap_or_else(|_| "claude".to_string()),
            agy_cli_path: std::env::var("STORYSOFAR_AGY_CLI")
                .unwrap_or_else(|_| "agy".to_string()),
            default_claude_model: std::env::var("STORYSOFAR_CLAUDE_MODEL").unwrap_or_default(),
            default_agy_model: std::env::var("STORYSOFAR_AGY_MODEL").unwrap_or_default(),
            default_chunk_char_limit: std::env::var("STORYSOFAR_CHUNK_CHAR_LIMIT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(24_000),
            api_token: std::env::var("STORYSOFAR_API_TOKEN").unwrap_or_default(),
            close_to_tray: true,
        }
    }
}

pub fn default_app_data_dir() -> PathBuf {
    if let Some(proj) = ProjectDirs::from("com", "StorySoFar", "StorySoFar") {
        proj.data_dir().to_path_buf()
    } else {
        PathBuf::from("data")
    }
}

pub fn config_file_path() -> PathBuf {
    if let Some(proj) = ProjectDirs::from("com", "StorySoFar", "StorySoFar") {
        proj.config_dir().join("config.json")
    } else {
        PathBuf::from("storysofar.config.json")
    }
}

impl AppConfig {
    pub fn load_or_default() -> Self {
        let path = config_file_path();
        let mut cfg = if path.exists() {
            std::fs::read_to_string(&path)
                .ok()
                .and_then(|raw| serde_json::from_str::<AppConfig>(&raw).ok())
                .unwrap_or_default()
        } else {
            Self::default()
        };

        // Environment variable overrides always take precedence when explicitly set
        if let Ok(v) = std::env::var("STORYSOFAR_DATA_DIR") {
            if !v.trim().is_empty() {
                cfg.data_dir = PathBuf::from(v);
            }
        }
        if let Ok(v) = std::env::var("OLLAMA_BASE_URL") {
            if !v.trim().is_empty() {
                cfg.ollama_base_url = v;
            }
        }
        if let Ok(v) = std::env::var("STORYSOFAR_API_TOKEN") {
            cfg.api_token = v;
        }
        cfg
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = config_file_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("storysofar.db")
    }

    pub fn uploads_dir(&self) -> PathBuf {
        self.data_dir.join("uploads")
    }

    pub fn covers_dir(&self) -> PathBuf {
        self.data_dir.join("covers")
    }

    pub fn exports_dir(&self) -> PathBuf {
        self.data_dir.join("exports")
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        std::fs::create_dir_all(self.uploads_dir())?;
        std::fs::create_dir_all(self.covers_dir())?;
        std::fs::create_dir_all(self.exports_dir())?;
        Ok(())
    }

    pub fn for_temp_dir(dir: &Path) -> Self {
        Self {
            data_dir: dir.to_path_buf(),
            ..Self::default()
        }
    }
}
