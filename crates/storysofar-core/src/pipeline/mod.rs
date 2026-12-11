use crate::config::AppConfig;
use crate::db::Database;
use crate::models::{
    ChapterDeltaOutput, ChunkNotesOutput, EntityEventInput, EntitySnapshotInput,
    EntitySnapshotView, StoryBeat, SEED_CATEGORIES,
};
use crate::progress::{
    GenerationProgress, ProgressHub, StreamChunk, StreamMilestoneTracker, StreamTokenCallback,
};
use crate::providers::{
    create_provider, generate_structured_streaming, AttemptCallback, CancelToken, LLMProvider,
    ProviderError,
};
use anyhow::{anyhow, Result};
use regex::Regex;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::error;
use uuid::Uuid;

fn system_prompt() -> String {
    format!(
        r#"You are StorySoFar, a meticulous, SPOILER-FREE literary continuity editor.
Your job is to process a book strictly one chapter at a time and produce a structured JSON update.

RULES:
1. ZERO SPOILERS: Only summarize facts explicitly revealed up through the end of the current chapter. Never guess, foreshadow, or reference anything outside the provided text and prior state.
2. GENERAL PLOT & RECENCY WEIGHTING:
   - `chapter_recap`: 1-2 concise paragraphs summarizing ONLY what happened in this chapter.
   - `story_beats`: An ordered list of individual sentences that together read as a cohesive **2-3 paragraph** overall "Story So Far" (assign `paragraph` = 1, 2, or 3 so sentences flow naturally as prose, NOT a chapter-by-chapter list).
     * WEIGHT RECENT CHAPTERS HIGHER: Condense distant/earlier chapters into brief high-level background sentences, while giving the most recent 1-2 chapters richer, fresher detail so a returning reader immediately remembers where things left off.
     * Each sentence MUST have `chapter_added`: preserve the original chapter number for carried-over earlier sentences (0 for prior-book series context), and set `chapter_added` to the current chapter number ONLY for sentences containing new information from this chapter.
3. INLINE CHARACTER & OBJECT TAGS:
   - Inside `story_beats[].text` and `chapter_recap`, tag notable characters and objects inline using `[[entity_id|Display Name]]` (using the exact `entity_id` from the registry).
   - For a brand-new character or object first introduced in THIS chapter (not yet in the registry), tag it as `[[Display Name]]` using the exact `canonical_name` you give it in `entity_updates`.
4. CHARACTERS & OBJECTS (`entity_updates`):
   - Track notable characters AND notable objects/world elements across any genre (towns, cities, planets, spaceships, species, factions, artifacts, technologies, institutions, etc.).
   - Seed categories: {}. You may introduce a new concise category (e.g., "Species", "Event", "Technology") if this book clearly warrants one, and always use `subtype` for specific genre tags (e.g., "Spaceship", "Planet", "Guild").
   - Assign `prominence`: "Major" (central to the plot), "Secondary" (notable/recurring), or "Minor" (briefly relevant). Skip completely trivial one-off background mentions.
   - DELTA ONLY: Only include entities that are newly introduced, updated, aliased, promoted, or merged in THIS chapter. Reuse the exact `entity_id` from the provided registry when updating an existing entity. Do NOT emit an update for an existing entity if it is only mentioned in passing with no new facts, relationships, or status changes.
   - ALIASES & MERGES: If an existing entity (e.g., "the Stranger") is revealed in this chapter to be another existing entity (e.g., "Marcus Vance"), emit the unified entity with `merged_from_ids` containing the old entity's `entity_id`, and include the old name in `aliases`.
   - CUMULATIVE `summary_so_far`: Write a concise 1-3 sentence cumulative summary of who/what this entity is and their key actions/history through the END of this chapter. When updating an existing entity, build on its prior `summary` from the registry (when provided) by preserving its core identity and key earlier actions/events, then folding in new developments from this chapter (condensing only if needed to stay 1-3 sentences). Do NOT erase earlier history when an entity's status changes (e.g., dies, departs, is captured) or when they are only briefly referenced.
   - Put the short present-tense state as of the end of this chapter (e.g., "Deceased", "Aboard the Meridian") in `current_status`, and reserve `chapter_event` for what specifically happened to/with this entity in THIS chapter.

Return ONLY valid JSON matching the requested schema."#,
        SEED_CATEGORIES.join(", ")
    )
}

const CHUNK_SYSTEM_PROMPT: &str = r#"You are extracting chronological plot and entity notes from one excerpt of a long book chapter.
Be concise, factual, and preserve all character/location/object names, aliases, and status changes.
Return ONLY valid JSON matching the schema."#;

