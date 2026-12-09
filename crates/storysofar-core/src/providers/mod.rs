pub mod cli;
pub mod ollama;

use crate::config::AppConfig;
use crate::models::{ModelInfo, ProviderInfo};
use crate::progress::{StreamChunk, StreamTokenCallback};
use async_trait::async_trait;
use regex::Regex;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::sync::{Arc, OnceLock};
use thiserror::Error;
use tokio::time::{sleep, Duration};

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("{0}")]
    Message(String),
}

/// Extract and parse a JSON object from raw LLM or CLI envelope output.
pub fn extract_json_object(raw: &str) -> Result<Value, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("Empty response from model.".to_string());
    }

    let mut parsed: Option<Value> = serde_json::from_str(text).ok();

    if parsed.is_none() {
        static FENCE_RE: OnceLock<Regex> = OnceLock::new();
        let fence_re =
            FENCE_RE.get_or_init(|| Regex::new(r"(?is)```(?:json)?\s*([\s\S]*?)\s*```").unwrap());
        if let Some(cap) = fence_re.captures(text) {
            if let Ok(v) = serde_json::from_str::<Value>(cap[1].trim()) {
                parsed = Some(v);
            }
        }
    }

    if parsed.is_none() {
        if let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) {
            if end > start {
                parsed = Some(
                    serde_json::from_str::<Value>(&text[start..=end])
                        .map_err(|e| format!("Invalid JSON slice: {e}"))?,
                );
            }
        }
    }

    let val = parsed.ok_or_else(|| "Could not locate valid JSON object in response.".to_string())?;

    // Unwrap common CLI JSON envelopes (Claude CLI / agy CLI)
    if let Value::Object(ref map) = val {
        if let Some(so) = map.get("structured_output") {
            if so.is_object() {
                return Ok(so.clone());
            }
        }
        if map.contains_key("result") && map.contains_key("type") && map.len() <= 15 {
            if let Some(inner) = map.get("result") {
                if inner.is_object() {
                    return Ok(inner.clone());
                }
                if let Some(s) = inner.as_str() {
                    return extract_json_object(s);
                }
            }
        }
        if let Some(Value::String(resp)) = map.get("response") {
            if !map.contains_key("chapter_recap") {
                return extract_json_object(resp);
            }
        }
    }

    Ok(val)
}

#[async_trait]
pub trait LLMProvider: Send + Sync {
    fn name(&self) -> &str;
    fn model(&self) -> &str;
    fn chunk_char_limit(&self) -> usize {
        24_000
    }

    async fn complete_raw(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        json_schema: &Value,
    ) -> Result<String, ProviderError>;

    async fn complete_raw_streaming(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        json_schema: &Value,
        on_token: Option<StreamTokenCallback>,
    ) -> Result<String, ProviderError> {
        let out = self
            .complete_raw(system_prompt, user_prompt, json_schema)
            .await?;
        if let Some(cb) = on_token {
            cb(StreamChunk::Content(&out, ((out.len().max(1) + 3) / 4) as u64));
        }
        Ok(out)
    }
}

pub async fn generate_structured<T: DeserializeOwned + JsonSchema>(
    provider: &dyn LLMProvider,
    system_prompt: &str,
    user_prompt: &str,
    max_retries: usize,
) -> Result<T, ProviderError> {
    generate_structured_streaming(provider, system_prompt, user_prompt, max_retries, None, None)
        .await
}

pub type AttemptCallback = Arc<dyn Fn(usize, Option<&str>) + Send + Sync>;

