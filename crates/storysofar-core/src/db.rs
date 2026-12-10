use crate::models::{
    BookMatchResult, BookRow, ChapterMetaRow, ChapterRecapView, ChapterSnapshotRow,
    EntityDetailView, EntityEventInput, EntityEventView, EntitySnapshotInput, EntitySnapshotView,
    ParsedBook, StoryBeat, StoryChapterRow,
};
use crate::parsers::hashing::{clean_identifier, normalize_author, normalize_title};
use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

fn utc_now() -> String {
    Utc::now().to_rfc3339()
}

const SCHEMA_SQL: &str = r#"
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

CREATE INDEX IF NOT EXISTS idx_chapters_book_skipped
    ON chapters(book_id, is_skipped);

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
"#;

#[derive(Debug, Clone)]
pub struct Database {
    db_path: PathBuf,
}

impl Database {
    pub fn new(db_path: impl AsRef<Path>) -> Result<Self> {
        let db_path = db_path.as_ref().to_path_buf();
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Self { db_path };
        db.init_schema()?;
        Ok(db)
    }

    pub fn path(&self) -> &Path {
        &self.db_path
    }

    pub fn connect(&self) -> Result<Connection> {
        let conn = Connection::open(&self.db_path)
            .with_context(|| format!("Failed to open SQLite database at {:?}", self.db_path))?;
        conn.busy_timeout(Duration::from_secs(30))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        Ok(conn)
    }

