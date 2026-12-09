use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::broadcast;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerationProgress {
    pub book_id: String,
    pub status: String, // "processing" | "paused" | "completed" | "error"
    pub chapter_index: i64,
    pub total_chapters: i64,
    pub chapter_title: String,
    pub provider: String,
    pub model: String,
    pub phase: String, // "prompt_eval" | "streaming" | "chunking" | "saving" | "retrying" | "completed" | "paused" | "error"
    pub milestone: String,
    pub chunk_current: Option<usize>,
    pub chunk_total: Option<usize>,
    pub attempt: usize,
    pub tokens_received: u64,
    pub chars_received: usize,
    pub tokens_per_sec: f64,
    pub elapsed_ms: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum StreamChunk<'a> {
    Thinking(&'a str, u64),
    Content(&'a str, u64),
}

/// Callback invoked whenever a streaming provider receives a thinking or content delta.
pub type StreamTokenCallback = Arc<dyn Fn(StreamChunk<'_>) + Send + Sync>;

/// Parses a partial JSON stream into human-friendly literary progress milestones.
pub fn detect_json_milestone(partial: &str, is_chunk_pass: bool) -> String {
    if is_chunk_pass {
        if partial.contains("\"entity_mentions\"") {
            let count = partial
                .split("\"entity_mentions\"")
                .nth(1)
                .map(|tail| tail.matches("\",\"").count() + usize::from(tail.contains('"')))
                .unwrap_or(0);
            return if count > 0 {
                format!("Noting excerpt entities ({count})...")
            } else {
                "Noting excerpt entities...".to_string()
            };
        }
        if partial.contains("\"events\"") {
            return "Extracting excerpt events...".to_string();
        }
        return "Summarizing chapter excerpt...".to_string();
    }

    if let Some(idx) = partial.find("\"entity_updates\"") {
        let tail = &partial[idx..];
        let count = tail.matches("\"canonical_name\"").count();
        return if count > 0 {
            format!("Extracting characters & objects ({count} found)...")
        } else {
            "Extracting characters & objects...".to_string()
        };
    }

    if let Some(idx) = partial.find("\"story_beats\"") {
        let tail = &partial[idx..];
        let count = tail.matches("\"text\"").count();
        return if count > 0 {
            format!("Updating Story So Far ({count} beats)...")
        } else {
            "Updating Story So Far...".to_string()
        };
    }

    if partial.contains("\"chapter_recap\"") {
        return "Drafting chapter recap...".to_string();
    }

    "Generating structured response...".to_string()
}

pub struct StreamMilestoneTracker {
    pub buffer: String,
    pub started_at: Instant,
    pub first_token_at: Option<Instant>,
    pub thinking_tokens: u64,
    pub content_tokens: u64,
    pub is_chunk_pass: bool,
}

impl StreamMilestoneTracker {
    pub fn new(is_chunk_pass: bool) -> Self {
        Self {
            buffer: String::new(),
            started_at: Instant::now(),
            first_token_at: None,
            thinking_tokens: 0,
            content_tokens: 0,
            is_chunk_pass,
        }
    }

    pub fn push(&mut self, chunk: StreamChunk<'_>) -> (String, String, u64, usize, f64, u64) {
        match chunk {
            StreamChunk::Thinking(delta, inc) => {
                if self.first_token_at.is_none() && !delta.is_empty() {
                    self.first_token_at = Some(Instant::now());
                }
                self.thinking_tokens = self.thinking_tokens.saturating_add(inc.max(1));
            }
            StreamChunk::Content(delta, inc) => {
                if self.first_token_at.is_none() && !delta.is_empty() {
                    self.first_token_at = Some(Instant::now());
                }
                self.buffer.push_str(delta);
                self.content_tokens = self.content_tokens.saturating_add(inc.max(1));
            }
        }

        let total_tokens = self.thinking_tokens + self.content_tokens;
        let elapsed_ms = self.started_at.elapsed().as_millis() as u64;
        let gen_secs = self
            .first_token_at
            .map(|t| t.elapsed().as_secs_f64())
            .unwrap_or(0.0);
        let tps = if gen_secs > 0.15 {
            ((total_tokens as f64 / gen_secs) * 10.0).round() / 10.0
        } else {
            0.0
        };

        let (phase, milestone) = if self.content_tokens == 0 && self.thinking_tokens > 0 {
            ("thinking".to_string(), "Model thinking...".to_string())
        } else {
            (
                if self.is_chunk_pass {
                    "chunking".to_string()
                } else {
                    "streaming".to_string()
                },
                detect_json_milestone(&self.buffer, self.is_chunk_pass),
            )
        };

        (phase, milestone, total_tokens, self.buffer.len(), tps, elapsed_ms)
    }
}

/// Manages per-book broadcast channels + latest progress snapshot for Axum SSE clients.
#[derive(Clone, Default)]
pub struct ProgressHub {
    inner: Arc<Mutex<HashMap<String, (broadcast::Sender<GenerationProgress>, Option<GenerationProgress>)>>>,
}

impl ProgressHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn publish(&self, event: GenerationProgress) {
        let mut map = self.inner.lock().unwrap();
        let entry = map
            .entry(event.book_id.clone())
            .or_insert_with(|| (broadcast::channel(64).0, None));
        entry.1 = Some(event.clone());
        let _ = entry.0.send(event);
    }

    pub fn subscribe(
        &self,
        book_id: &str,
    ) -> (Option<GenerationProgress>, broadcast::Receiver<GenerationProgress>) {
        let mut map = self.inner.lock().unwrap();
        let entry = map
            .entry(book_id.to_string())
            .or_insert_with(|| (broadcast::channel(64).0, None));
        (entry.1.clone(), entry.0.subscribe())
    }

    pub fn latest(&self, book_id: &str) -> Option<GenerationProgress> {
        let map = self.inner.lock().unwrap();
        map.get(book_id).and_then(|(_, last)| last.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_json_milestones() {
        assert_eq!(detect_json_milestone("{", false), "Generating structured response...");
        assert_eq!(
            detect_json_milestone(r#"{"chapter_recap": "Elena heard"#, false),
            "Drafting chapter recap..."
        );
        assert_eq!(
            detect_json_milestone(
                r#"{"chapter_recap": "ok", "story_beats": [{"text": "a", "paragraph": 1}, {"text": "b""#,
                false
            ),
            "Updating Story So Far (2 beats)..."
        );
        assert_eq!(
            detect_json_milestone(
                r#"{"chapter_recap": "ok", "story_beats": [], "entity_updates": [{"canonical_name": "Elena"}, {"canonical_name": "Marcus"}]"#,
                false
            ),
            "Extracting characters & objects (2 found)..."
        );
    }
}
