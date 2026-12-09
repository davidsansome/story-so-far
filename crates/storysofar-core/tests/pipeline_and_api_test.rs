use async_trait::async_trait;
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use storysofar_core::config::AppConfig;
use storysofar_core::db::Database;
use storysofar_core::models::{ParsedBook, ParsedChapter};
use storysofar_core::pipeline::process_book;
use storysofar_core::providers::{LLMProvider, ProviderError};
use storysofar_core::server::{build_router, AppState};
use tempfile::TempDir;
use tower::ServiceExt;

struct FakeLLMProvider {
    chunk_limit: usize,
    chunk_calls: AtomicUsize,
}

impl FakeLLMProvider {
    fn new(chunk_limit: usize) -> Self {
        Self {
            chunk_limit,
            chunk_calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl LLMProvider for FakeLLMProvider {
    fn name(&self) -> &str {
        "fake"
    }
    fn model(&self) -> &str {
        "fake-1"
    }
    fn chunk_char_limit(&self) -> usize {
        self.chunk_limit
    }

    async fn complete_raw(
        &self,
        _system_prompt: &str,
        user_prompt: &str,
        _json_schema: &Value,
    ) -> Result<String, ProviderError> {
        if user_prompt.contains("EXCERPT TEXT:") {
            self.chunk_calls.fetch_add(1, Ordering::Relaxed);
            return Ok(json!({
                "events": ["An excerpt event occurred."],
                "entity_mentions": ["Elena investigated the signal."]
            })
            .to_string());
        }

        if user_prompt.contains("Current Chapter: #1 —") && user_prompt.contains("Book: Starlight Drift") {
            return Ok(json!({
                "chapter_recap": "[[Elena Vance]] heard a signal from [[Europa Station]] while [[The Stranger]] boarded.",
                "story_beats": [
                    {
                        "text": "[[Elena Vance]] detected a mysterious pulse from [[Europa Station]].",
                        "paragraph": 1,
                        "chapter_added": 1
                    },
                    {
                        "text": "[[The Stranger]] slipped aboard the Meridian before departure.",
                        "paragraph": 1,
                        "chapter_added": 1
                    }
                ],
                "entity_updates": [
                    {
                        "entity_id": null,
                        "merged_from_ids": [],
                        "canonical_name": "Elena Vance",
                        "aliases": ["Captain Vance"],
                        "category": "Character",
                        "subtype": "Starship Captain",
                        "prominence": "Major",
                        "current_status": "Aboard the Meridian",
                        "summary_so_far": "Captain of the starship Meridian.",
                        "chapter_event": "Heard the strange pulse from Europa Station."
                    },
                    {
                        "entity_id": null,
                        "merged_from_ids": [],
                        "canonical_name": "The Stranger",
                        "aliases": [],
                        "category": "Character",
                        "subtype": "Mysterious Stowaway",
                        "prominence": "Secondary",
                        "current_status": "Hiding on lower decks",
                        "summary_so_far": "A hooded figure who boarded at the last airlock.",
                        "chapter_event": "Boarded the Meridian and vanished."
                    },
                    {
                        "entity_id": null,
                        "merged_from_ids": [],
                        "canonical_name": "Europa Station",
                        "aliases": [],
                        "category": "Location",
                        "subtype": "Orbital Research Hub",
                        "prominence": "Minor",
                        "current_status": "Active",
                        "summary_so_far": "A remote station orbiting Europa.",
                        "chapter_event": "Emitted an unexplained pulse."
                    }
                ]
            })
            .to_string());
        }

        if user_prompt.contains("Current Chapter: #2 —") && user_prompt.contains("Book: Starlight Drift") {
            // Find the existing entity_id for "The Stranger" from the prompt registry
            let stranger_id = extract_id_from_prompt(user_prompt, "The Stranger").unwrap_or_default();
            let elena_id = extract_id_from_prompt(user_prompt, "Elena Vance").unwrap_or_default();
            return Ok(json!({
                "chapter_recap": format!("[[{elena_id}|Elena]] discovered [[The Stranger]] is actually [[Marcus Vance]]."),
                "story_beats": [
                    {
                        "text": format!("[[{elena_id}|Elena Vance]] heard a signal from Europa Station and departed."),
                        "paragraph": 1,
                        "chapter_added": 1
                    },
                    {
                        "text": "The stowaway revealed himself as [[Marcus Vance]], carrying a core from Ganymede.",
                        "paragraph": 2,
                        "chapter_added": 2
                    }
                ],
                "entity_updates": [
                    {
                        "entity_id": null,
                        "merged_from_ids": [stranger_id],
                        "canonical_name": "Marcus Vance",
                        "aliases": ["The Stranger"],
                        "category": "Character",
                        "subtype": "Ganymede Archivist",
                        "prominence": "Major",
                        "current_status": "Allied with Elena",
                        "summary_so_far": "Elena's brother who boarded disguised as The Stranger.",
                        "chapter_event": "Revealed his identity and handed over the encrypted core."
                    }
                ]
            })
            .to_string());
        }

        // Book 2 Chapter 1
        let elena_id = extract_id_from_prompt(user_prompt, "Elena Vance").unwrap_or_default();
        Ok(json!({
            "chapter_recap": format!("[[{elena_id}|Elena Vance]] arrived at Titan Dock."),
            "story_beats": [
                {
                    "text": format!("Continuing from Book 1, [[{elena_id}|Elena Vance]] reached Titan Dock."),
                    "paragraph": 1,
                    "chapter_added": 1
                }
            ],
            "entity_updates": [
                {
                    "entity_id": elena_id,
                    "merged_from_ids": [],
                    "canonical_name": "Elena Vance",
                    "aliases": [],
                    "category": "Character",
                    "subtype": "Starship Captain",
                    "prominence": "Major",
                    "current_status": "Docked at Titan",
                    "summary_so_far": "Veteran captain now investigating the Ganymede core at Titan.",
                    "chapter_event": "Docked the Meridian at Titan."
                }
            ]
        })
        .to_string())
    }
}

fn extract_id_from_prompt(prompt: &str, name: &str) -> Option<String> {
    let start = prompt.find("KNOWN ENTITIES REGISTRY")?;
    let json_start = prompt[start..].find('[')? + start;
    let json_end = prompt[json_start..].find("]\n")? + json_start + 1;
    let arr: Vec<Value> = serde_json::from_str(&prompt[json_start..json_end]).ok()?;
    for item in arr {
        if item.get("name").and_then(|v| v.as_str()) == Some(name) {
            return item
                .get("entity_id")
                .and_then(|v| v.as_str())
                .map(str::to_string);
        }
    }
    None
}

fn make_test_book(title: &str, ch1_text: &str, ch2_text: Option<&str>) -> ParsedBook {
    let mut chapters = vec![ParsedChapter {
        raw_index: 1,
        story_index: Some(1),
        title: "Chapter 1: The Signal".into(),
        part_title: Some("Part I".into()),
        source_ref: Some("ch1.xhtml".into()),
        text: ch1_text.into(),
        word_count: ch1_text.split_whitespace().count() as i64,
        is_skipped: false,
        skip_reason: None,
    }];
    if let Some(c2) = ch2_text {
        chapters.push(ParsedChapter {
            raw_index: 2,
            story_index: Some(2),
            title: "Chapter 2: Europa Orbit".into(),
            part_title: Some("Part I".into()),
            source_ref: Some("ch2.xhtml".into()),
            text: c2.into(),
            word_count: c2.split_whitespace().count() as i64,
            is_skipped: false,
            skip_reason: None,
        });
    }
    ParsedBook {
        title: title.into(),
        author: "Tchaikovsky, Adrian".into(),
        series_name: Some("Orbital Chronicles".into()),
        series_order: Some(1.0),
        language: Some("en".into()),
        description: None,
        isbn: Some("9780316129084".into()),
        asin: Some("B00UBL1ETE".into()),
        source_format: "epub".into(),
        cover_bytes: None,
        cover_ext: None,
        chapters,
    }
}

#[tokio::test]
async fn test_zero_spoiler_boundaries_merges_series_and_chunking() {
    let tmp = TempDir::new().unwrap();
    let db = Database::new(tmp.path().join("storysofar.db")).unwrap();

    // Long Chapter 1 to trigger chunking (> 4000 chars)
    let long_ch1 = "Elena Vance stood on the bridge listening to the signal from Europa Station. ".repeat(80);
    let book1 = make_test_book("Starlight Drift", &long_ch1, Some("The stranger revealed himself as Marcus Vance."));
    let b1_id = db
        .create_book(&book1, "starlight.epub", "fake", "fake-1", None, None, None, Some("deadbeef00112233445566778899aabb"))
        .unwrap();

    let provider = Arc::new(FakeLLMProvider::new(4000));
    process_book(&db, &b1_id, provider.clone(), Arc::new(AtomicBool::new(false)))
        .await
        .unwrap();

    assert!(provider.chunk_calls.load(Ordering::Relaxed) >= 2, "Expected long chapter to chunk");

    // At Chapter 1: "The Stranger" exists, "Marcus Vance" does NOT exist!
    let ch1_ents = db.get_entities_at_chapter(&b1_id, 1, true, None, None).unwrap();
    let ch1_names: Vec<&str> = ch1_ents.iter().map(|e| e.canonical_name.as_str()).collect();
    assert!(ch1_names.contains(&"The Stranger"));
    assert!(!ch1_names.contains(&"Marcus Vance"));

    // At Chapter 2: "Marcus Vance" exists, "The Stranger" is merged away!
    let ch2_ents = db.get_entities_at_chapter(&b1_id, 2, true, None, None).unwrap();
    let ch2_names: Vec<&str> = ch2_ents.iter().map(|e| e.canonical_name.as_str()).collect();
    assert!(ch2_names.contains(&"Marcus Vance"));
    assert!(!ch2_names.contains(&"The Stranger"));

    let marcus = ch2_ents.iter().find(|e| e.canonical_name == "Marcus Vance").unwrap();
    assert!(marcus.aliases.contains(&"The Stranger".to_string()));

    // Marcus timeline at Ch 2 includes BOTH Ch 1 ("The Stranger") and Ch 2 ("Marcus Vance") events
    let marcus_detail = db.get_entity_detail_at_chapter(&b1_id, &marcus.entity_id, 2).unwrap().unwrap();
    assert_eq!(marcus_detail.timeline.len(), 2);

    // Series continuity: Book 2 continues from Book 1
    let book2 = make_test_book("Titan Wake", "Elena docked the Meridian at Titan.", None);
    let b2_id = db
        .create_book(&book2, "titan.epub", "fake", "fake-1", None, Some(&b1_id), None, None)
        .unwrap();
    process_book(&db, &b2_id, provider.clone(), Arc::new(AtomicBool::new(false)))
        .await
        .unwrap();

    let b2_ents = db.get_entities_at_chapter(&b2_id, 1, true, None, None).unwrap();
    let elena = b2_ents.iter().find(|e| e.canonical_name == "Elena Vance").unwrap();
    let elena_detail = db.get_entity_detail_at_chapter(&b2_id, &elena.entity_id, 1).unwrap().unwrap();
    // Timeline spans Book 1 + Book 2!
    assert_eq!(elena_detail.timeline.len(), 2);
    assert_eq!(elena_detail.timeline[0].book_title, "Starlight Drift");
    assert_eq!(elena_detail.timeline[1].book_title, "Titan Wake");
}

#[tokio::test]
async fn test_web_and_koreader_sync_api() {
    let tmp = TempDir::new().unwrap();
    let cfg = AppConfig::for_temp_dir(tmp.path());
    let state = AppState::new(cfg).unwrap();

    let book = make_test_book(
        "Starlight Drift",
        "Elena Vance stood on the bridge.",
        Some("Marcus Vance revealed himself."),
    );
    let book_id = state
        .db
        .create_book(
            &book,
            "starlight.epub",
            "fake",
            "fake-1",
            None,
            None,
            None,
            Some("0123456789abcdef0123456789abcdef"),
        )
        .unwrap();

    let provider = Arc::new(FakeLLMProvider::new(24_000));
    process_book(&state.db, &book_id, provider, Arc::new(AtomicBool::new(false)))
        .await
        .unwrap();

    let app = build_router(state.clone(), None);

    // 1. /api/sync/ping
    let resp = app
        .clone()
        .oneshot(Request::get("/api/sync/ping").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["ok"], true);

    // 2. /api/sync/match (exact_hash, identifier, title_author)
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/sync/match")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "partial_md5": "0123456789abcdef0123456789abcdef" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let m1: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(m1["confidence"], "exact_hash");
    assert_eq!(m1["match"]["id"], book_id);

    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/sync/match")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "asin": "B00UBL1ETE" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let m2: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(m2["confidence"], "identifier");

    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/sync/match")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "title": "Starlight Drift: Book 1", "author": "Adrian Tchaikovsky" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let m3: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(m3["confidence"], "title_author");

    // 3. /api/sync/books/{id}/sidecar (SQLite + ETag 304)
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/api/sync/books/{book_id}/sidecar?format=sqlite"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let etag = resp.headers().get(header::ETAG).unwrap().to_str().unwrap().to_string();
    let sqlite_bytes = resp.into_body().collect().await.unwrap().to_bytes();

    let sidecar_path = tmp.path().join("downloaded.sqlite");
    std::fs::write(&sidecar_path, &sqlite_bytes).unwrap();
    let conn = Connection::open(&sidecar_path).unwrap();
    let snap_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM chapter_snapshots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(snap_count, 2);

    // Repeat with If-None-Match -> 304 Not Modified
    let resp304 = app
        .clone()
        .oneshot(
            Request::get(format!("/api/sync/books/{book_id}/sidecar?format=sqlite"))
                .header(header::IF_NONE_MATCH, &etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp304.status(), StatusCode::NOT_MODIFIED);

    // 4. Web API summary & entities with spoiler cap
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/api/books/{book_id}/summary?up_to=1"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let sum: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(sum["effective_up_to"], 1);
    assert_eq!(sum["latest_generated"], 2);
    assert_eq!(sum["chapter_recaps"].as_array().unwrap().len(), 1);
    assert_eq!(sum["story_beats"].as_array().unwrap().len(), 2);
}
