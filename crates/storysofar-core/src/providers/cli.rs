use crate::config::AppConfig;
use crate::models::ModelInfo;
use crate::providers::{LLMProvider, ProviderError};
use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::{timeout, Duration};

fn extended_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(path_env) = std::env::var("PATH") {
        dirs.extend(std::env::split_paths(&path_env));
    }

    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        if let Ok(env_key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey("Environment") {
            if let Ok(user_path) = env_key.get_value::<String, _>("Path") {
                dirs.extend(std::env::split_paths(&user_path));
            }
        }
        if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
            dirs.push(home.join(".local").join("bin"));
            let local_app = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("AppData").join("Local"));
            let roaming_app = std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("AppData").join("Roaming"));
            dirs.push(local_app.join("agy").join("bin"));
            dirs.push(roaming_app.join("npm"));
            dirs.push(local_app.join("Programs").join("Ollama"));
        }
    }

    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            dirs.push(home.join(".local").join("bin"));
        }
        dirs.push(PathBuf::from("/usr/local/bin"));
    }

    dirs
}

pub fn resolve_cli_path(cli_path: &str) -> Option<PathBuf> {
    let p = Path::new(cli_path);
    if p.components().count() > 1 {
        return p.is_file().then(|| p.to_path_buf());
    }

    #[cfg(windows)]
    let exts: &[&str] = &["", ".exe", ".cmd", ".bat"];
    #[cfg(not(windows))]
    let exts: &[&str] = &[""];

    for dir in extended_search_dirs() {
        for ext in exts {
            let candidate = dir.join(format!("{cli_path}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn is_cli_available(cli_path: &str) -> bool {
    resolve_cli_path(cli_path).is_some()
}

fn spawn_command(exe: &Path, args: &[String]) -> Command {
    #[cfg(windows)]
    {
        let ext = exe
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut cmd = if ext == "cmd" || ext == "bat" {
            let mut c = Command::new("cmd.exe");
            c.arg("/C").arg(exe);
            c
        } else {
            Command::new(exe)
        };
        cmd.args(args);
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new(exe);
        cmd.args(args);
        cmd
    }
}

async fn run_cli_with_stdin(
    cli_path: &str,
    args: &[String],
    stdin_text: &str,
    timeout_secs: u64,
) -> Result<String, ProviderError> {
    let resolved = resolve_cli_path(cli_path).ok_or_else(|| {
        ProviderError::Message(format!(
            "CLI executable '{cli_path}' was not found on PATH. Install it or configure its path."
        ))
    })?;

    let mut cmd = spawn_command(&resolved, args);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| ProviderError::Message(format!("Failed to launch CLI '{cli_path}': {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(stdin_text.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let output = timeout(Duration::from_secs(timeout_secs), child.wait_with_output())
        .await
        .map_err(|_| {
            ProviderError::Message(format!("CLI '{cli_path}' timed out after {timeout_secs}s."))
        })?
        .map_err(|e| ProviderError::Message(format!("CLI '{cli_path}' I/O error: {e}")))?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    if !output.status.success() {
        let code = output.status.code().unwrap_or(-1);
        let detail = if !stderr.is_empty() {
            stderr
        } else {
            stdout.chars().take(500).collect()
        };
        return Err(ProviderError::Message(format!(
            "CLI '{cli_path}' exited with code {code}: {detail}"
        )));
    }

    if stdout.is_empty() {
        return Err(ProviderError::Message(format!(
            "CLI '{cli_path}' returned empty output. stderr: {}",
            stderr.chars().take(300).collect::<String>()
        )));
    }

    Ok(stdout)
}

pub async fn list_agy_models(cli_path: &str) -> Vec<ModelInfo> {
    let Some(resolved) = resolve_cli_path(cli_path) else {
        return vec![];
    };
    let mut cmd = spawn_command(&resolved, &["models".to_string()]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = match timeout(Duration::from_secs(15), cmd.output()).await {
        Ok(Ok(o)) => o,
        _ => return vec![],
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut models = vec![ModelInfo {
        id: "".into(),
        label: "Default (CLI setting)".into(),
    }];
    let mut seen: HashSet<String> = HashSet::from(["".into()]);

    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() || line.to_lowercase().starts_with("fetching") {
            continue;
        }
        let (mid, label) = if let Some((a, b)) = line.split_once('\t') {
            (a.trim().to_string(), b.trim().to_string())
        } else {
            let mut parts = line.splitn(2, char::is_whitespace);
            let a = parts.next().unwrap_or("").trim().to_string();
            let b = parts.next().unwrap_or(&a).trim().to_string();
            (a, b)
        };
        if !mid.is_empty() && seen.insert(mid.clone()) {
            models.push(ModelInfo {
                label: if label.is_empty() { mid.clone() } else { label },
                id: mid,
            });
        }
    }
    models
}

pub async fn list_claude_models(cli_path: &str) -> Vec<ModelInfo> {
    let Some(resolved) = resolve_cli_path(cli_path) else {
        return vec![];
    };

    let mut models = vec![
        ModelInfo {
            id: "".into(),
            label: "Default (CLI setting)".into(),
        },
        ModelInfo {
            id: "sonnet".into(),
            label: "Sonnet (latest)".into(),
        },
        ModelInfo {
            id: "opus".into(),
            label: "Opus (latest)".into(),
        },
        ModelInfo {
            id: "haiku".into(),
            label: "Haiku (latest)".into(),
        },
    ];
    let mut seen: HashSet<String> = models.iter().map(|m| m.id.clone()).collect();

    let mut cmd = spawn_command(&resolved, &["--help".to_string()]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Ok(Ok(out)) = timeout(Duration::from_secs(8), cmd.output()).await {
        let help_txt = String::from_utf8_lossy(&out.stdout);
        static HELP_RE: OnceLock<Regex> = OnceLock::new();
        static ALIAS_RE: OnceLock<Regex> = OnceLock::new();
        let help_re = HELP_RE
            .get_or_init(|| Regex::new(r"--model\s+<model>[\s\S]{0,220}?\(e\.g\.\s*([^)]+)\)").unwrap());
        let alias_re = ALIAS_RE.get_or_init(|| Regex::new(r"(?i)'([a-z0-9._-]+)'").unwrap());
        if let Some(cap) = help_re.captures(&help_txt) {
            for acap in alias_re.captures_iter(&cap[1]) {
                let alias = &acap[1];
                let low = alias.to_lowercase();
                if seen.insert(low.clone()) {
                    let mut chars = alias.chars();
                    let label = match chars.next() {
                        Some(c) => format!("{}{} (latest)", c.to_uppercase(), chars.as_str()),
                        None => alias.to_string(),
                    };
                    models.push(ModelInfo { id: low, label });
                }
            }
        }
    }

    // Check ~/.claude/settings.json
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    if let Some(h) = home {
        let cfg_path = h.join(".claude").join("settings.json");
        if let Ok(raw) = std::fs::read_to_string(cfg_path) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                if let Some(m) = val.get("model").and_then(|v| v.as_str()).map(str::trim) {
                    if !m.is_empty() && seen.insert(m.to_string()) {
                        models.insert(
                            1,
                            ModelInfo {
                                id: m.to_string(),
                                label: format!("{m} (configured)"),
                            },
                        );
                    }
                }
            }
        }
    }

    models
}

pub struct ClaudeCliProvider {
    model: String,
    cli_path: String,
}

impl ClaudeCliProvider {
    pub fn new(config: &AppConfig, model: Option<String>) -> Self {
        Self {
            model: model.unwrap_or_else(|| config.default_claude_model.clone()),
            cli_path: config.claude_cli_path.clone(),
        }
    }
}

#[async_trait]
impl LLMProvider for ClaudeCliProvider {
    fn name(&self) -> &str {
        "claude_cli"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn chunk_char_limit(&self) -> usize {
        80_000
    }

    async fn complete_raw(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        json_schema: &Value,
    ) -> Result<String, ProviderError> {
        let schema_str = serde_json::to_string(json_schema).unwrap_or_default();
        let mut args = vec![
            "-p".into(),
            "--output-format".into(),
            "json".into(),
            "--json-schema".into(),
            schema_str,
            "--system-prompt".into(),
            system_prompt.into(),
        ];
        if !self.model.is_empty() {
            args.push("--model".into());
            args.push(self.model.clone());
        }
        run_cli_with_stdin(&self.cli_path, &args, user_prompt, 300).await
    }
}

pub struct AgyCliProvider {
    model: String,
    cli_path: String,
}

impl AgyCliProvider {
    pub fn new(config: &AppConfig, model: Option<String>) -> Self {
        Self {
            model: model.unwrap_or_else(|| config.default_agy_model.clone()),
            cli_path: config.agy_cli_path.clone(),
        }
    }
}

#[async_trait]
impl LLMProvider for AgyCliProvider {
    fn name(&self) -> &str {
        "agy_cli"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn chunk_char_limit(&self) -> usize {
        80_000
    }

    async fn complete_raw(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        json_schema: &Value,
    ) -> Result<String, ProviderError> {
        let schema_str = serde_json::to_string(json_schema).unwrap_or_default();
        let mut args = vec![
            "-p".into(),
            "--output-format".into(),
            "json".into(),
            "--json-schema".into(),
            schema_str,
        ];
        if !self.model.is_empty() {
            args.push("--model".into());
            args.push(self.model.clone());
        }
        let combined = format!(
            "SYSTEM INSTRUCTIONS:\n{system_prompt}\n\nUSER TASK:\n{user_prompt}\n\nReturn ONLY a valid JSON object matching the schema."
        );
        run_cli_with_stdin(&self.cli_path, &args, &combined, 300).await
    }
}
