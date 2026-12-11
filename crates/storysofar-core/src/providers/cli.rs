use crate::config::AppConfig;
use crate::models::ModelInfo;
use crate::progress::{StreamChunk, StreamTokenCallback};
use crate::providers::{CancelToken, LLMProvider, ProviderError};
use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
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

/// Extract streaming text/JSON/thinking delta from a `stream-json` NDJSON event line (Claude CLI / agy CLI).
/// Returns `(is_thinking, delta_text)`.
fn extract_stream_json_delta(obj: &Value) -> Option<(bool, String)> {
    // 1. Anthropic / Claude CLI `stream_event` wrapper
    if let Some(ev) = obj.get("event") {
        if let Some(delta) = ev.get("delta") {
            if let Some(th) = delta.get("thinking").and_then(|v| v.as_str()) {
                return Some((true, th.to_string()));
            }
            if let Some(t) = delta.get("text").and_then(|v| v.as_str()) {
                return Some((false, t.to_string()));
            }
            if let Some(pj) = delta.get("partial_json").and_then(|v| v.as_str()) {
                return Some((false, pj.to_string()));
            }
        }
    }
    // 2. Direct delta object
    if let Some(delta) = obj.get("delta") {
        if let Some(t) = delta.as_str() {
            return Some((false, t.to_string()));
        }
        if let Some(th) = delta.get("thinking").and_then(|v| v.as_str()) {
            return Some((true, th.to_string()));
        }
        if let Some(t) = delta.get("text").and_then(|v| v.as_str()) {
            return Some((false, t.to_string()));
        }
    }
    // 3. Assistant message content array (Claude CLI / agy CLI message chunk)
    if obj.get("type").and_then(|v| v.as_str()) == Some("assistant") {
        if let Some(blocks) = obj
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
        {
            let mut out = String::new();
            for blk in blocks {
                if let Some(t) = blk.get("text").and_then(|v| v.as_str()) {
                    out.push_str(t);
                } else if let Some(inp) = blk.get("input") {
                    if let Ok(s) = serde_json::to_string(inp) {
                        out.push_str(&s);
                    }
                }
            }
            if !out.is_empty() {
                return Some((false, out));
            }
        }
    }
    None
}

