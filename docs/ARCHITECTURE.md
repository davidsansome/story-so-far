# StorySoFar — Architecture & Design Decisions

This document captures the system architecture, key design decisions, data model, and platform gotchas so any developer or AI agent can immediately understand and extend the codebase.

---

## 1. High-Level System Overview

```text
Ebook (.epub / .kfx / .kfx-zip)
        │
        ▼
Format Parsers + Heuristic Front/Back-Matter Filter (src/storysofar/parsers/)
        │  Normalized ParsedBook (metadata, cover, ASIN/ISBN, chapters + source_ref)
        ▼
Rolling Chapter-by-Chapter State Machine (src/storysofar/pipeline/runner.py)
        │  Calls pluggable LLMProvider (Ollama | Claude CLI | agy CLI)
        ▼
SQLite Snapshot Store (src/storysofar/db.py → data/storysofar.db)
        ├──► Local FastAPI Web UI (src/storysofar/app.py + static/)
        └──► KOReader Auto-Sync API (/api/sync/*) ──► Portable .storysofar.sqlite
                                                            │
                                                            ▼
                                              koreader/storysofar.koplugin/
                                              (Offline ljsqlite3 + ScrollHtmlWidget)
```

---

## 2. Repository Layout

```text
story-so-far/
├── pyproject.toml                       # Python 3.11+ package & dev dependencies
├── README.md                            # Human setup guide (server + KOReader)
├── docs/
│   ├── ARCHITECTURE.md                  # This document
│   └── API.md                           # Full Web + KOReader Sync API spec
├── src/storysofar/
│   ├── app.py                           # FastAPI app, Web API, Sync API, static mounts
│   ├── cli.py                           # `storysofar` uvicorn CLI entry point
│   ├── config.py                        # Env-var configuration (Settings)
│   ├── db.py                            # SQLite schema, migrations, snapshot queries, 4-tier matching
│   ├── exporter.py                      # Portable .storysofar.json and .storysofar.sqlite exporters
│   ├── models.py                        # Pydantic models (ParsedBook, StoryBeat, ChapterDeltaOutput, views)
│   ├── parsers/
│   │   ├── __init__.py                  # Extension dispatcher (.epub, .kfx, .kfx-zip)
│   │   ├── epub.py                      # ebooklib + BeautifulSoup EPUB parser
│   │   ├── kfx.py                       # Pure-Python Amazon Ion 1.0 + CONT/ENTY KFX/KFX-ZIP parser
│   │   ├── filters.py                   # Automatic front/back-matter heuristic filter
│   │   └── hashing.py                   # KOReader Kosync partial_md5 + title/author normalizers
│   ├── providers/
│   │   ├── __init__.py                  # Provider factory + parallel detect_providers()
│   │   ├── base.py                      # LLMProvider ABC, JSON envelope unwrapping, Pydantic retry loop
│   │   ├── ollama.py                    # Async Ollama /api/chat provider + /api/tags model listing
│   │   └── cli_providers.py             # Claude Code CLI & Antigravity CLI subprocess providers
│   ├── pipeline/
│   │   └── runner.py                    # Rolling state machine, chunking sub-pass, entity tag resolver
│   └── static/
│       ├── index.html                   # Single-page light-mode UI (zero Node build step)
│       ├── styles.css                   # Light paper theme, subtle highlights, entity links
│       └── app.js                       # Library, Spoiler Shield, rich text renderer, entity drawer
├── koreader/storysofar.koplugin/
│   ├── _meta.lua                        # Plugin registration
│   ├── main.lua                         # Menus, gestures, auto chapter detection, Dict + Highlight hooks
│   ├── store.lua                        # Offline ljsqlite3 queries + On This Page & highlight matching
│   ├── sync.lua                         # HTTP client for /api/sync/* + atomic ETag downloads
│   └── ui.lua                           # ScrollHtmlWidget dialogs (highlights + tappable entity links)
└── tests/
    ├── test_parsers.py                  # EPUB, synthetic binary Ion KFX/KFX-ZIP, DRM detection
    ├── test_pipeline_and_api.py         # Zero-spoiler boundaries, merges, series, chunking, FastAPI
    └── test_sync_api.py                 # 4-tier matching, partial_md5, sidecar SQLite, 304 ETag
```

---

## 3. Key Design Decisions