fn slugify_id(name: &str) -> String {
    static SLUG_RE: OnceLock<Regex> = OnceLock::new();
    let re = SLUG_RE.get_or_init(|| Regex::new(r"[^a-z0-9]+").unwrap());
    let slug = re
        .replace_all(&name.to_lowercase(), "_")
        .trim_matches('_')
        .chars()
        .take(24)
        .collect::<String>();
    let slug = if slug.is_empty() {
        "entity".to_string()
    } else {
        slug
    };
    let suffix = &Uuid::new_v4().simple().to_string()[..6];
    format!("ent_{slug}_{suffix}")
}

fn split_into_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let paragraphs: Vec<&str> = text
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let mut chunks = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut cur_len = 0usize;

    for p in paragraphs {
        let p_chars = p.chars().count();
        if p_chars > max_chars {
            if !current.is_empty() {
                chunks.push(current.join("\n\n"));
                current.clear();
                cur_len = 0;
            }
            let chars: Vec<char> = p.chars().collect();
            for slice in chars.chunks(max_chars) {
                chunks.push(slice.iter().collect());
            }
            continue;
        }
        if cur_len + p_chars + 2 > max_chars && !current.is_empty() {
            chunks.push(current.join("\n\n"));
            current = vec![p.to_string()];
            cur_len = p_chars;
        } else {
            current.push(p.to_string());
            cur_len += p_chars + 2;
        }
    }
    if !current.is_empty() {
        chunks.push(current.join("\n\n"));
    }
    chunks
}

const REGISTRY_NAME_STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "from", "that", "this", "into", "over", "under", "about",
    "doctor", "prof", "professor", "captain", "commander", "general", "colonel", "major",
    "sergeant", "lieutenant", "admiral", "officer", "agent", "inspector", "detective",
    "lord", "lady", "king", "queen", "prince", "princess", "duke", "duchess", "baron",
    "count", "sir", "dame", "master", "mistress", "elder", "chief", "high", "grand",
    "saint", "father", "mother", "brother", "sister", "uncle", "aunt", "mister", "miss",
    "mrs", "ms", "mr", "dr", "st",
    "station", "planet", "city", "town", "village", "house", "order", "guild", "empire",
    "kingdom", "republic", "federation", "council", "ship", "vessel", "starship", "base",
];

fn tokenize_words(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn name_matches_chapter(name: &str, chapter_lower: &str, chapter_words: &HashSet<String>) -> bool {
    let trimmed = name.trim().to_lowercase();
    if trimmed.is_empty() {
        return false;
    }

    let tokens: Vec<&str> = trimmed
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();

    if tokens.is_empty() {
        return false;
    }

    if tokens.len() == 1 {
        return chapter_words.contains(tokens[0]);
    }

    if chapter_lower.contains(&trimmed) {
        return true;
    }

    tokens.iter().any(|t| {
        t.chars().count() >= 4
            && !REGISTRY_NAME_STOPWORDS.contains(t)
            && chapter_words.contains(*t)
    })
}

fn entity_appears_in_chapter(
    entity: &EntitySnapshotView,
    chapter_lower: &str,
    chapter_words: &HashSet<String>,
) -> bool {
    if name_matches_chapter(&entity.canonical_name, chapter_lower, chapter_words) {
        return true;
    }
    entity
        .aliases
        .iter()
        .any(|alias| name_matches_chapter(alias, chapter_lower, chapter_words))
}

fn format_entity_registry(entities: &[EntitySnapshotView], chapter_text: &str) -> String {
    if entities.is_empty() {
        return "(None tracked yet — this is the start of the story.)".to_string();
    }
    let chapter_lower = chapter_text.to_lowercase();
    let chapter_words = tokenize_words(chapter_text);

    let compact: Vec<_> = entities
        .iter()
        .map(|e| {
            let mut obj = serde_json::Map::new();
            obj.insert("entity_id".into(), json!(e.entity_id));
            obj.insert("name".into(), json!(e.canonical_name));
            obj.insert("aliases".into(), json!(e.aliases));
            obj.insert("category".into(), json!(e.category));
            obj.insert("subtype".into(), json!(e.subtype));
            obj.insert("prominence".into(), json!(e.prominence));
            obj.insert("status".into(), json!(e.current_status));
            if !e.summary_so_far.is_empty()
                && entity_appears_in_chapter(e, &chapter_lower, &chapter_words)
            {
                obj.insert("summary".into(), json!(e.summary_so_far));
            }
            serde_json::Value::Object(obj)
        })
        .collect();
    serde_json::to_string(&compact).unwrap_or_else(|_| "[]".to_string())
}

fn dedupe_aliases(aliases: &[String], canonical_name: &str) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::from([canonical_name.trim().to_lowercase()]);
    let mut out = Vec::new();
    for a in aliases {
        let clean = a.trim();
        if !clean.is_empty() && seen.insert(clean.to_lowercase()) {
            out.push(clean.to_string());
        }
    }
    out
}

