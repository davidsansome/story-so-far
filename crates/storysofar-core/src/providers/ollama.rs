use crate::config::AppConfig;
use crate::progress::{StreamChunk, StreamTokenCallback};
use crate::providers::{CancelToken, LLMProvider, ProviderError};
use async_trait::async_trait;
use futures_util::StreamExt;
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
            .timeout(Duration::from_secs(600))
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
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(ProviderError::Cancelled);
        }

        let url = format!("{}/api/chat", self.base_url);
        let num_ctx: u32 = std::env::var("STORYSOFAR_OLLAMA_NUM_CTX")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(16_384);
        let payload = json!({
            "model": self.model,
            "stream": true,
            "format": json_schema,
            "options": {
                "temperature": 0.2,
                "num_ctx": num_ctx
            },
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_prompt }
            ]
        });

        let send_fut = self.client.post(&url).json(&payload).send();
        let resp = if let Some(tok) = cancel {
            tokio::select! {
                biased;
                _ = tok.cancelled() => return Err(ProviderError::Cancelled),
                res = send_fut => res,
            }
        } else {
            send_fut.await
        }
        .map_err(|e| {
            ProviderError::Message(format!(
                "Could not reach Ollama at {}. Is Ollama running? ({e})",
                self.base_url
            ))
        })?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(ProviderError::Message(format!(
                "Ollama returned HTTP {}: {}",
                status.as_u16(),
                &text[..text.len().min(500)]
            )));
        }

        let mut stream = resp.bytes_stream();
        let mut line_buf = String::new();
        let mut full_content = String::new();

        loop {
            let next_chunk = if let Some(tok) = cancel {
                tokio::select! {
                    biased;
                    _ = tok.cancelled() => return Err(ProviderError::Cancelled),
                    chunk = stream.next() => chunk,
                }
            } else {
                stream.next().await
            };
            let Some(chunk_res) = next_chunk else {
                break;
            };
            let bytes = chunk_res
                .map_err(|e| ProviderError::Message(format!("Ollama stream error: {e}")))?;
            line_buf.push_str(&String::from_utf8_lossy(&bytes));

            while let Some(nl) = line_buf.find('\n') {
                let line = line_buf[..nl].trim().to_string();
                line_buf.drain(..=nl);
                if line.is_empty() {
                    continue;
                }
                if let Ok(obj) = serde_json::from_str::<Value>(&line) {
                    if let Some(err) = obj.get("error").and_then(|v| v.as_str()) {
                        return Err(ProviderError::Message(format!("Ollama error: {err}")));
                    }
                    if let Some(thinking) = obj
                        .get("message")
                        .and_then(|m| m.get("thinking"))
                        .and_then(|c| c.as_str())
                    {
                        if !thinking.is_empty() {
                            if let Some(ref cb) = on_token {
                                cb(StreamChunk::Thinking(thinking, 1));
                            }
                        }
                    }
                    if let Some(delta) = obj
                        .get("message")
                        .and_then(|m| m.get("content"))
                        .and_then(|c| c.as_str())
                    {
                        if !delta.is_empty() {
                            full_content.push_str(delta);
                            if let Some(ref cb) = on_token {
                                cb(StreamChunk::Content(delta, 1));
                            }
                        }
                    }
                }
            }
        }

        // Flush any trailing line without newline
        let rem = line_buf.trim();
        if !rem.is_empty() {
            if let Ok(obj) = serde_json::from_str::<Value>(rem) {
                if let Some(delta) = obj
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_str())
                {
                    if !delta.is_empty() {
                        full_content.push_str(delta);
                        if let Some(ref cb) = on_token {
                            cb(StreamChunk::Content(delta, 1));
                        }
                    }
                }
            }
        }

        let trimmed = full_content.trim();
        if trimmed.is_empty() {
            return Err(ProviderError::Message(
                "Ollama returned empty streamed content.".into(),
            ));
        }
        Ok(trimmed.to_string())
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
