use async_trait::async_trait;
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use storysofar_core::config::AppConfig;
use storysofar_core::db::Database;
use storysofar_core::models::{ParsedBook, ParsedChapter};
use storysofar_core::parsers::hashing::koreader_partial_md5;
use storysofar_core::pipeline::{process_book, process_book_with_progress};
use storysofar_core::progress::ProgressHub;
use storysofar_core::providers::{CancelToken, LLMProvider, ProviderError};
use storysofar_core::server::{build_router, AppState};
use tempfile::TempDir;
use tower::ServiceExt;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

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

fn make_sample_epub(path: &Path, extra_comment: &str) {
    let file = std::fs::File::create(path).unwrap();
    let mut zw = ZipWriter::new(file);
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = SimpleFileOptions::default();

    zw.start_file("mimetype", stored).unwrap();
    zw.write_all(b"application/epub+zip").unwrap();

    zw.start_file("META-INF/container.xml", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/content.opf", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="BookId">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="BookId">id-sync-upload-001</dc:identifier>
    <dc:title>Children of Time</dc:title>
    <dc:creator>Adrian Tchaikovsky</dc:creator>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="ch1"/>
  </spine>
</package>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/toc.ncx", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <head><meta name="dtb:uid" content="id-sync-upload-001"/></head>
  <docTitle><text>Children of Time</text></docTitle>
  <navMap>
    <navPoint id="np1" playOrder="1">
      <navLabel><text>Chapter 1: Kern's World</text></navLabel>
      <content src="ch1.xhtml"/>
    </navPoint>
  </navMap>
</ncx>"#,
    )
    .unwrap();

    let ch1_para = "<p>Dr. Avrana Kern stood on the observation deck watching the green world turn beneath the Brin 2 facility. The nanovirus payload was ready for orbital deployment.</p>".repeat(4);
    zw.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
    zw.write_all(
        format!("<html><body><!-- {extra_comment} --><h1>Chapter 1: Kern's World</h1>{ch1_para}</body></html>")
            .as_bytes(),
    )
    .unwrap();

    zw.finish().unwrap();
}

fn build_multipart_upload(
    boundary: &str,
    filename: &str,
    content_type: &str,
    file_bytes: &[u8],
    extra_fields: &[(&str, &str)],
) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(file_bytes);
    body.extend_from_slice(b"\r\n");
    for (k, v) in extra_fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