### 3.1 Rolling Chapter-by-Chapter State Machine (Zero Spoilers by Construction)
- **Why not feed Chapters `1..N` on every step?** Re-feeding full text is $O(N^2)$ tokens and overflows local Ollama context windows.
- **How it works:** Chapter `i` receives only (a) `story_beats` from Chapter `i-1`, (b) a compact JSON registry of active entities as of Chapter `i-1`, and (c) the text of Chapter `i`. Future chapters never enter the prompt, preventing plot/identity spoiler leakage structurally.
- **Long-chapter safety net:** If `len(chapter_text) > provider.chunk_char_limit`, the chapter is split on paragraph boundaries and summarized into chronological `ChunkNotesOutput` excerpts first before running the main `ChapterDeltaOutput` pass.
- **Resumability:** Each chapter commits atomically via `db.save_chapter_result()`. Stopping, hitting a rate limit, or switching LLM providers mid-book resumes cleanly at `latest_generated_story_index + 1`.

### 3.2 Delta Entity Snapshots & Spoiler-Free Merging
- Rather than duplicating every unchanged entity on every chapter, `entity_snapshots` stores a row at `(book_id, story_index, entity_id)` **only when an entity is introduced, updated, aliased, promoted, or merged**.
- To query the exact state at reading position `K`:
  ```sql
  SELECT es.*
  FROM entity_snapshots es
  JOIN (
      SELECT entity_id, MAX(story_index) AS max_si
      FROM entity_snapshots
      WHERE book_id = ? AND story_index <= ?
      GROUP BY entity_id
  ) latest ON es.entity_id = latest.entity_id AND es.story_index = latest.max_si
  WHERE es.book_id = ? AND es.is_merged_away = 0
  ```
- **Identity reveals / merges (`merged_from_ids`):** When `"The Stranger"` (introduced Ch 1) is revealed to be `"Marcus Vance"` in Ch 10:
  - At Ch 10, `"The Stranger"` gets a snapshot with `is_merged_away = 1, merged_into_id = ent_marcus`.
  - `"Marcus Vance"` inherits `"The Stranger"` in `aliases` and `get_entity_detail_at_chapter` unions `entity_events` across `[ent_marcus, ent_stranger]` where `story_index <= K`.
  - Viewing the book at Ch 5 still shows `"The Stranger"` with zero mention of `"Marcus Vance"`.

### 3.3 Multi-Book Series Continuity
- When Book 2 is uploaded with `previous_book_id = book1_id`, `db.seed_book_from_previous()` copies Book 1's final `story_so_far` and active `entity_snapshots` into Book 2 at `story_index = 0`.
- Entity detail timelines walk `books.previous_book_id` backwards to stitch chronological events across all prior books in the series.

### 3.4 Recency-Weighted `story_beats` & Inline `[[entity_id|Label]]` Tags
- `ChapterDeltaOutput` requires `story_beats: list[StoryBeat]` where each beat is a single sentence with `{text, paragraph (1..3), chapter_added}`.
- **Why `chapter_added: int` instead of a boolean?** The UI (web and KOReader) can dynamically adjust the recency window (`Last 1 ch`, `Last 2 ch`, `Off`) without regenerating.
- **Required fields for local models:** On Ollama (`gemma4:31b` etc.), optional/defaulted fields in JSON schemas (`Optional[str] = None`) cause models to lazily output `null`. `subtype`, `prominence`, `paragraph`, and `story_beats` are all strictly **required** in `models.py` (and `story_so_far` was removed from the LLM output schema since it is derived from `story_beats`).
- **Inline entity tagging:** The LLM tags characters/objects as `[[entity_id|Display Name]]` (or `[[Display Name]]` for newly introduced entities in the current chapter). `runner.py` post-processes `chapter_recap`, `story_beats`, `summary_so_far`, `current_status`, and `event_text` to resolve new names/merged IDs to canonical `[[entity_id|Label]]` tokens and strip any unresolved brackets.

### 3.5 Pure-Python KFX / KFX-ZIP Parser (Zero External Tools)
- `parsers/kfx.py` implements a self-contained **Amazon Ion 1.0 binary decoder** + **KFX `CONT`/`ENTY` container reader** + `.kfx-zip` archive loader with `DRMION` detection.
- **Real-world KFX quirks handled** (verified 66/66 on a real Kindle library):
  - Multi-container `.kfx-zip` files store the document-local symbol table in `metadata.kfx` (`doc_symbol_offset`/`doc_symbol_length`)—Pass 1 extracts it and shares it across all containers in Pass 2.
  - Exact Amazon YJ symbol IDs: `reading_orders=$169`, `sections=$170`, `section_name=$174`, `index=$403`, `key=$492`, `value=$307`, `nav_type=$235`, `representation=$241`, `label=$244`.
  - Multi-chapter single-section KFX files are split cleanly whenever a new TOC `target_position.id` is encountered while walking storyline blocks in order.
  - Cover images fall back to the largest JPEG/PNG `bcRawMedia` blob (ignoring small inline `.jxr` graphics).
- **EPUB TOC precedence:** In `parsers/epub.py`, child chapter links override a parent `Part` section that shares the same `href`.