    pub fn init_schema(&self) -> Result<()> {
        let conn = self.connect()?;
        conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        conn.execute_batch(SCHEMA_SQL)?;

        // Lightweight forward migrations for existing databases
        let mut stmt = conn.prepare("PRAGMA table_info(chapter_snapshots)")?;
        let snap_cols: HashSet<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<_, _>>()?;
        if !snap_cols.contains("story_beats_json") {
            conn.execute(
                "ALTER TABLE chapter_snapshots ADD COLUMN story_beats_json TEXT NOT NULL DEFAULT '[]'",
                [],
            )?;
        }

        let mut stmt = conn.prepare("PRAGMA table_info(books)")?;
        let book_cols: HashSet<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<_, _>>()?;
        for col in ["partial_md5", "asin", "isbn"] {
            if !book_cols.contains(col) {
                conn.execute(&format!("ALTER TABLE books ADD COLUMN {col} TEXT"), [])?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Series & Books
    // ------------------------------------------------------------------

    pub fn get_or_create_series(&self, name: &str) -> Result<String> {
        let clean = name.trim();
        let conn = self.connect()?;
        if let Some(id) = conn
            .query_row("SELECT id FROM series WHERE name = ?1", [clean], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
        {
            return Ok(id);
        }
        let sid = format!("ser_{}", &Uuid::new_v4().simple().to_string()[..10]);
        conn.execute(
            "INSERT INTO series (id, name, created_at) VALUES (?1, ?2, ?3)",
            params![sid, clean, utc_now()],
        )?;
        Ok(sid)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_book(
        &self,
        parsed: &ParsedBook,
        source_filename: &str,
        provider_name: &str,
        model_name: &str,
        cover_path: Option<&str>,
        previous_book_id: Option<&str>,
        series_name_override: Option<&str>,
        partial_md5: Option<&str>,
    ) -> Result<String> {
        let book_id = format!("bk_{}", &Uuid::new_v4().simple().to_string()[..10]);
        let now = utc_now();

        let series_name = series_name_override
            .filter(|s| !s.trim().is_empty())
            .or(parsed.series_name.as_deref());
        let mut series_id = match series_name {
            Some(name) => Some(self.get_or_create_series(name)?),
            None => None,
        };

        {
            let mut conn = self.connect()?;
            let tx = conn.transaction()?;

            if series_id.is_none() {
                if let Some(prev_id) = previous_book_id {
                    series_id = tx
                        .query_row(
                            "SELECT series_id FROM books WHERE id = ?1",
                            [prev_id],
                            |r| r.get::<_, Option<String>>(0),
                        )
                        .optional()?
                        .flatten();
                }
            }

            tx.execute(
                r#"
                INSERT INTO books (
                    id, title, author, series_id, series_order, previous_book_id,
                    source_format, source_filename, partial_md5, asin, isbn, cover_path,
                    current_chapter_completed, provider_name, model_name,
                    status, last_error, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0, ?13, ?14, 'pending', NULL, ?15, ?16)
                "#,
                params![
                    book_id,
                    parsed.title,
                    parsed.author,
                    series_id,
                    parsed.series_order,
                    previous_book_id,
                    parsed.source_format,
                    source_filename,
                    partial_md5,
                    clean_identifier(parsed.asin.as_deref()),
                    clean_identifier(parsed.isbn.as_deref()),
                    cover_path,
                    provider_name,
                    model_name,
                    now,
                    now,
                ],
            )?;

            for ch in &parsed.chapters {
                tx.execute(
                    r#"
                    INSERT INTO chapters (
                        book_id, raw_index, story_index, title, part_title,
                        source_ref, text, word_count, is_skipped, skip_reason
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                    "#,
                    params![
                        book_id,
                        ch.raw_index,
                        ch.story_index,
                        ch.title,
                        ch.part_title,
                        ch.source_ref,
                        ch.text,
                        ch.word_count,
                        if ch.is_skipped { 1i64 } else { 0i64 },
                        ch.skip_reason,
                    ],
                )?;
            }

            tx.commit()?;
        }

        if let Some(prev_id) = previous_book_id {
            self.seed_book_from_previous(&book_id, prev_id)?;
        }

        Ok(book_id)
    }

    pub fn seed_book_from_previous(&self, book_id: &str, previous_book_id: &str) -> Result<()> {
        let prev_max = self.get_latest_generated_story_index(previous_book_id)?;
        if prev_max <= 0 {
            return Ok(());
        }

        let prev_snap = self.get_chapter_snapshot(previous_book_id, prev_max)?;
        let prev_entities = self.get_entities_at_chapter(previous_book_id, prev_max, true, None, None)?;

        let mut conn = self.connect()?;
        let tx = conn.transaction()?;

        if let Some(snap) = prev_snap {
            tx.execute(
                r#"
                INSERT OR REPLACE INTO chapter_snapshots (
                    book_id, story_index, chapter_id, chapter_recap,
                    story_so_far, story_beats_json, prior_series_summary, provider_used, model_used, created_at
                ) VALUES (?1, 0, NULL, ?2, ?3, '[]', ?4, 'series_seed', '', ?5)
                "#,
                params![
                    book_id,
                    "Summary carried over from previous book in series.",
                    snap.story_so_far,
                    snap.story_so_far,
                    utc_now(),
                ],
            )?;
        }

        for ent in prev_entities {
            tx.execute(
                r#"
                INSERT OR REPLACE INTO entity_snapshots (
                    book_id, story_index, entity_id, canonical_name, aliases_json,
                    category, subtype, prominence, current_status, summary_so_far,
                    is_merged_away, merged_into_id
                ) VALUES (?1, 0, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, NULL)
                "#,
                params![
                    book_id,
                    ent.entity_id,
                    ent.canonical_name,
                    serde_json::to_string(&ent.aliases)?,
                    ent.category,
                    ent.subtype,
                    ent.prominence,
                    ent.current_status,
                    ent.summary_so_far,
                ],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    fn map_book_row(r: &Row<'_>) -> rusqlite::Result<BookRow> {
        Ok(BookRow {
            id: r.get("id")?,
            title: r.get("title")?,
            author: r.get("author")?,
            series_id: r.get("series_id")?,
            series_name: r.get("series_name")?,
            series_order: r.get("series_order")?,
            previous_book_id: r.get("previous_book_id")?,
            source_format: r.get("source_format")?,
            source_filename: r.get("source_filename")?,
            partial_md5: r.get("partial_md5")?,
            asin: r.get("asin")?,
            isbn: r.get("isbn")?,
            cover_path: r.get("cover_path")?,
            current_chapter_completed: r.get("current_chapter_completed")?,
            provider_name: r.get("provider_name")?,
            model_name: r.get("model_name")?,
            status: r.get("status")?,
            last_error: r.get("last_error")?,
            created_at: r.get("created_at")?,
            updated_at: r.get("updated_at")?,
            total_story_chapters: r.get("total_story_chapters")?,
            skipped_chapters: r.get("skipped_chapters")?,
            generated_chapters: r.get("generated_chapters")?,
            is_running: false,
        })
    }

    pub fn list_books(&self) -> Result<Vec<BookRow>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT
                b.*,
                s.name AS series_name,
                (SELECT COUNT(*) FROM chapters c WHERE c.book_id = b.id AND c.is_skipped = 0) AS total_story_chapters,
                (SELECT COUNT(*) FROM chapters c WHERE c.book_id = b.id AND c.is_skipped = 1) AS skipped_chapters,
                (SELECT COUNT(*) FROM chapter_snapshots cs WHERE cs.book_id = b.id AND cs.story_index > 0) AS generated_chapters
            FROM books b
            LEFT JOIN series s ON s.id = b.series_id
            ORDER BY b.created_at DESC
            "#,
        )?;
        let rows = stmt
            .query_map([], Self::map_book_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_book(&self, book_id: &str) -> Result<Option<BookRow>> {
        let conn = self.connect()?;
        let row = conn
            .query_row(
                r#"
                SELECT
                    b.*,
                    s.name AS series_name,
                    (SELECT COUNT(*) FROM chapters c WHERE c.book_id = b.id AND c.is_skipped = 0) AS total_story_chapters,
                    (SELECT COUNT(*) FROM chapters c WHERE c.book_id = b.id AND c.is_skipped = 1) AS skipped_chapters,
                    (SELECT COUNT(*) FROM chapter_snapshots cs WHERE cs.book_id = b.id AND cs.story_index > 0) AS generated_chapters
                FROM books b
                LEFT JOIN series s ON s.id = b.series_id
                WHERE b.id = ?1
                "#,
                [book_id],
                Self::map_book_row,
            )
            .optional()?;
        Ok(row)
    }

    pub fn delete_book(&self, book_id: &str) -> Result<()> {
        let conn = self.connect()?;
        conn.execute("DELETE FROM books WHERE id = ?1", [book_id])?;
        Ok(())
    }

    pub fn update_book_status(
        &self,
        book_id: &str,
        status: &str,
        last_error: Option<&str>,
        provider_name: Option<&str>,
        model_name: Option<&str>,
    ) -> Result<()> {
        let conn = self.connect()?;
        let now = utc_now();
        match (provider_name, model_name) {
            (Some(p), Some(m)) => {
                conn.execute(
                    "UPDATE books SET status = ?1, last_error = ?2, updated_at = ?3, provider_name = ?4, model_name = ?5 WHERE id = ?6",
                    params![status, last_error, now, p, m, book_id],
                )?;
            }
            (Some(p), None) => {
                conn.execute(
                    "UPDATE books SET status = ?1, last_error = ?2, updated_at = ?3, provider_name = ?4 WHERE id = ?5",
                    params![status, last_error, now, p, book_id],
                )?;
            }
            (None, Some(m)) => {
                conn.execute(
                    "UPDATE books SET status = ?1, last_error = ?2, updated_at = ?3, model_name = ?4 WHERE id = ?5",
                    params![status, last_error, now, m, book_id],
                )?;
            }
            (None, None) => {
                conn.execute(
                    "UPDATE books SET status = ?1, last_error = ?2, updated_at = ?3 WHERE id = ?4",
                    params![status, last_error, now, book_id],
                )?;
            }
        }
        Ok(())
    }

    pub fn update_reading_progress(&self, book_id: &str, completed_story_index: i64) -> Result<()> {
        let conn = self.connect()?;
        conn.execute(
            "UPDATE books SET current_chapter_completed = ?1, updated_at = ?2 WHERE id = ?3",
            params![completed_story_index.max(0), utc_now(), book_id],
        )?;
        Ok(())
    }

    /// 4-tier book matching cascade for KOReader auto-sync.
    pub fn match_book(
        &self,
        partial_md5: Option<&str>,
        title: Option<&str>,
        author: Option<&str>,
        asin: Option<&str>,
        isbn: Option<&str>,
        filename: Option<&str>,
    ) -> Result<BookMatchResult> {
        let books = self.list_books()?;
        if books.is_empty() {
            return Ok(BookMatchResult {
                r#match: None,
                confidence: None,
                candidates: vec![],
            });
        }

        // Tier 1: Exact Kosync partial_md5 match
        if let Some(h) = partial_md5.map(str::trim).filter(|s| !s.is_empty()) {
            let h_low = h.to_lowercase();
            for b in &books {
                if b.partial_md5
                    .as_deref()
                    .map(|p| p.to_lowercase() == h_low)
                    .unwrap_or(false)
                {
                    return Ok(BookMatchResult {
                        r#match: Some(b.clone()),
                        confidence: Some("exact_hash".to_string()),
                        candidates: vec![b.clone()],
                    });
                }
            }
        }

        // Tier 2: ASIN or ISBN match
        let q_asin = clean_identifier(asin);
        let q_isbn = clean_identifier(isbn);
        if q_asin.is_some() || q_isbn.is_some() {
            for b in &books {
                if let (Some(qa), Some(ba)) = (&q_asin, &b.asin) {
                    if ba.to_uppercase() == *qa {
                        return Ok(BookMatchResult {
                            r#match: Some(b.clone()),
                            confidence: Some("identifier".to_string()),
                            candidates: vec![b.clone()],
                        });
                    }
                }
                if let (Some(qi), Some(bi)) = (&q_isbn, &b.isbn) {
                    if bi.to_uppercase() == *qi {
                        return Ok(BookMatchResult {
                            r#match: Some(b.clone()),
                            confidence: Some("identifier".to_string()),
                            candidates: vec![b.clone()],
                        });
                    }
                }
            }
        }

        // Tier 3: Normalized title + author match
        let q_title = {
            let t = normalize_title(title);
            if !t.is_empty() {
                t
            } else {
                let stem = filename
                    .and_then(|f| Path::new(f).file_stem())
                    .and_then(|s| s.to_str());
                normalize_title(stem)
            }
        };
        let q_author = normalize_author(author);

        let mut scored: Vec<(i32, BookRow)> = Vec::new();
        for b in &books {
            let b_title = normalize_title(Some(&b.title));
            let b_author = normalize_author(Some(&b.author));
            let mut score = 0;

            if !q_title.is_empty() && !b_title.is_empty() {
                if q_title == b_title {
                    score += 70;
                } else if q_title.contains(&b_title) || b_title.contains(&q_title) {
                    score += 45;
                }
            }

            if !q_author.is_empty() && !b_author.is_empty() {
                if q_author == b_author {
                    score += 30;
                } else {
                    let q_toks: HashSet<&str> = q_author.split_whitespace().collect();
                    let b_toks: HashSet<&str> = b_author.split_whitespace().collect();
                    if !q_toks.is_disjoint(&b_toks) {
                        score += 15;
                    }
                }
            }

            if score > 0 {
                scored.push((score, b.clone()));
            }
        }

        scored.sort_by(|a, b| b.0.cmp(&a.0));
        let candidates: Vec<BookRow> = if !scored.is_empty() {
            scored.iter().take(5).map(|(_, b)| b.clone()).collect()
        } else {
            books.iter().take(5).cloned().collect()
        };

        if let Some((top_score, top_book)) = scored.first() {
            if *top_score >= 70 {
                let unambiguous = scored.len() == 1 || (top_score - scored[1].0) >= 15;
                if unambiguous {
                    return Ok(BookMatchResult {
                        r#match: Some(top_book.clone()),
                        confidence: Some("title_author".to_string()),
                        candidates,
                    });
                }
            }
        }

        Ok(BookMatchResult {
            r#match: None,
            confidence: None,
            candidates,
        })
    }

    // ------------------------------------------------------------------
    // Chapters & Snapshots
    // ------------------------------------------------------------------

    pub fn get_story_chapters(&self, book_id: &str) -> Result<Vec<StoryChapterRow>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT id, book_id, raw_index, story_index, title, part_title,
                   source_ref, text, word_count, is_skipped, skip_reason
            FROM chapters
            WHERE book_id = ?1 AND is_skipped = 0
            ORDER BY story_index ASC
            "#,
        )?;
        let rows = stmt
            .query_map([book_id], |r| {
                Ok(StoryChapterRow {
                    id: r.get("id")?,
                    book_id: r.get("book_id")?,
                    raw_index: r.get("raw_index")?,
                    story_index: r.get::<_, Option<i64>>("story_index")?.unwrap_or(0),
                    title: r.get("title")?,
                    part_title: r.get("part_title")?,
                    source_ref: r.get("source_ref")?,
                    text: r.get("text")?,
                    word_count: r.get("word_count")?,
                    is_skipped: r.get::<_, i64>("is_skipped")? != 0,
                    skip_reason: r.get("skip_reason")?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_all_chapters_meta(&self, book_id: &str) -> Result<Vec<ChapterMetaRow>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT c.id, c.raw_index, c.story_index, c.title, c.part_title,
                   c.source_ref, c.word_count, c.is_skipped, c.skip_reason,
                   CASE WHEN cs.id IS NOT NULL THEN 1 ELSE 0 END AS is_generated
            FROM chapters c
            LEFT JOIN chapter_snapshots cs
                ON cs.book_id = c.book_id AND cs.story_index = c.story_index
            WHERE c.book_id = ?1
            ORDER BY c.raw_index ASC
            "#,
        )?;
        let rows = stmt
            .query_map([book_id], |r| {
                Ok(ChapterMetaRow {
                    id: r.get("id")?,
                    raw_index: r.get("raw_index")?,
                    story_index: r.get("story_index")?,
                    title: r.get("title")?,
                    part_title: r.get("part_title")?,
                    source_ref: r.get("source_ref")?,
                    word_count: r.get("word_count")?,
                    is_skipped: r.get::<_, i64>("is_skipped")? != 0,
                    skip_reason: r.get("skip_reason")?,
                    is_generated: r.get::<_, i64>("is_generated")? != 0,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_latest_generated_story_index(&self, book_id: &str) -> Result<i64> {
        let conn = self.connect()?;
        let m: i64 = conn.query_row(
            "SELECT COALESCE(MAX(story_index), 0) FROM chapter_snapshots WHERE book_id = ?1",
            [book_id],
            |r| r.get(0),
        )?;
        Ok(m)
    }

    pub fn get_chapter_snapshot(
        &self,
        book_id: &str,
        story_index: i64,
    ) -> Result<Option<ChapterSnapshotRow>> {
        let conn = self.connect()?;
        let row = conn
            .query_row(
                r#"
                SELECT cs.*, c.title AS chapter_title, c.part_title
                FROM chapter_snapshots cs
                LEFT JOIN chapters c ON c.id = cs.chapter_id
                WHERE cs.book_id = ?1 AND cs.story_index = ?2
                "#,
                params![book_id, story_index],
                |r| {
                    Ok(ChapterSnapshotRow {
                        id: r.get("id")?,
                        book_id: r.get("book_id")?,
                        story_index: r.get("story_index")?,
                        chapter_id: r.get("chapter_id")?,
                        chapter_recap: r.get("chapter_recap")?,
                        story_so_far: r.get("story_so_far")?,
                        story_beats_json: r.get("story_beats_json")?,
                        prior_series_summary: r.get("prior_series_summary")?,
                        provider_used: r.get("provider_used")?,
                        model_used: r.get("model_used")?,
                        created_at: r.get("created_at")?,
                        chapter_title: r.get("chapter_title")?,
                        part_title: r.get("part_title")?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn get_chapter_recaps_up_to(
        &self,
        book_id: &str,
        max_story_index: i64,
    ) -> Result<Vec<ChapterRecapView>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT cs.story_index, cs.chapter_recap,
                   c.title AS chapter_title, c.part_title, c.source_ref
            FROM chapter_snapshots cs
            JOIN chapters c ON c.id = cs.chapter_id
            WHERE cs.book_id = ?1 AND cs.story_index > 0 AND cs.story_index <= ?2
            ORDER BY cs.story_index ASC
            "#,
        )?;
        let rows = stmt
            .query_map(params![book_id, max_story_index], |r| {
                Ok(ChapterRecapView {
                    story_index: r.get("story_index")?,
                    chapter_title: r.get("chapter_title")?,
                    part_title: r.get("part_title")?,
                    source_ref: r.get("source_ref")?,
                    chapter_recap: r.get("chapter_recap")?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_chapter_result(
        &self,
        book_id: &str,
        story_index: i64,
        chapter_id: i64,
        chapter_title: &str,
        chapter_recap: &str,
        story_so_far: &str,
        prior_series_summary: Option<&str>,
        provider_used: &str,
        model_used: &str,
        entity_rows: &[EntitySnapshotInput],
        event_rows: &[EntityEventInput],
        story_beats: &[StoryBeat],
    ) -> Result<()> {
        let mut conn = self.connect()?;
        let tx = conn.transaction()?;

        tx.execute(
            r#"
            INSERT OR REPLACE INTO chapter_snapshots (
                book_id, story_index, chapter_id, chapter_recap,
                story_so_far, story_beats_json, prior_series_summary, provider_used, model_used, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            "#,
            params![
                book_id,
                story_index,
                chapter_id,
                chapter_recap,
                story_so_far,
                serde_json::to_string(story_beats)?,
                prior_series_summary,
                provider_used,
                model_used,
                utc_now(),
            ],
        )?;

        tx.execute(
            "DELETE FROM entity_snapshots WHERE book_id = ?1 AND story_index = ?2",
            params![book_id, story_index],
        )?;
        tx.execute(
            "DELETE FROM entity_events WHERE book_id = ?1 AND story_index = ?2",
            params![book_id, story_index],
        )?;

        for er in entity_rows {
            tx.execute(
                r#"
                INSERT OR REPLACE INTO entity_snapshots (
                    book_id, story_index, entity_id, canonical_name, aliases_json,
                    category, subtype, prominence, current_status, summary_so_far,
                    is_merged_away, merged_into_id
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                "#,
                params![
                    book_id,
                    story_index,
                    er.entity_id,
                    er.canonical_name,
                    serde_json::to_string(&er.aliases)?,
                    er.category,
                    er.subtype,
                    er.prominence,
                    er.current_status,
                    er.summary_so_far,
                    if er.is_merged_away { 1i64 } else { 0i64 },
                    er.merged_into_id,
                ],
            )?;
        }

        for ev in event_rows {
            tx.execute(
                r#"
                INSERT INTO entity_events (
                    book_id, story_index, entity_id, chapter_title, event_text
                ) VALUES (?1, ?2, ?3, ?4, ?5)
                "#,
                params![
                    book_id,
                    story_index,
                    ev.entity_id,
                    chapter_title,
                    ev.event_text,
                ],
            )?;
        }

        tx.execute(
            "UPDATE books SET updated_at = ?1 WHERE id = ?2",
            params![utc_now(), book_id],
        )?;

        tx.commit()?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Spoiler-Free Entity Queries
    // ------------------------------------------------------------------

    pub fn get_entities_at_chapter(
        &self,
        book_id: &str,
        max_story_index: i64,
        include_minor: bool,
        category: Option<&str>,
        query: Option<&str>,
    ) -> Result<Vec<EntitySnapshotView>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            r#"
            SELECT es.*
            FROM entity_snapshots es
            JOIN (
                SELECT entity_id, MAX(story_index) AS max_si
                FROM entity_snapshots
                WHERE book_id = ?1 AND story_index <= ?2
                GROUP BY entity_id
            ) latest
            ON es.entity_id = latest.entity_id
               AND es.story_index = latest.max_si
            WHERE es.book_id = ?1
              AND es.is_merged_away = 0
            ORDER BY
                CASE es.prominence
                    WHEN 'Major' THEN 1
                    WHEN 'Secondary' THEN 2
                    ELSE 3
                END,
                es.canonical_name COLLATE NOCASE ASC
            "#,
        )?;

        let q_lower = query
            .map(|q| q.trim().to_lowercase())
            .filter(|q| !q.is_empty());
        let cat_lower = category
            .map(|c| c.trim().to_lowercase())
            .filter(|c| !c.is_empty());

        let mut results = Vec::new();
        let rows = stmt.query_map(params![book_id, max_story_index], |r| {
            let aliases_json: String = r.get("aliases_json")?;
            let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
            Ok(EntitySnapshotView {
                entity_id: r.get("entity_id")?,
                canonical_name: r.get("canonical_name")?,
                aliases,
                category: r.get("category")?,
                subtype: r.get("subtype")?,
                prominence: r.get("prominence")?,
                current_status: r.get("current_status")?,
                summary_so_far: r.get("summary_so_far")?,
                last_updated_chapter: r.get("story_index")?,
            })
        })?;

        for ent in rows {
            let ent = ent?;
            if !include_minor && ent.prominence == "Minor" {
                continue;
            }
            if let Some(ref c) = cat_lower {
                if ent.category.to_lowercase() != *c {
                    continue;
                }
            }
            if let Some(ref q) = q_lower {
                let haystack = format!(
                    "{} {} {} {} {}",
                    ent.canonical_name,
                    ent.aliases.join(" "),
                    ent.category,
                    ent.subtype.as_deref().unwrap_or(""),
                    ent.summary_so_far
                )
                .to_lowercase();
                if !haystack.contains(q) {
                    continue;
                }
            }
            results.push(ent);
        }

        Ok(results)
    }

    fn get_book_chain(&self, conn: &Connection, book_id: &str) -> Result<Vec<(String, String)>> {
        let mut chain: Vec<(String, String)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut curr: Option<String> = Some(book_id.to_string());

        while let Some(id) = curr {
            if !seen.insert(id.clone()) {
                break;
            }
            let row = conn
                .query_row(
                    "SELECT id, title, previous_book_id FROM books WHERE id = ?1",
                    [&id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                        ))
                    },
                )
                .optional()?;
            match row {
                Some((bid, title, prev)) => {
                    chain.push((bid, title));
                    curr = prev;
                }
                None => break,
            }
        }
        chain.reverse();
        Ok(chain)
    }

    pub fn get_entity_detail_at_chapter(
        &self,
        book_id: &str,
        entity_id: &str,
        max_story_index: i64,
    ) -> Result<Option<EntityDetailView>> {
        let conn = self.connect()?;
        let row = conn
            .query_row(
                r#"
                SELECT entity_id, canonical_name, aliases_json, category, subtype,
                       prominence, current_status, summary_so_far, story_index, is_merged_away
                FROM entity_snapshots
                WHERE book_id = ?1 AND entity_id = ?2 AND story_index <= ?3
                ORDER BY story_index DESC
                LIMIT 1
                "#,
                params![book_id, entity_id, max_story_index],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, i64>(8)?,
                        r.get::<_, i64>(9)?,
                    ))
                },
            )
            .optional()?;

        let Some((
            eid,
            canonical_name,
            aliases_json,
            category,
            subtype,
            prominence,
            current_status,
            summary_so_far,
            last_updated_chapter,
            is_merged_away,
        )) = row
        else {
            return Ok(None);
        };

        if is_merged_away != 0 {
            return Ok(None);
        }

        let mut merged_stmt = conn.prepare(
            r#"
            SELECT DISTINCT entity_id
            FROM entity_snapshots
            WHERE book_id = ?1 AND merged_into_id = ?2 AND story_index <= ?3
            "#,
        )?;
        let merged_ids: Vec<String> = merged_stmt
            .query_map(params![book_id, entity_id, max_story_index], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;

        let mut all_ids = vec![entity_id.to_string()];
        all_ids.extend(merged_ids);

        let chain = self.get_book_chain(&conn, book_id)?;
        let mut timeline = Vec::new();
        let placeholders = vec!["?"; all_ids.len()].join(",");

        for (bk_id, bk_title) in chain {
            if bk_id == book_id {
                let sql = format!(
                    "SELECT e.story_index, e.chapter_title, c.part_title, e.event_text FROM entity_events e LEFT JOIN chapters c ON c.book_id = e.book_id AND c.story_index = e.story_index WHERE e.book_id = ? AND e.entity_id IN ({placeholders}) AND e.story_index <= ? ORDER BY e.story_index ASC, e.id ASC"
                );
                let mut bind_vals: Vec<rusqlite::types::Value> = Vec::new();
                bind_vals.push(bk_id.clone().into());
                for id in &all_ids {
                    bind_vals.push(id.clone().into());
                }
                bind_vals.push(max_story_index.into());
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(bind_vals), |r| {
                    Ok(EntityEventView {
                        book_id: bk_id.clone(),
                        book_title: bk_title.clone(),
                        story_index: r.get(0)?,
                        chapter_title: r.get(1)?,
                        part_title: r.get(2)?,
                        event_text: r.get(3)?,
                    })
                })?;
                for ev in rows {
                    timeline.push(ev?);
                }
            } else {
                let sql = format!(
                    "SELECT e.story_index, e.chapter_title, c.part_title, e.event_text FROM entity_events e LEFT JOIN chapters c ON c.book_id = e.book_id AND c.story_index = e.story_index WHERE e.book_id = ? AND e.entity_id IN ({placeholders}) ORDER BY e.story_index ASC, e.id ASC"
                );
                let mut bind_vals: Vec<rusqlite::types::Value> = Vec::new();
                bind_vals.push(bk_id.clone().into());
                for id in &all_ids {
                    bind_vals.push(id.clone().into());
                }
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(bind_vals), |r| {
                    Ok(EntityEventView {
                        book_id: bk_id.clone(),
                        book_title: bk_title.clone(),
                        story_index: r.get(0)?,
                        chapter_title: r.get(1)?,
                        part_title: r.get(2)?,
                        event_text: r.get(3)?,
                    })
                })?;
                for ev in rows {
                    timeline.push(ev?);
                }
            }
        }

        let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
        Ok(Some(EntityDetailView {
            entity_id: eid,
            canonical_name,
            aliases,
            category,
            subtype,
            prominence,
            current_status,
            summary_so_far,
            last_updated_chapter,
            timeline,
        }))
    }
}
