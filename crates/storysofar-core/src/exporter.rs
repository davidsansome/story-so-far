//! Portable sidecar exporter (.storysofar.json and .storysofar.sqlite).
//!
//! Produces self-contained per-book files consumed by `koreader/storysofar.koplugin/store.lua`.

use crate::db::Database;
use anyhow::{anyhow, Result};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub fn build_sidecar_json(db: &Database, book_id: &str) -> Result<Value> {
    let book = db
        .get_book(book_id)?
        .ok_or_else(|| anyhow!("Book not found: {book_id}"))?;
    let chapters = db.get_all_chapters_meta(book_id)?;
    let conn = db.connect()?;

    let mut snap_stmt = conn.prepare(
        "SELECT story_index, chapter_recap, story_so_far, story_beats_json, prior_series_summary, provider_used, model_used, created_at \
         FROM chapter_snapshots WHERE book_id = ?1 ORDER BY story_index ASC",
    )?;
    let snaps: Vec<Value> = snap_stmt
        .query_map([book_id], |r| {
            let beats_json: String = r.get(3)?;
            let beats: Value = serde_json::from_str(&beats_json).unwrap_or_else(|_| json!([]));
            Ok(json!({
                "story_index": r.get::<_, i64>(0)?,
                "chapter_recap": r.get::<_, String>(1)?,
                "story_so_far": r.get::<_, String>(2)?,
                "story_beats": beats,
                "prior_series_summary": r.get::<_, Option<String>>(4)?,
                "provider_used": r.get::<_, Option<String>>(5)?,
                "model_used": r.get::<_, Option<String>>(6)?,
                "created_at": r.get::<_, String>(7)?,
            }))
        })?
        .collect::<std::result::Result<_, _>>()?;

    let mut ent_stmt = conn.prepare(
        "SELECT story_index, entity_id, canonical_name, aliases_json, category, subtype, \
         prominence, current_status, summary_so_far, is_merged_away, merged_into_id \
         FROM entity_snapshots WHERE book_id = ?1 ORDER BY story_index ASC, entity_id ASC",
    )?;
    let ent_snaps: Vec<Value> = ent_stmt
        .query_map([book_id], |r| {
            let aliases_json: String = r.get(3)?;
            let aliases: Value = serde_json::from_str(&aliases_json).unwrap_or_else(|_| json!([]));
            Ok(json!({
                "story_index": r.get::<_, i64>(0)?,
                "entity_id": r.get::<_, String>(1)?,
                "canonical_name": r.get::<_, String>(2)?,
                "aliases": aliases,
                "category": r.get::<_, String>(4)?,
                "subtype": r.get::<_, Option<String>>(5)?,
                "prominence": r.get::<_, String>(6)?,
                "current_status": r.get::<_, String>(7)?,
                "summary_so_far": r.get::<_, String>(8)?,
                "is_merged_away": r.get::<_, i64>(9)?,
                "merged_into_id": r.get::<_, Option<String>>(10)?,
            }))
        })?
        .collect::<std::result::Result<_, _>>()?;

    let mut ev_stmt = conn.prepare(
        "SELECT story_index, entity_id, chapter_title, event_text \
         FROM entity_events WHERE book_id = ?1 ORDER BY story_index ASC, id ASC",
    )?;
    let events: Vec<Value> = ev_stmt
        .query_map([book_id], |r| {
            Ok(json!({
                "story_index": r.get::<_, i64>(0)?,
                "entity_id": r.get::<_, String>(1)?,
                "chapter_title": r.get::<_, String>(2)?,
                "event_text": r.get::<_, String>(3)?,
            }))
        })?
        .collect::<std::result::Result<_, _>>()?;

    let chapters_json: Vec<Value> = chapters
        .into_iter()
        .map(|c| {
            json!({
                "raw_index": c.raw_index,
                "story_index": c.story_index,
                "title": c.title,
                "part_title": c.part_title,
                "source_ref": c.source_ref,
                "word_count": c.word_count,
                "is_skipped": c.is_skipped,
            })
        })
        .collect();

    Ok(json!({
        "schema_version": 1,
        "exported_at": Utc::now().to_rfc3339(),
        "book": {
            "id": book.id,
            "title": book.title,
            "author": book.author,
            "series_name": book.series_name,
            "series_order": book.series_order,
            "source_format": book.source_format,
            "source_filename": book.source_filename,
        },
        "chapters": chapters_json,
        "chapter_snapshots": snaps,
        "entity_snapshots": ent_snaps,
        "entity_events": events,
    }))
}