### 3.6 LLM Provider Layer & Windows Gotchas
- **Windows + `uvicorn --reload`:** Uvicorn's `--reload` on Windows uses `SelectorEventLoop`, where `asyncio.create_subprocess_exec()` raises a bare `NotImplementedError()` (with empty `str(exc)`!). All CLI subprocess calls (`claude`, `agy`) therefore run via `await asyncio.to_thread(subprocess.run, ...)` and pipe prompts over `stdin` (avoiding Windows' 32KB command-line limit).
- **Windows `PATH` discovery:** `resolve_cli_path()` augments `os.environ["PATH"]` with the Windows User `PATH` registry key (`HKCU\Environment\Path`) plus `%LOCALAPPDATA%\agy\bin`, `%USERPROFILE%\.local\bin`, and `%APPDATA%\npm` so newly installed CLIs are always detected.
- **Model discovery:** Ollama queries `/api/tags`; `agy` runs `agy models`; `claude` parses advertised aliases from `claude --help` plus `~/.claude/settings.json`.

### 3.7 KOReader Plugin (`koreader/storysofar.koplugin/`)
- **Offline-first:** Downloads a compact `.storysofar.sqlite` sidecar into `<book>.sdr/storysofar.sqlite` (calling `util.makePath()` first, with fallback to `koreader/storysofar_cache/`). Reads offline via KOReader's bundled `lua-ljsqlite3`.
- **Rich e-ink dialogs (`ui.lua`):** Uses `ScrollHtmlWidget` + CSS (`background-color: #dcdad0` for recent sentences, `<a href="entity:...">` handled via `html_link_tapped_callback`) rather than plain-text `TextViewer`.
- **Dual long-press hooks (`main.lua`):** Single-word long-presses in KOReader open `DictQuickLookup` (not `ReaderHighlight`). We hook **both** `ReaderHighlight:addToHighlightDialog` and `DictQuickLookup` (`addToDictButtons` + legacy `tweak_buttons_func`), and **only show the StorySoFar button when the selected word matches a known entity** as of the current spoiler boundary.
- **"On This Page":** Extracts visible page text (`getTextFromXPointers` for CREngine EPUBs; `getPageText` for MuPDF) and scans against known entity names & aliases for instant one-tap access in **Tools → StorySoFar → On This Page** and at the top of **Characters & Objects**.

---

## 4. Database Schemas

### Server SQLite (`data/storysofar.db`)
- `series (id, name, created_at)`
- `books (id, title, author, series_id, series_order, previous_book_id, source_format, source_filename, partial_md5, asin, isbn, cover_path, current_chapter_completed, provider_name, model_name, status, last_error, created_at, updated_at)`
- `chapters (id, book_id, raw_index, story_index, title, part_title, source_ref, text, word_count, is_skipped, skip_reason)`
- `chapter_snapshots (id, book_id, story_index, chapter_id, chapter_recap, story_so_far, story_beats_json, prior_series_summary, provider_used, model_used, created_at)`
- `entity_snapshots (id, book_id, story_index, entity_id, canonical_name, aliases_json, category, subtype, prominence, current_status, summary_so_far, is_merged_away, merged_into_id)`
- `entity_events (id, book_id, story_index, entity_id, chapter_title, event_text)`

Forward migrations run automatically in `Database.init_schema()` via `PRAGMA table_info(...)` + `ALTER TABLE`.

### Portable Sidecar SQLite (`.storysofar.sqlite`)
Single-book stripped schema consumed by `koreader/storysofar.koplugin/store.lua`:
- `meta (key, value)` — JSON-encoded book metadata + `schema_version`
- `chapters (raw_index, story_index, title, part_title, source_ref, word_count, is_skipped)`
- `chapter_snapshots (story_index, chapter_recap, story_so_far, story_beats_json, prior_series_summary)`
- `entity_snapshots (story_index, entity_id, canonical_name, aliases_json, category, subtype, prominence, current_status, summary_so_far, is_merged_away, merged_into_id)`
- `entity_events (id, story_index, entity_id, chapter_title, event_text)`

---

## 5. Development & Testing Workflow

- **Run tests:** `.\.venv\Scripts\pytest.exe -v` (currently 7 tests covering EPUB/KFX/DRM parsing, rolling spoiler boundaries, entity merging, series chaining, long-chapter chunking, Web API, and 4-tier Sync API + ETag `304`).
- **Run dev server:** `.\.venv\Scripts\storysofar.exe --host 0.0.0.0 --port 8000 --reload` *(Note: `--reload` will restart in-flight background generation jobs whenever `.py` files are modified; completed chapters are preserved in SQLite.)*
- **Deploy plugin to Kindle over SSH:** `scp -r koreader/storysofar.koplugin root@<kindle-ip>:/mnt/us/koreader/plugins/` followed by **Exit → Restart KOReader**.