pub async fn generate_structured_streaming<T: DeserializeOwned + JsonSchema>(
    provider: &dyn LLMProvider,
    system_prompt: &str,
    user_prompt: &str,
    max_retries: usize,
    on_token: Option<StreamTokenCallback>,
    on_attempt: Option<AttemptCallback>,
) -> Result<T, ProviderError> {
    let schema_obj = schemars::schema_for!(T);
    let schema_val = serde_json::to_value(&schema_obj)
        .map_err(|e| ProviderError::Message(format!("Failed to serialize schema: {e}")))?;

    let mut current_prompt = user_prompt.to_string();
    let mut last_err = String::new();

    for attempt in 0..=max_retries {
        if let Some(ref cb) = on_attempt {
            cb(
                attempt + 1,
                if attempt > 0 {
                    Some(last_err.as_str())
                } else {
                    None
                },
            );
        }
        match provider
            .complete_raw_streaming(system_prompt, &current_prompt, &schema_val, on_token.clone())
            .await
        {
            Ok(raw) => match extract_json_object(&raw) {
                Ok(data) => match serde_json::from_value::<T>(data) {
                    Ok(parsed) => return Ok(parsed),
                    Err(e) => {
                        last_err = e.to_string();
                    }
                },
                Err(e) => {
                    last_err = e;
                }
            },
            Err(e) => {
                last_err = e.to_string();
                if attempt < max_retries {
                    sleep(Duration::from_millis(1500 * (attempt as u64 + 1))).await;
                    continue;
                } else {
                    return Err(e);
                }
            }
        }

        if attempt < max_retries {
            current_prompt = format!(
                "{user_prompt}\n\nPREVIOUS ATTEMPT FAILED JSON/SCHEMA VALIDATION WITH ERROR:\n{last_err}\nReturn ONLY a single valid JSON object matching the required schema, with no extra prose."
            );
            sleep(Duration::from_millis(500 * (attempt as u64 + 1))).await;
        }
    }

    Err(ProviderError::Message(format!(
        "{} failed to produce valid structured output after {} attempts: {last_err}",
        provider.name(),
        max_retries + 1
    )))
}

pub fn create_provider(
    config: &AppConfig,
    provider_name: &str,
    model_name: Option<&str>,
) -> Result<Arc<dyn LLMProvider>, ProviderError> {
    let model_opt = model_name.map(str::trim).filter(|s| !s.is_empty());
    match provider_name.trim().to_lowercase().as_str() {
        "ollama" => Ok(Arc::new(ollama::OllamaProvider::new(
            config,
            model_opt.map(str::to_string),
        ))),
        "claude_cli" => Ok(Arc::new(cli::ClaudeCliProvider::new(
            config,
            model_opt.map(str::to_string),
        ))),
        "agy_cli" => Ok(Arc::new(cli::AgyCliProvider::new(
            config,
            model_opt.map(str::to_string),
        ))),
        other => Err(ProviderError::Message(format!(
            "Unknown provider: {other}"
        ))),
    }
}

pub async fn detect_providers(config: &AppConfig) -> Vec<ProviderInfo> {
    let claude_ok = cli::is_cli_available(&config.claude_cli_path);
    let agy_ok = cli::is_cli_available(&config.agy_cli_path);

    let (ollama_res, claude_models, agy_models) = tokio::join!(
        ollama::list_ollama_models(&config.ollama_base_url),
        async {
            if claude_ok {
                cli::list_claude_models(&config.claude_cli_path).await
            } else {
                vec![]
            }
        },
        async {
            if agy_ok {
                cli::list_agy_models(&config.agy_cli_path).await
            } else {
                vec![]
            }
        },
    );

    let (ollama_ok, ollama_model_names) = ollama_res;
    let ollama_default = ollama_model_names
        .first()
        .cloned()
        .unwrap_or_else(|| config.default_ollama_model.clone());
    let ollama_models: Vec<ModelInfo> = ollama_model_names
        .into_iter()
        .map(|m| ModelInfo {
            label: m.clone(),
            id: m,
        })
        .collect();

    vec![
        ProviderInfo {
            id: "ollama".into(),
            label: "Ollama (Local)".into(),
            available: ollama_ok,
            reason: if ollama_ok {
                None
            } else {
                Some(format!("Not reachable at {}", config.ollama_base_url))
            },
            models: ollama_models,
            default_model: ollama_default,
        },
        ProviderInfo {
            id: "claude_cli".into(),
            label: "Claude Code CLI (Subscription)".into(),
            available: claude_ok,
            reason: if claude_ok {
                None
            } else {
                Some(format!("'{}' CLI not found on PATH", config.claude_cli_path))
            },
            models: claude_models,
            default_model: config.default_claude_model.clone(),
        },
        ProviderInfo {
            id: "agy_cli".into(),
            label: "Antigravity CLI (Gemini Subscription)".into(),
            available: agy_ok,
            reason: if agy_ok {
                None
            } else {
                Some(format!("'{}' CLI not found on PATH", config.agy_cli_path))
            },
            models: agy_models,
            default_model: config.default_agy_model.clone(),
        },
    ]
}