pub fn resolve_entity_tags(
    text: &str,
    valid_ids: &HashSet<String>,
    name_to_id: &HashMap<String, String>,
    merged_map: &HashMap<String, String>,
) -> String {
    if text.is_empty() || !text.contains("[[") {
        return text.to_string();
    }
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    let re = TAG_RE.get_or_init(|| Regex::new(r"\[\[([^\[\]]+)\]\]").unwrap());

    re.replace_all(text, |caps: &regex::Captures<'_>| {
        let inner = caps[1].trim();
        let (raw_ref, label) = match inner.split_once('|') {
            Some((r, l)) => (r.trim(), l.trim()),
            None => (inner, inner),
        };
        if label.is_empty() {
            return String::new();
        }
        let resolved_id = merged_map
            .get(raw_ref)
            .map(String::as_str)
            .unwrap_or(raw_ref);
        if valid_ids.contains(resolved_id) {
            return format!("[[{resolved_id}|{label}]]");
        }
        if let Some(eid) = name_to_id
            .get(&raw_ref.to_lowercase())
            .or_else(|| name_to_id.get(&label.to_lowercase()))
        {
            return format!("[[{eid}|{label}]]");
        }
        label.to_string()
    })
    .into_owned()
}

pub fn strip_entity_tags(text: &str) -> String {
    if text.is_empty() || !text.contains("[[") {
        return text.to_string();
    }
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    let re = TAG_RE.get_or_init(|| Regex::new(r"\[\[([^\[\]]+)\]\]").unwrap());
    re.replace_all(text, |caps: &regex::Captures<'_>| {
        let inner = caps[1].trim();
        match inner.split_once('|') {
            Some((_, l)) => l.trim().to_string(),
            None => inner.to_string(),
        }
    })
    .into_owned()
}

#[allow(clippy::too_many_arguments)]
fn make_stream_callbacks(
    hub: Option<&ProgressHub>,
    book_id: &str,
    chapter_index: i64,
    total_chapters: i64,
    chapter_title: &str,
    provider_name: &str,
    model_name: &str,
    chunk_info: Option<(usize, usize)>,
    is_chunk_pass: bool,
    cancel: &CancelToken,
) -> (Option<StreamTokenCallback>, Option<AttemptCallback>) {
    let Some(hub) = hub.cloned() else {
        return (None, None);
    };

    let tracker = Arc::new(Mutex::new(StreamMilestoneTracker::new(is_chunk_pass)));
    let last_emit = Arc::new(Mutex::new((Instant::now() - Duration::from_secs(1), String::new())));
    let current_attempt = Arc::new(Mutex::new(1usize));

    let bid = book_id.to_string();
    let title = chapter_title.to_string();
    let pname = provider_name.to_string();
    let mname = model_name.to_string();

    let hub_tok = hub.clone();
    let tracker_tok = tracker.clone();
    let last_emit_tok = last_emit.clone();
    let attempt_tok = current_attempt.clone();
    let bid_tok = bid.clone();
    let title_tok = title.clone();
    let pname_tok = pname.clone();
    let mname_tok = mname.clone();
    let cancel_tok = cancel.clone();
    let cancel_att = cancel.clone();

    let on_token: StreamTokenCallback = Arc::new(move |chunk: StreamChunk<'_>| {
        if cancel_tok.is_cancelled() {
            return;
        }
        let (phase, milestone, tokens, chars, tps, elapsed_ms) = {
            let mut tr = tracker_tok.lock().unwrap();
            tr.push(chunk)
        };
        let should_emit = {
            let mut le = last_emit_tok.lock().unwrap();
            if le.1 != milestone || le.0.elapsed() >= Duration::from_millis(120) {
                le.0 = Instant::now();
                le.1 = milestone.clone();
                true
            } else {
                false
            }
        };
        if should_emit {
            let attempt = *attempt_tok.lock().unwrap();
            hub_tok.publish(GenerationProgress {
                book_id: bid_tok.clone(),
                status: "processing".into(),
                chapter_index,
                total_chapters,
                chapter_title: title_tok.clone(),
                provider: pname_tok.clone(),
                model: mname_tok.clone(),
                phase,
                milestone,
                chunk_current: chunk_info.map(|c| c.0),
                chunk_total: chunk_info.map(|c| c.1),
                attempt,
                tokens_received: tokens,
                chars_received: chars,
                tokens_per_sec: tps,
                elapsed_ms,
                last_error: None,
            });
        }
    });

    let on_attempt: AttemptCallback = Arc::new(move |attempt: usize, retry_err: Option<&str>| {
        if cancel_att.is_cancelled() {
            return;
        }
        *current_attempt.lock().unwrap() = attempt;
        {
            let mut tr = tracker.lock().unwrap();
            *tr = StreamMilestoneTracker::new(is_chunk_pass);
        }
        {
            let mut le = last_emit.lock().unwrap();
            le.1.clear();
        }
        let (phase, milestone) = if attempt > 1 {
            (
                "retrying".to_string(),
                format!("Retrying schema validation (attempt {attempt}/3)..."),
            )
        } else if let Some((ci, ct)) = chunk_info {
            (
                "prompt_eval".to_string(),
                format!("Reading excerpt {ci}/{ct} (waiting for first token)..."),
            )
        } else {
            (
                "prompt_eval".to_string(),
                "Evaluating chapter prompt (waiting for first token)...".to_string(),
            )
        };

        hub.publish(GenerationProgress {
            book_id: bid.clone(),
            status: "processing".into(),
            chapter_index,
            total_chapters,
            chapter_title: title.clone(),
            provider: pname.clone(),
            model: mname.clone(),
            phase,
            milestone,
            chunk_current: chunk_info.map(|c| c.0),
            chunk_total: chunk_info.map(|c| c.1),
            attempt,
            tokens_received: 0,
            chars_received: 0,
            tokens_per_sec: 0.0,
            elapsed_ms: 0,
            last_error: retry_err.map(str::to_string),
        });
    });

    (Some(on_token), Some(on_attempt))
}

