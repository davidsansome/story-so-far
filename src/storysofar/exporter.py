"""Portable sidecar exporter (.storysofar.json and .storysofar.sqlite).

Produces self-contained per-book files designed so a future e-reader plugin
(e.g., KOReader Lua plugin) can load spoiler-free recaps and entity lookups
directly on-device with zero server dependency.
"""
from __future__ import annotations

import json
import sqlite3
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

from storysofar.db import Database


def build_sidecar_json(db: Database, book_id: str) -> dict[str, Any]:
    book = db.get_book(book_id)
    if not book:
        raise ValueError(f"Book not found: {book_id}")

    chapters = db.get_all_chapters_meta(book_id)
    with db.connect() as conn:
        snaps = [
            {
                **dict(r),
                "story_beats": json.loads(r["story_beats_json"] or "[]"),
            }
            for r in conn.execute(
                "SELECT story_index, chapter_recap, story_so_far, story_beats_json, prior_series_summary, provider_used, model_used, created_at "
                "FROM chapter_snapshots WHERE book_id = ? ORDER BY story_index ASC",
                (book_id,),
            ).fetchall()
        ]
        for s in snaps:
            s.pop("story_beats_json", None)
        ent_snaps = [
            {
                **dict(r),
                "aliases": json.loads(r["aliases_json"] or "[]"),
            }
            for r in conn.execute(
                "SELECT story_index, entity_id, canonical_name, aliases_json, category, subtype, "
                "prominence, current_status, summary_so_far, is_merged_away, merged_into_id "
                "FROM entity_snapshots WHERE book_id = ? ORDER BY story_index ASC, entity_id ASC",
                (book_id,),
            ).fetchall()
        ]
        for es in ent_snaps:
            es.pop("aliases_json", None)

        events = [
            dict(r)
            for r in conn.execute(
                "SELECT story_index, entity_id, chapter_title, event_text "
                "FROM entity_events WHERE book_id = ? ORDER BY story_index ASC, id ASC",
                (book_id,),
            ).fetchall()
        ]

    return {
        "schema_version": 1,
        "exported_at": datetime.now(timezone.utc).isoformat(),
        "book": {
            "id": book["id"],
            "title": book["title"],
            "author": book["author"],
            "series_name": book.get("series_name"),
            "series_order": book.get("series_order"),
            "source_format": book["source_format"],
            "source_filename": book["source_filename"],
        },
        "chapters": [
            {
                "raw_index": c["raw_index"],
                "story_index": c["story_index"],
                "title": c["title"],
                "part_title": c["part_title"],
                "source_ref": c["source_ref"],
                "word_count": c["word_count"],
                "is_skipped": bool(c["is_skipped"]),
            }
            for c in chapters
        ],
        "chapter_snapshots": snaps,
        "entity_snapshots": ent_snaps,
        "entity_events": events,
    }


def export_sidecar_json(db: Database, book_id: str, output_path: Path) -> Path:
    payload = build_sidecar_json(db, book_id)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(json.dumps(payload, indent=2, ensure_ascii=False), encoding="utf-8")
    return output_path


def export_sidecar_sqlite(db: Database, book_id: str, output_path: Path) -> Path:
    """Export a compact standalone SQLite sidecar containing only this book's spoiler-free data."""
    payload = build_sidecar_json(db, book_id)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    if output_path.exists():
        output_path.unlink()

    conn = sqlite3.connect(str(output_path))
    try:
        conn.executescript(
            """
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
            """
        )

        for k, v in payload["book"].items():
            conn.execute("INSERT INTO meta (key, value) VALUES (?, ?)", (k, json.dumps(v)))
        conn.execute("INSERT INTO meta (key, value) VALUES ('schema_version', '1')")

        for c in payload["chapters"]:
            conn.execute(
                "INSERT INTO chapters VALUES (?, ?, ?, ?, ?, ?, ?)",
                (
                    c["raw_index"],
                    c["story_index"],
                    c["title"],
                    c["part_title"],
                    c["source_ref"],
                    c["word_count"],
                    1 if c["is_skipped"] else 0,
                ),
            )

        for s in payload["chapter_snapshots"]:
            conn.execute(
                "INSERT INTO chapter_snapshots VALUES (?, ?, ?, ?, ?)",
                (
                    s["story_index"],
                    s["chapter_recap"],
                    s["story_so_far"],
                    json.dumps(s.get("story_beats", []), ensure_ascii=False),
                    s["prior_series_summary"],
                ),
            )

        for e in payload["entity_snapshots"]:
            conn.execute(
                "INSERT INTO entity_snapshots VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    e["story_index"],
                    e["entity_id"],
                    e["canonical_name"],
                    json.dumps(e["aliases"]),
                    e["category"],
                    e["subtype"],
                    e["prominence"],
                    e["current_status"],
                    e["summary_so_far"],
                    1 if e["is_merged_away"] else 0,
                    e["merged_into_id"],
                ),
            )

        for ev in payload["entity_events"]:
            conn.execute(
                "INSERT INTO entity_events (story_index, entity_id, chapter_title, event_text) VALUES (?, ?, ?, ?)",
                (ev["story_index"], ev["entity_id"], ev["chapter_title"], ev["event_text"]),
            )

        conn.commit()
    finally:
        conn.close()

    return output_path