#[tokio::test]
async fn test_sync_upload_new_book_dedupe_and_auth() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = AppConfig::for_temp_dir(tmp.path());
    // Avoid probing local Ollama/CLI subprocesses during unit tests
    cfg.ollama_base_url = "http://127.0.0.1:1".into();
    cfg.claude_cli_path = "__nonexistent_claude__".into();
    cfg.agy_cli_path = "__nonexistent_agy__".into();
    let state = AppState::new(cfg).unwrap();
    let app = build_router(state.clone(), None);

    let epub_path = tmp.path().join("new_book.epub");
    make_sample_epub(&epub_path, "variant-a");
    let epub_bytes = std::fs::read(&epub_path).unwrap();
    let expected_md5 = koreader_partial_md5(&epub_path).unwrap();
    let boundary = "----StorySoFarTestBoundary";

    // 1. Unsupported extension rejected with 400
    let bad_body = build_multipart_upload(
        boundary,
        "notes.pdf",
        "application/pdf",
        b"%PDF-1.4",
        &[("auto_start", "false")],
    );
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/sync/upload")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(bad_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // 2. First upload succeeds with already_existed=false
    let up1_body = build_multipart_upload(
        boundary,
        "new_book.epub",
        "application/epub+zip",
        &epub_bytes,
        &[("auto_start", "false")],
    );
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/sync/upload")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(up1_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body1: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body1["already_existed"], false);
    assert!(!body1["book"]["id"].as_str().unwrap_or("").is_empty());
    assert!(!body1["book"]["etag"].as_str().unwrap_or("").is_empty());
    assert_eq!(body1["book"]["status"], "pending");
    assert_eq!(body1["book"]["is_running"], false);

    // Confirm exact_hash match now finds the auto-uploaded book
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/sync/match")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "partial_md5": expected_md5 }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let m: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(m["confidence"], "exact_hash");
    assert_eq!(m["match"]["id"], body1["book"]["id"]);

    // 3. Re-uploading the same file is idempotent (already_existed=true, no duplicate)
    let up2_body = build_multipart_upload(
        boundary,
        "new_book.epub",
        "application/epub+zip",
        &epub_bytes,
        &[("auto_start", "false")],
    );
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/sync/upload")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(up2_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body2: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body2["already_existed"], true);
    assert_eq!(body2["book"]["id"], body1["book"]["id"]);

    // 4. Secondary dedupe by title+author when file bytes / partial_md5 differ
    let epub2_path = tmp.path().join("new_book_repacked.epub");
    make_sample_epub(&epub2_path, "variant-b-different-bytes");
    let epub2_bytes = std::fs::read(&epub2_path).unwrap();
    assert_ne!(
        koreader_partial_md5(&epub2_path).unwrap(),
        expected_md5,
        "Expected repacked EPUB to have a different partial_md5"
    );
    let up3_body = build_multipart_upload(
        boundary,
        "new_book_repacked.epub",
        "application/epub+zip",
        &epub2_bytes,
        &[("auto_start", "false")],
    );
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/sync/upload")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(up3_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body3: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body3["already_existed"], true);
    assert_eq!(body3["book"]["id"], body1["book"]["id"]);

    let list_resp = app
        .clone()
        .oneshot(Request::get("/api/sync/books").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let list_body: Value =
        serde_json::from_slice(&list_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(list_body["books"].as_array().unwrap().len(), 1);

    // 5. Bearer token enforcement when api_token is set
    {
        let mut cfg_guard = state.config.write().unwrap();
        cfg_guard.api_token = "secret-koreader-token".into();
    }

    let unauth_body = build_multipart_upload(
        boundary,
        "new_book.epub",
        "application/epub+zip",
        &epub_bytes,
        &[("auto_start", "false")],
    );
    let unauth = app
        .clone()
        .oneshot(
            Request::post("/api/sync/upload")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(unauth_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let auth_body = build_multipart_upload(
        boundary,
        "new_book.epub",
        "application/epub+zip",
        &epub_bytes,
        &[("auto_start", "false")],
    );
    let auth = app
        .clone()
        .oneshot(
            Request::post("/api/sync/upload")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .header(header::AUTHORIZATION, "Bearer secret-koreader-token")
                .body(Body::from(auth_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(auth.status(), StatusCode::OK);
    let auth_json: Value =
        serde_json::from_slice(&auth.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(auth_json["already_existed"], true);
}

struct HangingLLMProvider {
    started: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl LLMProvider for HangingLLMProvider {
    fn name(&self) -> &str {
        "hanging"
    }
    fn model(&self) -> &str {
        "hanging-1"
    }
    async fn complete_raw(
        &self,
        _system_prompt: &str,
        _user_prompt: &str,
        _json_schema: &Value,
    ) -> Result<String, ProviderError> {
        self.started.notify_one();
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        Ok("{}".into())
    }
}

#[tokio::test]
async fn test_pause_interrupts_in_flight_llm_immediately() {
    let tmp = TempDir::new().unwrap();
    let db = Database::new(tmp.path().join("storysofar.db")).unwrap();

    let book = make_test_book(
        "Long Wait",
        "Chapter 1 text that would take forever.",
        Some("Chapter 2 text."),
    );
    let book_id = db
        .create_book(&book, "long.epub", "hanging", "hanging-1", None, None, None, None)
        .unwrap();

    let started = Arc::new(tokio::sync::Notify::new());
    let provider = Arc::new(HangingLLMProvider {
        started: started.clone(),
    });
    let cancel = CancelToken::new();
    let hub = ProgressHub::new();

    let db_clone = db.clone();
    let bid_clone = book_id.clone();
    let cancel_clone = cancel.clone();
    let hub_clone = hub.clone();

    let handle = tokio::spawn(async move {
        process_book_with_progress(&db_clone, &bid_clone, provider, cancel_clone, Some(hub_clone))
            .await
    });

    // Wait until the LLM call is actually in-flight
    tokio::time::timeout(std::time::Duration::from_secs(2), started.notified())
        .await
        .expect("LLM call should start promptly");

    let t0 = std::time::Instant::now();
    cancel.cancel();

    let res = tokio::time::timeout(std::time::Duration::from_secs(2), handle)
        .await
        .expect("Pause should interrupt in-flight LLM immediately, not wait 30s")
        .unwrap();
    assert!(res.is_ok());
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(1),
        "Expected immediate stop, took {:?}",
        t0.elapsed()
    );

    let updated = db.get_book(&book_id).unwrap().unwrap();
    assert_eq!(updated.status, "paused");
    assert_eq!(updated.last_error, None);
    assert_eq!(updated.generated_chapters, 0);

    let latest_progress = hub.latest(&book_id).expect("Expected paused progress event");
    assert_eq!(latest_progress.status, "paused");
    assert_eq!(latest_progress.phase, "paused");
}