pub fn export_sidecar_json(db: &Database, book_id: &str, output_path: &Path) -> Result<PathBuf> {
    let payload = build_sidecar_json(db, book_id)?;
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(output_path, serde_json::to_string_pretty(&payload)?)?;
    Ok(output_path.to_path_buf())
}

pub fn export_sidecar_sqlite(db: &Database, book_id: &str, output_path: &Path) -> Result<PathBuf> {
    let payload = build_sidecar_json(db, book_id)?;
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if output_path.exists() {
        let _ = std::fs::remove_file(output_path);
    }

    let mut conn = Connection::open(output_path)?;
    conn.execute_batch(
        r#"
        CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
        CREATE TABLE chapters (
            raw_index INTEGER PRIMARY KEY,
            story_index INTEGER,
            title TEXT,
            part_title TEXT,
            source_ref TEXT,
            word_count INTEGER,
            is_skipped INTEGER
        );
        CREATE TABLE chapter_snapshots (
            story_index INTEGER PRIMARY KEY,
            chapter_recap TEXT,
            story_so_far TEXT,
            story_beats_json TEXT,
            prior_series_summary TEXT
        );
        CREATE TABLE entity_snapshots (
            story_index INTEGER,
            entity_id TEXT,
            canonical_name TEXT,
            aliases_json TEXT,
            category TEXT,
            subtype TEXT,
            prominence TEXT,
            current_status TEXT,
            summary_so_far TEXT,
            is_merged_away INTEGER,
            merged_into_id TEXT,
            PRIMARY KEY (story_index, entity_id)
        );
        CREATE INDEX idx_ent_lookup ON entity_snapshots(entity_id, story_index);
        CREATE TABLE entity_events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            story_index INTEGER,
            entity_id TEXT,
            chapter_title TEXT,
            event_text TEXT
        );
        CREATE INDEX idx_ev_lookup ON entity_events(entity_id, story_index);
        "#,
    )?;

    let tx = conn.transaction()?;

    if let Some(book_map) = payload.get("book").and_then(|v| v.as_object()) {
        for (k, v) in book_map {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                params![k, serde_json::to_string(v)?],
            )?;
        }
    }
    tx.execute("INSERT INTO meta (key, value) VALUES ('schema_version', '1')", [])?;

    if let Some(chapters) = payload.get("chapters").and_then(|v| v.as_array()) {
        for c in chapters {
            tx.execute(
                "INSERT INTO chapters VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    c["raw_index"].as_i64(),
                    c["story_index"].as_i64(),
                    c["title"].as_str(),
                    c["part_title"].as_str(),
                    c["source_ref"].as_str(),
                    c["word_count"].as_i64(),
                    if c["is_skipped"].as_bool().unwrap_or(false) { 1i64 } else { 0i64 },
                ],
            )?;
        }
    }

    if let Some(snaps) = payload.get("chapter_snapshots").and_then(|v| v.as_array()) {
        for s in snaps {
            let beats_str = serde_json::to_string(&s["story_beats"])?;
            tx.execute(
                "INSERT INTO chapter_snapshots VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    s["story_index"].as_i64(),
                    s["chapter_recap"].as_str(),
                    s["story_so_far"].as_str(),
                    beats_str,
                    s["prior_series_summary"].as_str(),
                ],
            )?;
        }
    }

    if let Some(ents) = payload.get("entity_snapshots").and_then(|v| v.as_array()) {
        for e in ents {
            let aliases_str = serde_json::to_string(&e["aliases"])?;
            tx.execute(
                "INSERT INTO entity_snapshots VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    e["story_index"].as_i64(),
                    e["entity_id"].as_str(),
                    e["canonical_name"].as_str(),
                    aliases_str,
                    e["category"].as_str(),
                    e["subtype"].as_str(),
                    e["prominence"].as_str(),
                    e["current_status"].as_str(),
                    e["summary_so_far"].as_str(),
                    e["is_merged_away"].as_i64().unwrap_or(0),
                    e["merged_into_id"].as_str(),
                ],
            )?;
        }
    }

    if let Some(evs) = payload.get("entity_events").and_then(|v| v.as_array()) {
        for ev in evs {
            tx.execute(
                "INSERT INTO entity_events (story_index, entity_id, chapter_title, event_text) VALUES (?1, ?2, ?3, ?4)",
                params![
                    ev["story_index"].as_i64(),
                    ev["entity_id"].as_str(),
                    ev["chapter_title"].as_str(),
                    ev["event_text"].as_str(),
                ],
            )?;
        }
    }

    tx.commit()?;
    Ok(output_path.to_path_buf())
}
