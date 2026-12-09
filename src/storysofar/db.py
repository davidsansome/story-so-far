from __future__ import annotations

import json
import sqlite3
import uuid
from contextlib import contextmanager
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterator, Optional

from storysofar.models import (
    EntityDetailView,
    EntityEventView,
    EntitySnapshotView,
    ParsedBook,
)
from storysofar.parsers.hashing import clean_identifier, normalize_author, normalize_title


def _utc_now() -> str:
    return datetime.now(timezone.utc).isoformat()


SCHEMA_SQL = """
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS series (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS books (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    author TEXT NOT NULL,
    series_id TEXT REFERENCES series(id) ON DELETE SET NULL,
    series_order REAL,
    previous_book_id TEXT REFERENCES books(id) ON DELETE SET NULL,
    source_format TEXT NOT NULL,
    source_filename TEXT NOT NULL,
    partial_md5 TEXT,
    asin TEXT,
    isbn TEXT,
    cover_path TEXT,
    current_chapter_completed INTEGER NOT NULL DEFAULT 0,
    provider_name TEXT NOT NULL DEFAULT 'ollama',
    model_name TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'pending',
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS chapters (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    book_id TEXT NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    raw_index INTEGER NOT NULL,
    story_index INTEGER,
    title TEXT NOT NULL,
    part_title TEXT,
    source_ref TEXT,
    text TEXT NOT NULL,
    word_count INTEGER NOT NULL,
    is_skipped INTEGER NOT NULL DEFAULT 0,
    skip_reason TEXT,
    UNIQUE(book_id, raw_index)
);

CREATE INDEX IF NOT EXISTS idx_chapters_book_story
    ON chapters(book_id, story_index);

CREATE TABLE IF NOT EXISTS chapter_snapshots (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    book_id TEXT NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    story_index INTEGER NOT NULL,
    chapter_id INTEGER REFERENCES chapters(id) ON DELETE SET NULL,
    chapter_recap TEXT NOT NULL,
    story_so_far TEXT NOT NULL,
    story_beats_json TEXT NOT NULL DEFAULT '[]',
    prior_series_summary TEXT,
    provider_used TEXT,
    model_used TEXT,
    created_at TEXT NOT NULL,
    UNIQUE(book_id, story_index)
);

CREATE TABLE IF NOT EXISTS entity_snapshots (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    book_id TEXT NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    story_index INTEGER NOT NULL,
    entity_id TEXT NOT NULL,
    canonical_name TEXT NOT NULL,
    aliases_json TEXT NOT NULL DEFAULT '[]',
    category TEXT NOT NULL,
    subtype TEXT,
    prominence TEXT NOT NULL DEFAULT 'Secondary',
    current_status TEXT NOT NULL DEFAULT '',
    summary_so_far TEXT NOT NULL DEFAULT '',
    is_merged_away INTEGER NOT NULL DEFAULT 0,
    merged_into_id TEXT,
    UNIQUE(book_id, story_index, entity_id)
);

CREATE INDEX IF NOT EXISTS idx_entity_snapshots_lookup
    ON entity_snapshots(book_id, entity_id, story_index);

CREATE TABLE IF NOT EXISTS entity_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    book_id TEXT NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    story_index INTEGER NOT NULL,
    entity_id TEXT NOT NULL,
    chapter_title TEXT NOT NULL,
    event_text TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_entity_events_lookup
    ON entity_events(book_id, entity_id, story_index);
"""


