use crate::config::AppConfig;
use crate::providers::{LLMProvider, ProviderError};
use async_trait::async_trait;
use ollama_rs::Ollama;
use serde_json::{json, Value};
use std::time::Duration;
use url::Url;

pub struct OllamaProvider {
    model: String,
    base_url: String,
    chunk_char_limit: usize,
    client: reqwest::Client,
}

impl OllamaProvider {
    pub fn new(config: &AppConfig, model: Option<String>) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(300))
            .build()
            .unwrap_or_default();
        Self {
            model: model.unwrap_or_else(|| config.default_ollama_model.clone()),
            base_url: config.ollama_base_url.trim_end_matches('/').to_string(),
            chunk_char_limit: config.default_chunk_char_limit.min(18_000),
            client,
        }
    }
}

#[async_trait]
impl LLMProvider for OllamaProvider {
    fn name(&self) -> &str {
        "ollama"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn chunk_char_limit(&self) -> usize {
        self.chunk_char_limit
    }

    async fn complete_raw(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        json_schema: &Value,
    ) -> Result<String, ProviderError> {
        let url = format!("{}/api/chat", self.base_url);
        let payload = json!({
            "model": self.model,
            "stream": false,
            "format": json_schema,
            "options": { "temperature": 0.2 },
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_prompt }
            ]
        });

        let resp = self
            .client
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| {
                ProviderError::Message(format!(
                    "Could not reach Ollama at {}. Is Ollama running? ({e})",
                    self.base_url
                ))
            })?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(ProviderError::Message(format!(
                "Ollama returned HTTP {}: {}",
                status.as_u16(),
                &text[..text.len().min(500)]
            )));
        }

        let body: Value = serde_json::from_str(&text)
            .map_err(|e| ProviderError::Message(format!("Invalid Ollama JSON response: {e}")))?;
        let content = body
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .trim();

        if content.is_empty() {
            return Err(ProviderError::Message(format!(
                "Ollama returned empty content: {}",
                &text[..text.len().min(300)]
            )));
        }

        Ok(content.to_string())
    }
}

/// Use `ollama-rs` to check reachability and list locally pulled models.
pub async fn list_ollama_models(base_url: &str) -> (bool, Vec<String>) {
    let parsed_url = match Url::parse(base_url) {
        Ok(u) => u,
        Err(_) => return (false, vec![]),
    };
    let ollama = Ollama::from_url(parsed_url);
    match tokio::time::timeout(Duration::from_secs(3), ollama.list_local_models()).await {
        Ok(Ok(models)) => {
            let names = models.into_iter().map(|m| m.name).collect();
            (true, names)
        }
        _ => (false, vec![]),
    }
}