#[allow(clippy::too_many_arguments)]
async fn prepare_chapter_material(
    provider: &dyn LLMProvider,
    book_id: &str,
    book_title: &str,
    chapter_index: i64,
    total_chapters: i64,
    chapter_title: &str,
    chapter_text: &str,
    hub: Option<&ProgressHub>,
    cancel: &CancelToken,
) -> Result<(String, bool)> {
    let limit = provider.chunk_char_limit().max(4000);
    if chapter_text.chars().count() <= limit {
        return Ok((chapter_text.to_string(), false));
    }

    let chunks = split_into_chunks(chapter_text, (limit * 3) / 4);
    let mut combined_notes = Vec::new();
    let total_chunks = chunks.len();

    for (idx, chunk) in chunks.into_iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled.into());
        }
        let prompt = format!(
            "Book: {book_title}\nChapter: {chapter_title} (Excerpt {} of {total_chunks})\n\nEXCERPT TEXT:\n{chunk}",
            idx + 1
        );
        let (on_token, on_attempt) = make_stream_callbacks(
            hub,
            book_id,
            chapter_index,
            total_chapters,
            chapter_title,
            provider.name(),
            provider.model(),
            Some((idx + 1, total_chunks)),
            true,
            cancel,
        );
        let notes: ChunkNotesOutput = generate_structured_streaming(
            provider,
            CHUNK_SYSTEM_PROMPT,
            &prompt,
            2,
            on_token,
            on_attempt,
            Some(cancel),
        )
        .await?;

        let mut lines = vec![format!("### Excerpt {}/{total_chunks}", idx + 1)];
        if !notes.events.is_empty() {
            lines.push(format!(
                "Events:\n{}",
                notes
                    .events
                    .iter()
                    .map(|e| format!("- {e}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        if !notes.entity_mentions.is_empty() {
            lines.push(format!(
                "Entity Moments:\n{}",
                notes
                    .entity_mentions
                    .iter()
                    .map(|m| format!("- {m}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        combined_notes.push(lines.join("\n"));
    }

    Ok((combined_notes.join("\n\n"), true))
}

pub async fn process_book(
    db: &Database,
    book_id: &str,
    provider: Arc<dyn LLMProvider>,
    cancel_flag: Arc<AtomicBool>,
) -> Result<()> {
    process_book_with_progress(
        db,
        book_id,
        provider,
        CancelToken::from_flag(cancel_flag),
        None,
    )
    .await
}

pub async fn process_book_with_progress(
    db: &Database,
    book_id: &str,
    provider: Arc<dyn LLMProvider>,
    cancel: CancelToken,
    progress_hub: Option<ProgressHub>,
) -> Result<()> {
    let book = db
        .get_book(book_id)?
        .ok_or_else(|| anyhow!("Book not found: {book_id}"))?;

    let chapters = db.get_story_chapters(book_id)?;
    let total_chapters = chapters.len() as i64;
    if chapters.is_empty() {
        db.update_book_status(book_id, "error", Some("No readable story chapters found."), None, None)?;
        return Ok(());
    }

    db.update_book_status(
        book_id,
        "processing",
        None,
        Some(provider.name()),
        Some(provider.model()),
    )?;

    let latest_done = db.get_latest_generated_story_index(book_id)?;
    let ch0_snap = db.get_chapter_snapshot(book_id, 0)?;
    let prior_series_summary = ch0_snap.and_then(|s| s.prior_series_summary);
    let sys_prompt = system_prompt();
    let mut last_chapter_idx = latest_done;
    let mut last_chapter_title = String::new();

    let run_result: Result<()> = async {
        for ch in chapters {
            let story_idx = ch.story_index;
            if story_idx <= latest_done {
                continue;
            }
            last_chapter_idx = story_idx;
            last_chapter_title = ch.title.clone();

            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled.into());
            }

            let prev_snap = db.get_chapter_snapshot(book_id, story_idx - 1)?;
            let prev_beats: Vec<StoryBeat> = prev_snap
                .as_ref()
                .and_then(|s| serde_json::from_str(&s.story_beats_json).ok())
                .unwrap_or_default();

            let prev_story_block = if !prev_beats.is_empty() {
                serde_json::to_string(&prev_beats).unwrap_or_default()
            } else if let Some(ref s) = prev_snap {
                if !s.story_so_far.is_empty() {
                    s.story_so_far.clone()
                } else {
                    "(This is Chapter 1 — no prior events yet.)".to_string()
                }
            } else {
                "(This is Chapter 1 — no prior events yet.)".to_string()
            };

            let existing_entities =
                db.get_entities_at_chapter(book_id, story_idx - 1, true, None, None)?;
            let existing_by_id: HashMap<String, &EntitySnapshotView> = existing_entities
                .iter()
                .map(|e| (e.entity_id.clone(), e))
                .collect();
            let existing_by_name: HashMap<String, String> = existing_entities
                .iter()
                .map(|e| (e.canonical_name.trim().to_lowercase(), e.entity_id.clone()))
                .collect();

            let (material, was_chunked) = prepare_chapter_material(
                provider.as_ref(),
                book_id,
                &book.title,
                story_idx,
                total_chapters,
                &ch.title,
                &ch.text,
                progress_hub.as_ref(),
                &cancel,
            )
            .await?;
            let material_label = if was_chunked {
                "CHAPTER CHRONOLOGICAL NOTES (condensed from long chapter)"
            } else {
                "CHAPTER TEXT"
            };

            let part_line = ch
                .part_title
                .as_deref()
                .map(|p| format!("Part/Section: {p}\n"))
                .unwrap_or_default();
            let series_line = if story_idx == 1 {
                prior_series_summary
                    .as_deref()
                    .map(|s| format!("Prior Book(s) in Series Summary:\n{s}\n\n"))
                    .unwrap_or_default()
            } else {
                String::new()
            };

            let chapter_search_text = format!("{}\n{}", ch.title, ch.text);
            let user_prompt = format!(
                "Book: {} by {}\n{part_line}Current Chapter: #{story_idx} — {}\n\n{series_line}STORY SO FAR (through Chapter {}):\n{prev_story_block}\n\nKNOWN ENTITIES REGISTRY (as of Chapter {}):\n{}\n\n{material_label}:\n{material}",
                book.title,
                book.author,
                ch.title,
                story_idx - 1,
                story_idx - 1,
                format_entity_registry(&existing_entities, &chapter_search_text)
            );

            let (on_token, on_attempt) = make_stream_callbacks(
                progress_hub.as_ref(),
                book_id,
                story_idx,
                total_chapters,
                &ch.title,
                provider.name(),
                provider.model(),
                None,
                false,
                &cancel,
            );

            let delta: ChapterDeltaOutput = generate_structured_streaming(
                provider.as_ref(),
                &sys_prompt,
                &user_prompt,
                2,
                on_token,
                on_attempt,
                Some(&cancel),
            )
            .await?;

            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled.into());
            }

            if let Some(ref hub) = progress_hub {
                hub.publish(GenerationProgress {
                    book_id: book_id.to_string(),
                    status: "processing".into(),
                    chapter_index: story_idx,
                    total_chapters,
                    chapter_title: ch.title.clone(),
                    provider: provider.name().into(),
                    model: provider.model().into(),
                    phase: "saving".into(),
                    milestone: format!("Saving Chapter {story_idx} snapshot..."),
                    chunk_current: None,
                    chunk_total: None,
                    attempt: 1,
                    tokens_received: 0,
                    chars_received: 0,
                    tokens_per_sec: 0.0,
                    elapsed_ms: 0,
                    last_error: None,
                });
            }

            let mut entity_rows: Vec<EntitySnapshotInput> = Vec::new();
            let mut event_rows: Vec<EntityEventInput> = Vec::new();
            let mut seen_target_ids: HashSet<String> = HashSet::new();

            for upd in delta.entity_updates {
                let canon = upd.canonical_name.trim().to_string();
                if canon.is_empty() {
                    continue;
                }

                let eid = upd
                    .entity_id
                    .as_deref()
                    .filter(|id| existing_by_id.contains_key(*id))
                    .map(str::to_string)
                    .or_else(|| existing_by_name.get(&canon.to_lowercase()).cloned())
                    .unwrap_or_else(|| slugify_id(&canon));

                if !seen_target_ids.insert(eid.clone()) {
                    continue;
                }

                let mut merged_aliases = upd.aliases.clone();
                if let Some(prev_ent) = existing_by_id.get(&eid) {
                    merged_aliases.extend(prev_ent.aliases.iter().cloned());
                    if prev_ent.canonical_name.to_lowercase() != canon.to_lowercase() {
                        merged_aliases.push(prev_ent.canonical_name.clone());
                    }
                }

                for old_id in &upd.merged_from_ids {
                    if !old_id.is_empty() && *old_id != eid {
                        if let Some(old_ent) = existing_by_id.get(old_id) {
                            merged_aliases.push(old_ent.canonical_name.clone());
                            merged_aliases.extend(old_ent.aliases.iter().cloned());
                            entity_rows.push(EntitySnapshotInput {
                                entity_id: old_id.clone(),
                                canonical_name: old_ent.canonical_name.clone(),
                                aliases: old_ent.aliases.clone(),
                                category: old_ent.category.clone(),
                                subtype: old_ent.subtype.clone(),
                                prominence: old_ent.prominence.clone(),
                                current_status: format!("Merged into {canon}"),
                                summary_so_far: old_ent.summary_so_far.clone(),
                                is_merged_away: true,
                                merged_into_id: Some(eid.clone()),
                            });
                        }
                    }
                }

                let clean_aliases = dedupe_aliases(&merged_aliases, &canon);
                let prev_subtype = existing_by_id
                    .get(&eid)
                    .and_then(|e| e.subtype.clone());
                let resolved_subtype = {
                    let s = upd.subtype.trim();
                    if !s.is_empty() {
                        Some(s.to_string())
                    } else {
                        prev_subtype
                    }
                };

                let cat = upd.category.trim();
                entity_rows.push(EntitySnapshotInput {
                    entity_id: eid.clone(),
                    canonical_name: canon,
                    aliases: clean_aliases,
                    category: if cat.is_empty() {
                        "Lore/Concept".to_string()
                    } else {
                        cat.to_string()
                    },
                    subtype: resolved_subtype,
                    prominence: upd.prominence.as_str().to_string(),
                    current_status: upd.current_status.trim().to_string(),
                    summary_so_far: upd.summary_so_far.trim().to_string(),
                    is_merged_away: false,
                    merged_into_id: None,
                });

                let ev_txt = upd.chapter_event.trim();
                if !ev_txt.is_empty() {
                    event_rows.push(EntityEventInput {
                        entity_id: eid,
                        event_text: ev_txt.to_string(),
                    });
                }
            }

            // Build lookup of all active entities as of THIS chapter to resolve [[...]] tags
            let mut merged_map: HashMap<String, String> = HashMap::new();
            for er in &entity_rows {
                if er.is_merged_away {
                    if let Some(ref target) = er.merged_into_id {
                        merged_map.insert(er.entity_id.clone(), target.clone());
                    }
                }
            }

            let mut valid_ids: HashSet<String> = existing_entities
                .iter()
                .filter(|e| !merged_map.contains_key(&e.entity_id))
                .map(|e| e.entity_id.clone())
                .collect();
            let mut name_to_id: HashMap<String, String> = HashMap::new();
            for e in &existing_entities {
                let target_eid = merged_map
                    .get(&e.entity_id)
                    .cloned()
                    .unwrap_or_else(|| e.entity_id.clone());
                name_to_id.insert(e.canonical_name.trim().to_lowercase(), target_eid.clone());
                for al in &e.aliases {
                    name_to_id.insert(al.trim().to_lowercase(), target_eid.clone());
                }
            }
            for er in &entity_rows {
                if !er.is_merged_away {
                    valid_ids.insert(er.entity_id.clone());
                    name_to_id.insert(er.canonical_name.trim().to_lowercase(), er.entity_id.clone());
                    for al in &er.aliases {
                        name_to_id.insert(al.trim().to_lowercase(), er.entity_id.clone());
                    }
                }
            }

            let resolved_recap =
                resolve_entity_tags(delta.chapter_recap.trim(), &valid_ids, &name_to_id, &merged_map);
            for er in &mut entity_rows {
                if !er.is_merged_away {
                    er.summary_so_far = resolve_entity_tags(
                        &er.summary_so_far,
                        &valid_ids,
                        &name_to_id,
                        &merged_map,
                    );
                    er.current_status = resolve_entity_tags(
                        &er.current_status,
                        &valid_ids,
                        &name_to_id,
                        &merged_map,
                    );
                }
            }
            for ev in &mut event_rows {
                ev.event_text =
                    resolve_entity_tags(&ev.event_text, &valid_ids, &name_to_id, &merged_map);
            }

            let mut resolved_beats: Vec<StoryBeat> = Vec::new();
            for beat in delta.story_beats {
                let btxt = resolve_entity_tags(beat.text.trim(), &valid_ids, &name_to_id, &merged_map);
                if !btxt.is_empty() {
                    resolved_beats.push(StoryBeat {
                        text: btxt,
                        paragraph: beat.paragraph.max(1),
                        chapter_added: beat.chapter_added.clamp(0, story_idx),
                    });
                }
            }

            let plain_story_so_far = resolved_beats
                .iter()
                .map(|b| strip_entity_tags(&b.text))
                .collect::<Vec<_>>()
                .join(" ");

            db.save_chapter_result(
                book_id,
                story_idx,
                ch.id,
                &ch.title,
                &resolved_recap,
                &plain_story_so_far,
                prior_series_summary.as_deref(),
                provider.name(),
                provider.model(),
                &entity_rows,
                &event_rows,
                &resolved_beats,
            )?;
        }

        db.update_book_status(book_id, "completed", None, None, None)?;
        if let Some(ref hub) = progress_hub {
            hub.publish(GenerationProgress {
                book_id: book_id.to_string(),
                status: "completed".into(),
                chapter_index: total_chapters,
                total_chapters,
                chapter_title: last_chapter_title.clone(),
                provider: provider.name().into(),
                model: provider.model().into(),
                phase: "completed".into(),
                milestone: "All chapters generated!".into(),
                chunk_current: None,
                chunk_total: None,
                attempt: 1,
                tokens_received: 0,
                chars_received: 0,
                tokens_per_sec: 0.0,
                elapsed_ms: 0,
                last_error: None,
            });
        }
        Ok(())
    }
    .await;

    if let Err(err) = run_result {
        let is_cancelled = matches!(
            err.downcast_ref::<ProviderError>(),
            Some(ProviderError::Cancelled)
        ) || cancel.is_cancelled();

        if is_cancelled {
            let _ = db.update_book_status(book_id, "paused", None, None, None);
            if let Some(ref hub) = progress_hub {
                hub.publish(GenerationProgress {
                    book_id: book_id.to_string(),
                    status: "paused".into(),
                    chapter_index: last_chapter_idx,
                    total_chapters,
                    chapter_title: last_chapter_title,
                    provider: provider.name().into(),
                    model: provider.model().into(),
                    phase: "paused".into(),
                    milestone: "Generation paused.".into(),
                    chunk_current: None,
                    chunk_total: None,
                    attempt: 1,
                    tokens_received: 0,
                    chars_received: 0,
                    tokens_per_sec: 0.0,
                    elapsed_ms: 0,
                    last_error: None,
                });
            }
        } else {
            error!("Generation failed for book {book_id}: {err:?}");
            let msg = err.to_string();
            let _ = db.update_book_status(book_id, "error", Some(&msg), None, None);
            if let Some(ref hub) = progress_hub {
                hub.publish(GenerationProgress {
                    book_id: book_id.to_string(),
                    status: "error".into(),
                    chapter_index: last_chapter_idx,
                    total_chapters,
                    chapter_title: last_chapter_title,
                    provider: provider.name().into(),
                    model: provider.model().into(),
                    phase: "error".into(),
                    milestone: "Generation failed".into(),
                    chunk_current: None,
                    chunk_total: None,
                    attempt: 1,
                    tokens_received: 0,
                    chars_received: 0,
                    tokens_per_sec: 0.0,
                    elapsed_ms: 0,
                    last_error: Some(msg),
                });
            }
        }
    }

    Ok(())
}

struct RunningJob {
    handle: JoinHandle<()>,
    cancel: CancelToken,
    done_rx: watch::Receiver<bool>,
}

#[derive(Clone)]
pub struct BookGenerationManager {
    db: Database,
    jobs: Arc<Mutex<HashMap<String, RunningJob>>>,
    hub: ProgressHub,
}

impl BookGenerationManager {
    pub fn new(db: Database) -> Self {
        Self {
            db,
            jobs: Arc::new(Mutex::new(HashMap::new())),
            hub: ProgressHub::new(),
        }
    }

    pub fn progress_hub(&self) -> ProgressHub {
        self.hub.clone()
    }

    pub fn is_running(&self, book_id: &str) -> bool {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(job) = jobs.get(book_id) {
            if job.handle.is_finished() {
                jobs.remove(book_id);
                false
            } else {
                true
            }
        } else {
            false
        }
    }

    pub fn start(
        &self,
        config: &AppConfig,
        book_id: &str,
        provider_name: Option<&str>,
        model_name: Option<&str>,
    ) -> Result<bool> {
        if self.is_running(book_id) {
            return Ok(false);
        }

        let book = self
            .db
            .get_book(book_id)?
            .ok_or_else(|| anyhow!("Book not found: {book_id}"))?;

        let p_name = provider_name.unwrap_or(&book.provider_name);
        let m_name = model_name.or(Some(book.model_name.as_str()));
        let provider = create_provider(config, p_name, m_name).map_err(|e| anyhow!("{e}"))?;

        let cancel = CancelToken::new();
        let cancel_clone = cancel.clone();
        let (done_tx, done_rx) = watch::channel(false);
        let db = self.db.clone();
        let bid = book_id.to_string();
        let jobs_ref = self.jobs.clone();
        let hub = self.hub.clone();

        let handle = tokio::spawn(async move {
            let _ = process_book_with_progress(&db, &bid, provider, cancel_clone, Some(hub)).await;
            if let Ok(mut map) = jobs_ref.lock() {
                map.remove(&bid);
            }
            let _ = done_tx.send(true);
        });

        self.jobs.lock().unwrap().insert(
            book_id.to_string(),
            RunningJob {
                handle,
                cancel,
                done_rx,
            },
        );
        Ok(true)
    }

    pub async fn pause(&self, book_id: &str) -> bool {
        let maybe_wait = {
            let jobs = self.jobs.lock().unwrap();
            jobs.get(book_id).map(|job| {
                job.cancel.cancel();
                job.done_rx.clone()
            })
        };

        if let Some(mut done_rx) = maybe_wait {
            let _ = tokio::time::timeout(Duration::from_secs(3), async {
                if *done_rx.borrow_and_update() {
                    return;
                }
                while done_rx.changed().await.is_ok() {
                    if *done_rx.borrow() {
                        break;
                    }
                }
            })
            .await;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn sample_entity(id: &str, name: &str, aliases: &[&str], summary: &str) -> EntitySnapshotView {
        EntitySnapshotView {
            entity_id: id.to_string(),
            canonical_name: name.to_string(),
            aliases: aliases.iter().map(|s| s.to_string()).collect(),
            category: "Character".to_string(),
            subtype: Some("Scientist".to_string()),
            prominence: "Secondary".to_string(),
            current_status: "Deceased".to_string(),
            summary_so_far: summary.to_string(),
            last_updated_chapter: 10,
        }
    }

    #[test]
    fn registry_includes_summary_only_for_entities_in_chapter() {
        let entities = vec![
            sample_entity(
                "ent_erma",
                "Doctor Erma Lante",
                &[],
                "Lead scientist who created the Modified Humans.",
            ),
            sample_entity(
                "ent_marcus",
                "Marcus Vance",
                &["The Stranger"],
                "Elena's brother from Ganymede.",
            ),
            sample_entity(
                "ent_unused",
                "Doctor Kaelen",
                &[],
                "Unrelated character not in this chapter.",
            ),
        ];

        let chapter_text = "They reviewed Lante's old research notes while the doctor spoke with The Stranger.";
        let raw = format_entity_registry(&entities, chapter_text);
        let parsed: Vec<Value> = serde_json::from_str(&raw).unwrap();

        let erma = parsed.iter().find(|v| v["entity_id"] == "ent_erma").unwrap();
        assert_eq!(
            erma["summary"].as_str(),
            Some("Lead scientist who created the Modified Humans.")
        );

        let marcus = parsed.iter().find(|v| v["entity_id"] == "ent_marcus").unwrap();
        assert_eq!(
            marcus["summary"].as_str(),
            Some("Elena's brother from Ganymede.")
        );

        let unused = parsed.iter().find(|v| v["entity_id"] == "ent_unused").unwrap();
        assert!(unused.get("summary").is_none());
    }
}