async fn terminate_child_process(child: &mut tokio::process::Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let mut tk = Command::new("taskkill");
        tk.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let _ = tk.status().await;
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

async fn run_cli_streaming(
    cli_path: &str,
    args: &[String],
    stdin_text: &str,
    timeout_secs: u64,
    on_token: Option<StreamTokenCallback>,
    cancel: Option<&CancelToken>,
) -> Result<String, ProviderError> {
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(ProviderError::Cancelled);
    }

    let resolved = resolve_cli_path(cli_path).ok_or_else(|| {
        ProviderError::Message(format!(
            "CLI executable '{cli_path}' was not found on PATH. Install it or configure its path."
        ))
    })?;

    let mut cmd = spawn_command(&resolved, args);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| ProviderError::Message(format!("Failed to launch CLI '{cli_path}': {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        let write_fut = async {
            let _ = stdin.write_all(stdin_text.as_bytes()).await;
            let _ = stdin.shutdown().await;
        };
        if let Some(tok) = cancel {
            tokio::select! {
                biased;
                _ = tok.cancelled() => {
                    drop(stdin);
                    terminate_child_process(&mut child).await;
                    return Err(ProviderError::Cancelled);
                }
                _ = write_fut => {}
            }
        } else {
            write_fut.await;
        }
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ProviderError::Message(format!("CLI '{cli_path}' has no stdout.")))?;
    let mut stderr = child.stderr.take();

    let stderr_task = tokio::spawn(async move {
        let mut buf = String::new();
        if let Some(ref mut err_pipe) = stderr {
            let _ = err_pipe.read_to_string(&mut buf).await;
        }
        buf
    });

    let deadline = tokio::time::sleep(Duration::from_secs(timeout_secs));
    tokio::pin!(deadline);

    let mut reader = BufReader::new(stdout).lines();
    let mut streamed_text = String::new();
    let mut final_result_line: Option<String> = None;
    let mut all_lines = Vec::new();

    loop {
        let next_line = if let Some(tok) = cancel {
            tokio::select! {
                biased;
                _ = tok.cancelled() => {
                    terminate_child_process(&mut child).await;
                    stderr_task.abort();
                    return Err(ProviderError::Cancelled);
                }
                _ = &mut deadline => {
                    terminate_child_process(&mut child).await;
                    stderr_task.abort();
                    return Err(ProviderError::Message(format!(
                        "CLI '{cli_path}' timed out after {timeout_secs}s."
                    )));
                }
                res = reader.next_line() => res,
            }
        } else {
            tokio::select! {
                _ = &mut deadline => {
                    terminate_child_process(&mut child).await;
                    stderr_task.abort();
                    return Err(ProviderError::Message(format!(
                        "CLI '{cli_path}' timed out after {timeout_secs}s."
                    )));
                }
                res = reader.next_line() => res,
            }
        };

        let Ok(Some(line)) = next_line else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        all_lines.push(trimmed.to_string());

        if let Ok(obj) = serde_json::from_str::<Value>(trimmed) {
            if let Some((is_thinking, delta)) = extract_stream_json_delta(&obj) {
                if !delta.is_empty() {
                    if !is_thinking {
                        streamed_text.push_str(&delta);
                    }
                    if let Some(ref cb) = on_token {
                        let est_tokens = ((delta.len().max(1) + 3) / 4) as u64;
                        if is_thinking {
                            cb(StreamChunk::Thinking(&delta, est_tokens));
                        } else {
                            cb(StreamChunk::Content(&delta, est_tokens));
                        }
                    }
                }
            }
            if obj.get("structured_output").is_some()
                || obj.get("type").and_then(|v| v.as_str()) == Some("result")
            {
                final_result_line = Some(trimmed.to_string());
            }
        }
    }

    let status = if let Some(tok) = cancel {
        tokio::select! {
            biased;
            _ = tok.cancelled() => {
                terminate_child_process(&mut child).await;
                stderr_task.abort();
                return Err(ProviderError::Cancelled);
            }
            _ = &mut deadline => {
                terminate_child_process(&mut child).await;
                stderr_task.abort();
                return Err(ProviderError::Message(format!(
                    "CLI '{cli_path}' timed out after {timeout_secs}s."
                )));
            }
            res = child.wait() => res.map_err(|e| ProviderError::Message(format!("CLI '{cli_path}' wait error: {e}")))?,
        }
    } else {
        tokio::select! {
            _ = &mut deadline => {
                terminate_child_process(&mut child).await;
                stderr_task.abort();
                return Err(ProviderError::Message(format!(
                    "CLI '{cli_path}' timed out after {timeout_secs}s."
                )));
            }
            res = child.wait() => res.map_err(|e| ProviderError::Message(format!("CLI '{cli_path}' wait error: {e}")))?,
        }
    };
    let stderr_str = stderr_task.await.unwrap_or_default();

    if !status.success() {
        let code = status.code().unwrap_or(-1);
        let detail = if !stderr_str.trim().is_empty() {
            stderr_str.trim().to_string()
        } else {
            all_lines.join("\n").chars().take(500).collect()
        };
        return Err(ProviderError::Message(format!(
            "CLI '{cli_path}' exited with code {code}: {detail}"
        )));
    }

    if let Some(res_line) = final_result_line {
        return Ok(res_line);
    }
    if !streamed_text.trim().is_empty() {
        return Ok(streamed_text);
    }
    let joined = all_lines.join("\n");
    if joined.trim().is_empty() {
        return Err(ProviderError::Message(format!(
            "CLI '{cli_path}' returned empty output. stderr: {}",
            stderr_str.trim().chars().take(300).collect::<String>()
        )));
    }
    Ok(joined)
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
        self.complete_raw_streaming(system_prompt, user_prompt, json_schema, None, None)
            .await
    }

    async fn complete_raw_streaming(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        json_schema: &Value,
        on_token: Option<StreamTokenCallback>,
        cancel: Option<&CancelToken>,
    ) -> Result<String, ProviderError> {
        let schema_str = serde_json::to_string(json_schema).unwrap_or_default();
        let mut args = vec![
            "-p".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
            "--include-partial-messages".into(),
            "--json-schema".into(),
            schema_str,
            "--system-prompt".into(),
            system_prompt.into(),
        ];
        if !self.model.is_empty() {
            args.push("--model".into());
            args.push(self.model.clone());
        }
        run_cli_streaming(&self.cli_path, &args, user_prompt, 600, on_token, cancel).await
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
        self.complete_raw_streaming(system_prompt, user_prompt, json_schema, None, None)
            .await
    }

    async fn complete_raw_streaming(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        json_schema: &Value,
        on_token: Option<StreamTokenCallback>,
        cancel: Option<&CancelToken>,
    ) -> Result<String, ProviderError> {
        let schema_str = serde_json::to_string(json_schema).unwrap_or_default();
        let mut args = vec![
            "-p".into(),
            "--output-format".into(),
            "stream-json".into(),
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
        run_cli_streaming(&self.cli_path, &args, &combined, 600, on_token, cancel).await
    }
}