class Database:
    def __init__(self, db_path: Path) -> None:
        self.db_path = Path(db_path)
        self.db_path.parent.mkdir(parents=True, exist_ok=True)
        self.init_schema()

    @contextmanager
    def connect(self) -> Iterator[sqlite3.Connection]:
        conn = sqlite3.connect(str(self.db_path), timeout=30.0)
        conn.row_factory = sqlite3.Row
        conn.execute("PRAGMA foreign_keys = ON;")
        try:
            yield conn
            conn.commit()
        except Exception:
            conn.rollback()
            raise
        finally:
            conn.close()

    def init_schema(self) -> None:
        with self.connect() as conn:
            conn.executescript(SCHEMA_SQL)
            # Lightweight forward migrations for existing databases
            snap_cols = {
                r["name"]
                for r in conn.execute("PRAGMA table_info(chapter_snapshots)").fetchall()
            }
            if "story_beats_json" not in snap_cols:
                conn.execute(
                    "ALTER TABLE chapter_snapshots ADD COLUMN story_beats_json TEXT NOT NULL DEFAULT '[]'"
                )
            book_cols = {
                r["name"]
                for r in conn.execute("PRAGMA table_info(books)").fetchall()
            }
            for col in ("partial_md5", "asin", "isbn"):
                if col not in book_cols:
                    conn.execute(f"ALTER TABLE books ADD COLUMN {col} TEXT")

    # ------------------------------------------------------------------
    # Series & Books
    # ------------------------------------------------------------------

    def get_or_create_series(self, name: str) -> str:
        clean = name.strip()
        with self.connect() as conn:
            row = conn.execute("SELECT id FROM series WHERE name = ?", (clean,)).fetchone()
            if row:
                return row["id"]
            sid = f"ser_{uuid.uuid4().hex[:10]}"
            conn.execute(
                "INSERT INTO series (id, name, created_at) VALUES (?, ?, ?)",
                (sid, clean, _utc_now()),
            )
            return sid

    def create_book(
        self,
        parsed: ParsedBook,
        source_filename: str,
        provider_name: str,
        model_name: str,
        cover_path: Optional[str] = None,
        previous_book_id: Optional[str] = None,
        series_name_override: Optional[str] = None,
        partial_md5: Optional[str] = None,
    ) -> str:
        book_id = f"bk_{uuid.uuid4().hex[:10]}"
        now = _utc_now()

        series_name = series_name_override or parsed.series_name
        series_id = self.get_or_create_series(series_name) if series_name else None

        with self.connect() as conn:
            if previous_book_id and not series_id:
                prev = conn.execute(
                    "SELECT series_id FROM books WHERE id = ?", (previous_book_id,)
                ).fetchone()
                if prev and prev["series_id"]:
                    series_id = prev["series_id"]

            conn.execute(
                """
                INSERT INTO books (
                    id, title, author, series_id, series_order, previous_book_id,
                    source_format, source_filename, partial_md5, asin, isbn, cover_path,
                    current_chapter_completed, provider_name, model_name,
                    status, last_error, created_at, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, 'pending', NULL, ?, ?)
                """,
                (
                    book_id,
                    parsed.title,
                    parsed.author,
                    series_id,
                    parsed.series_order,
                    previous_book_id,
                    parsed.source_format,
                    source_filename,
                    partial_md5,
                    clean_identifier(parsed.asin),
                    clean_identifier(parsed.isbn),
                    cover_path,
                    provider_name,
                    model_name,
                    now,
                    now,
                ),
            )

            for ch in parsed.chapters:
                conn.execute(
                    """
                    INSERT INTO chapters (
                        book_id, raw_index, story_index, title, part_title,
                        source_ref, text, word_count, is_skipped, skip_reason
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    """,
                    (
                        book_id,
                        ch.raw_index,
                        ch.story_index,
                        ch.title,
                        ch.part_title,
                        ch.source_ref,
                        ch.text,
                        ch.word_count,
                        1 if ch.is_skipped else 0,
                        ch.skip_reason,
                    ),
                )

        if previous_book_id:
            self.seed_book_from_previous(book_id, previous_book_id)

        return book_id

    def seed_book_from_previous(self, book_id: str, previous_book_id: str) -> None:
        """Initialize Chapter 0 of book_id from the final state of previous_book_id."""
        prev_max = self.get_latest_generated_story_index(previous_book_id)
        if prev_max <= 0:
            return

        prev_snap = self.get_chapter_snapshot(previous_book_id, prev_max)
        prev_entities = self.get_entities_at_chapter(previous_book_id, prev_max)

        with self.connect() as conn:
            if prev_snap:
                conn.execute(
                    """
                    INSERT OR REPLACE INTO chapter_snapshots (
                        book_id, story_index, chapter_id, chapter_recap,
                        story_so_far, prior_series_summary, provider_used, model_used, created_at
                    ) VALUES (?, 0, NULL, ?, ?, ?, 'series_seed', '', ?)
                    """,
                    (
                        book_id,
                        "Summary carried over from previous book in series.",
                        prev_snap["story_so_far"],
                        prev_snap["story_so_far"],
                        _utc_now(),
                    ),
                )
            for ent in prev_entities:
                conn.execute(
                    """
                    INSERT OR REPLACE INTO entity_snapshots (
                        book_id, story_index, entity_id, canonical_name, aliases_json,
                        category, subtype, prominence, current_status, summary_so_far,
                        is_merged_away, merged_into_id
                    ) VALUES (?, 0, ?, ?, ?, ?, ?, ?, ?, ?, 0, NULL)
                    """,
                    (
                        book_id,
                        ent.entity_id,
                        ent.canonical_name,
                        json.dumps(ent.aliases),
                        ent.category,
                        ent.subtype,
                        ent.prominence,
                        ent.current_status,
                        ent.summary_so_far,
                    ),
                )

    def list_books(self) -> list[dict[str, Any]]:
        with self.connect() as conn:
            rows = conn.execute(
                """
                SELECT
                    b.*,
                    s.name AS series_name,
                    (SELECT COUNT(*) FROM chapters c WHERE c.book_id = b.id AND c.is_skipped = 0) AS total_story_chapters,
                    (SELECT COUNT(*) FROM chapters c WHERE c.book_id = b.id AND c.is_skipped = 1) AS skipped_chapters,
                    (SELECT COUNT(*) FROM chapter_snapshots cs WHERE cs.book_id = b.id AND cs.story_index > 0) AS generated_chapters
                FROM books b
                LEFT JOIN series s ON s.id = b.series_id
                ORDER BY b.created_at DESC
                """
            ).fetchall()
            return [dict(r) for r in rows]

    def get_book(self, book_id: str) -> Optional[dict[str, Any]]:
        with self.connect() as conn:
            row = conn.execute(
                """
                SELECT
                    b.*,
                    s.name AS series_name,
                    (SELECT COUNT(*) FROM chapters c WHERE c.book_id = b.id AND c.is_skipped = 0) AS total_story_chapters,
                    (SELECT COUNT(*) FROM chapters c WHERE c.book_id = b.id AND c.is_skipped = 1) AS skipped_chapters,
                    (SELECT COUNT(*) FROM chapter_snapshots cs WHERE cs.book_id = b.id AND cs.story_index > 0) AS generated_chapters
                FROM books b
                LEFT JOIN series s ON s.id = b.series_id
                WHERE b.id = ?
                """,
                (book_id,),
            ).fetchone()
            return dict(row) if row else None

    def delete_book(self, book_id: str) -> None:
        with self.connect() as conn:
            conn.execute("DELETE FROM books WHERE id = ?", (book_id,))

    def update_book_status(
        self,
        book_id: str,
        status: str,
        last_error: Optional[str] = None,
        provider_name: Optional[str] = None,
        model_name: Optional[str] = None,
    ) -> None:
        with self.connect() as conn:
            fields = ["status = ?", "last_error = ?", "updated_at = ?"]
            params: list[Any] = [status, last_error, _utc_now()]
            if provider_name is not None:
                fields.append("provider_name = ?")
                params.append(provider_name)
            if model_name is not None:
                fields.append("model_name = ?")
                params.append(model_name)
            params.append(book_id)
            conn.execute(f"UPDATE books SET {', '.join(fields)} WHERE id = ?", params)

    def update_reading_progress(self, book_id: str, completed_story_index: int) -> None:
        with self.connect() as conn:
            conn.execute(
                "UPDATE books SET current_chapter_completed = ?, updated_at = ? WHERE id = ?",
                (max(0, completed_story_index), _utc_now(), book_id),
            )

    def match_book(
        self,
        partial_md5: Optional[str] = None,
        title: Optional[str] = None,
        author: Optional[str] = None,
        asin: Optional[str] = None,
        isbn: Optional[str] = None,
        filename: Optional[str] = None,
    ) -> dict[str, Any]:
        """4-tier book matching cascade for KOReader auto-sync."""
        books = self.list_books()
        if not books:
            return {"match": None, "confidence": None, "candidates": []}

        # Tier 1: Exact Kosync partial_md5 match
        if partial_md5:
            h_low = partial_md5.strip().lower()
            for b in books:
                if b.get("partial_md5") and b["partial_md5"].lower() == h_low:
                    return {"match": b, "confidence": "exact_hash", "candidates": [b]}

        # Tier 2: ASIN or ISBN match (handles cross-format KFX <-> EPUB)
        q_asin = clean_identifier(asin)
        q_isbn = clean_identifier(isbn)
        if q_asin or q_isbn:
            for b in books:
                if q_asin and b.get("asin") and b["asin"].upper() == q_asin:
                    return {"match": b, "confidence": "identifier", "candidates": [b]}
                if q_isbn and b.get("isbn") and b["isbn"].upper() == q_isbn:
                    return {"match": b, "confidence": "identifier", "candidates": [b]}

        # Tier 3: Normalized title + author match
        q_title = normalize_title(title) or normalize_title(Path(filename).stem if filename else "")
        q_author = normalize_author(author)
        scored: list[tuple[int, dict[str, Any]]] = []
        for b in books:
            b_title = normalize_title(b.get("title"))
            b_author = normalize_author(b.get("author"))
            score = 0
            if q_title and b_title:
                if q_title == b_title:
                    score += 70
                elif q_title in b_title or b_title in q_title:
                    score += 45
            if q_author and b_author:
                if q_author == b_author:
                    score += 30
                else:
                    q_toks = set(q_author.split())
                    b_toks = set(b_author.split())
                    if q_toks and b_toks and (q_toks & b_toks):
                        score += 15
            if score > 0:
                scored.append((score, b))

        scored.sort(key=lambda pair: pair[0], reverse=True)
        candidates = [b for _, b in scored[:5]] or books[:5]

        if scored and scored[0][0] >= 70:
            # High-confidence match if unambiguous
            if len(scored) == 1 or scored[0][0] - scored[1][0] >= 15:
                return {"match": scored[0][1], "confidence": "title_author", "candidates": candidates}

        return {"match": None, "confidence": None, "candidates": candidates}

    # ------------------------------------------------------------------
    # Chapters & Snapshots
    # ------------------------------------------------------------------

    def get_story_chapters(self, book_id: str) -> list[dict[str, Any]]:
        with self.connect() as conn:
            rows = conn.execute(
                """
                SELECT id, book_id, raw_index, story_index, title, part_title,
                       source_ref, text, word_count, is_skipped, skip_reason
                FROM chapters
                WHERE book_id = ? AND is_skipped = 0
                ORDER BY story_index ASC
                """,
                (book_id,),
            ).fetchall()
            return [dict(r) for r in rows]

    def get_all_chapters_meta(self, book_id: str) -> list[dict[str, Any]]:
        with self.connect() as conn:
            rows = conn.execute(
                """
                SELECT c.id, c.raw_index, c.story_index, c.title, c.part_title,
                       c.source_ref, c.word_count, c.is_skipped, c.skip_reason,
                       CASE WHEN cs.id IS NOT NULL THEN 1 ELSE 0 END AS is_generated
                FROM chapters c
                LEFT JOIN chapter_snapshots cs
                    ON cs.book_id = c.book_id AND cs.story_index = c.story_index
                WHERE c.book_id = ?
                ORDER BY c.raw_index ASC
                """,
                (book_id,),
            ).fetchall()
            return [dict(r) for r in rows]

    def get_latest_generated_story_index(self, book_id: str) -> int:
        with self.connect() as conn:
            row = conn.execute(
                "SELECT COALESCE(MAX(story_index), 0) AS m FROM chapter_snapshots WHERE book_id = ?",
                (book_id,),
            ).fetchone()
            return int(row["m"]) if row else 0

    def get_chapter_snapshot(self, book_id: str, story_index: int) -> Optional[dict[str, Any]]:
        with self.connect() as conn:
            row = conn.execute(
                """
                SELECT cs.*, c.title AS chapter_title, c.part_title
                FROM chapter_snapshots cs
                LEFT JOIN chapters c ON c.id = cs.chapter_id
                WHERE cs.book_id = ? AND cs.story_index = ?
                """,
                (book_id, story_index),
            ).fetchone()
            return dict(row) if row else None

    def get_chapter_recaps_up_to(self, book_id: str, max_story_index: int) -> list[dict[str, Any]]:
        with self.connect() as conn:
            rows = conn.execute(
                """
                SELECT cs.story_index, cs.chapter_recap, cs.story_so_far,
                       c.title AS chapter_title, c.part_title, c.source_ref
                FROM chapter_snapshots cs
                JOIN chapters c ON c.id = cs.chapter_id
                WHERE cs.book_id = ? AND cs.story_index > 0 AND cs.story_index <= ?
                ORDER BY cs.story_index ASC
                """,
                (book_id, max_story_index),
            ).fetchall()
            return [dict(r) for r in rows]

    def save_chapter_result(
        self,
        book_id: str,
        story_index: int,
        chapter_id: int,
        chapter_title: str,
        chapter_recap: str,
        story_so_far: str,
        prior_series_summary: Optional[str],
        provider_used: str,
        model_used: str,
        entity_rows: list[dict[str, Any]],
        event_rows: list[dict[str, Any]],
        story_beats: Optional[list[dict[str, Any]]] = None,
    ) -> None:
        """Atomically persist a chapter snapshot + its entity snapshot deltas and events."""
        with self.connect() as conn:
            conn.execute(
                """
                INSERT OR REPLACE INTO chapter_snapshots (
                    book_id, story_index, chapter_id, chapter_recap,
                    story_so_far, story_beats_json, prior_series_summary, provider_used, model_used, created_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    book_id,
                    story_index,
                    chapter_id,
                    chapter_recap,
                    story_so_far,
                    json.dumps(story_beats or [], ensure_ascii=False),
                    prior_series_summary,
                    provider_used,
                    model_used,
                    _utc_now(),
                ),
            )

            # Clear any partial rows for this exact (book_id, story_index) on retry
            conn.execute(
                "DELETE FROM entity_snapshots WHERE book_id = ? AND story_index = ?",
                (book_id, story_index),
            )
            conn.execute(
                "DELETE FROM entity_events WHERE book_id = ? AND story_index = ?",
                (book_id, story_index),
            )

            for er in entity_rows:
                conn.execute(
                    """
                    INSERT OR REPLACE INTO entity_snapshots (
                        book_id, story_index, entity_id, canonical_name, aliases_json,
                        category, subtype, prominence, current_status, summary_so_far,
                        is_merged_away, merged_into_id
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    """,
                    (
                        book_id,
                        story_index,
                        er["entity_id"],
                        er["canonical_name"],
                        json.dumps(er.get("aliases", [])),
                        er["category"],
                        er.get("subtype"),
                        er.get("prominence", "Secondary"),
                        er.get("current_status", ""),
                        er.get("summary_so_far", ""),
                        1 if er.get("is_merged_away") else 0,
                        er.get("merged_into_id"),
                    ),
                )

            for ev in event_rows:
                conn.execute(
                    """
                    INSERT INTO entity_events (
                        book_id, story_index, entity_id, chapter_title, event_text
                    ) VALUES (?, ?, ?, ?, ?)
                    """,
                    (
                        book_id,
                        story_index,
                        ev["entity_id"],
                        chapter_title,
                        ev["event_text"],
                    ),
                )

    # ------------------------------------------------------------------
    # Spoiler-Free Entity Queries
    # ------------------------------------------------------------------

    def get_entities_at_chapter(
        self,
        book_id: str,
        max_story_index: int,
        include_minor: bool = True,
        category: Optional[str] = None,
        query: Optional[str] = None,
    ) -> list[EntitySnapshotView]:
        """Return every active entity's latest snapshot at or before max_story_index."""
        with self.connect() as conn:
            rows = conn.execute(
                """
                SELECT es.*
                FROM entity_snapshots es
                JOIN (
                    SELECT entity_id, MAX(story_index) AS max_si
                    FROM entity_snapshots
                    WHERE book_id = ? AND story_index <= ?
                    GROUP BY entity_id
                ) latest
                ON es.entity_id = latest.entity_id
                   AND es.story_index = latest.max_si
                WHERE es.book_id = ?
                  AND es.is_merged_away = 0
                ORDER BY
                    CASE es.prominence
                        WHEN 'Major' THEN 1
                        WHEN 'Secondary' THEN 2
                        ELSE 3
                    END,
                    es.canonical_name COLLATE NOCASE ASC
                """,
                (book_id, max_story_index, book_id),
            ).fetchall()

        results: list[EntitySnapshotView] = []
        q_lower = query.strip().lower() if query else None
        for r in rows:
            if not include_minor and r["prominence"] == "Minor":
                continue
            if category and r["category"].lower() != category.lower():
                continue
            aliases = json.loads(r["aliases_json"] or "[]")
            if q_lower:
                haystack = " ".join(
                    [
                        r["canonical_name"],
                        " ".join(aliases),
                        r["category"],
                        r["subtype"] or "",
                        r["summary_so_far"],
                    ]
                ).lower()
                if q_lower not in haystack:
                    continue
            results.append(
                EntitySnapshotView(
                    entity_id=r["entity_id"],
                    canonical_name=r["canonical_name"],
                    aliases=aliases,
                    category=r["category"],
                    subtype=r["subtype"],
                    prominence=r["prominence"],
                    current_status=r["current_status"],
                    summary_so_far=r["summary_so_far"],
                    last_updated_chapter=int(r["story_index"]),
                )
            )
        return results

    def _get_book_chain(self, book_id: str) -> list[dict[str, Any]]:
        """Return [oldest_previous_book, ..., current_book] for series timeline lookup."""
        chain: list[dict[str, Any]] = []
        seen: set[str] = set()
        curr: Optional[str] = book_id
        with self.connect() as conn:
            while curr and curr not in seen:
                seen.add(curr)
                row = conn.execute(
                    "SELECT id, title, previous_book_id FROM books WHERE id = ?", (curr,)
                ).fetchone()
                if not row:
                    break
                chain.append(dict(row))
                curr = row["previous_book_id"]
        chain.reverse()
        return chain

    def get_entity_detail_at_chapter(
        self, book_id: str, entity_id: str, max_story_index: int
    ) -> Optional[EntityDetailView]:
        """Return an entity's snapshot at max_story_index plus its spoiler-free timeline (including merged aliases & prior series books)."""
        with self.connect() as conn:
            row = conn.execute(
                """
                SELECT *
                FROM entity_snapshots
                WHERE book_id = ? AND entity_id = ? AND story_index <= ?
                ORDER BY story_index DESC
                LIMIT 1
                """,
                (book_id, entity_id, max_story_index),
            ).fetchone()
            if not row or row["is_merged_away"]:
                return None

            # Find any entities merged into this entity at or before max_story_index
            merged_rows = conn.execute(
                """
                SELECT DISTINCT entity_id
                FROM entity_snapshots
                WHERE book_id = ? AND merged_into_id = ? AND story_index <= ?
                """,
                (book_id, entity_id, max_story_index),
            ).fetchall()
            all_ids = [entity_id] + [mr["entity_id"] for mr in merged_rows]

            chain = self._get_book_chain(book_id)
            timeline: list[EntityEventView] = []
            placeholders = ",".join("?" for _ in all_ids)
            for bk in chain:
                if bk["id"] == book_id:
                    ev_rows = conn.execute(
                        f"""
                        SELECT story_index, chapter_title, event_text
                        FROM entity_events
                        WHERE book_id = ? AND entity_id IN ({placeholders}) AND story_index <= ?
                        ORDER BY story_index ASC, id ASC
                        """,
                        [bk["id"], *all_ids, max_story_index],
                    ).fetchall()
                else:
                    ev_rows = conn.execute(
                        f"""
                        SELECT story_index, chapter_title, event_text
                        FROM entity_events
                        WHERE book_id = ? AND entity_id IN ({placeholders})
                        ORDER BY story_index ASC, id ASC
                        """,
                        [bk["id"], *all_ids],
                    ).fetchall()
                for ev in ev_rows:
                    timeline.append(
                        EntityEventView(
                            book_id=bk["id"],
                            book_title=bk["title"],
                            story_index=int(ev["story_index"]),
                            chapter_title=ev["chapter_title"],
                            event_text=ev["event_text"],
                        )
                    )

        return EntityDetailView(
            entity_id=row["entity_id"],
            canonical_name=row["canonical_name"],
            aliases=json.loads(row["aliases_json"] or "[]"),
            category=row["category"],
            subtype=row["subtype"],
            prominence=row["prominence"],
            current_status=row["current_status"],
            summary_so_far=row["summary_so_far"],
            last_updated_chapter=int(row["story_index"]),
            timeline=timeline,
        )
