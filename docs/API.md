# StorySoFar — API Specification

Base URL (default): `http://localhost:8000` (or `http://<lan-ip>:8000` when bound to `0.0.0.0`).

---

## 1. Web Application API

### `GET /api/providers`
Detects installed/running AI providers and their available models.

**Response `200 OK`:**
```json
{
  "providers": [
    {
      "id": "ollama",
      "label": "Ollama (Local)",
      "available": true,
      "reason": null,
      "models": [{ "id": "gemma4:31b", "label": "gemma4:31b" }],
      "default_model": "gemma4:31b"
    },
    {
      "id": "claude_cli",
      "label": "Claude Code CLI (Subscription)",
      "available": true,
      "reason": null,
      "models": [{ "id": "", "label": "Default (CLI setting)" }, { "id": "sonnet", "label": "Sonnet (latest)" }],
      "default_model": ""
    },
    {
      "id": "agy_cli",
      "label": "Antigravity CLI (Gemini Subscription)",
      "available": true,
      "reason": null,
      "models": [{ "id": "", "label": "Default (CLI setting)" }],
      "default_model": ""
    }
  ]
}
```

---

### `GET /api/books`
Lists all books with chapter counts, series info, generation status, and `is_running`.

### `POST /api/books/upload`
`multipart/form-data`:
- `file` *(required)*: `.epub`, `.kfx`, or `.kfx-zip`
- `provider_name` *(default: `"ollama"`)*: `"ollama" | "claude_cli" | "agy_cli"`
- `model_name` *(default: `""`)*
- `previous_book_id` *(optional)*: Book ID to seed Chapter 0 from (series continuity)
- `series_name` *(optional)*: Overrides auto-detected series name
- `auto_start` *(default: `true`)*: Immediately start background generation

**Errors:** `400` unsupported/malformed ebook, `422` DRM-protected KFX (`DRMION`), `404` unknown `previous_book_id`.

---

### `GET /api/books/{book_id}`
Returns `{ "book": {...}, "chapters": [...] }` (including `is_skipped`, `skip_reason`, `is_generated`, `source_ref`).

### `DELETE /api/books/{book_id}`
Pauses generation if running and deletes the book and all its snapshots/events.

### `POST /api/books/{book_id}/generate`
Starts or resumes generation from the next unfinished chapter. Optionally switches provider/model mid-book:
```json
{ "provider_name": "ollama", "model_name": "gemma4:31b" }
```

### `POST /api/books/{book_id}/pause`
Requests a clean pause after the current chapter finishes committing.

### `PUT /api/books/{book_id}/progress`
Saves the user's reading position (`0..N`, where `N` means *"No spoilers past Chapter N"*):
```json
{ "completed_chapter": 12 }
```

---

### `GET /api/books/{book_id}/summary`
Query params:
- `up_to` *(optional, int ≥ 0)*: Spoiler cap. Defaults to saved `current_chapter_completed`.

**Response `200 OK`:**
```json
{
  "requested_up_to": 12,
  "effective_up_to": 12,
  "latest_generated": 45,
  "story_so_far": "Plain-text cumulative summary...",
  "story_beats": [
    {
      "text": "[[ent_avrana_kern_1947f6|Avrana Kern]] deployed the uplift nanovirus...",
      "paragraph": 1,
      "chapter_added": 1
    }
  ],
  "prior_series_summary": null,
  "chapter_recaps": [
    {
      "story_index": 1,
      "chapter_title": "1.1 JUST A BARREL OF MONKEYS",
      "part_title": "1. GENESIS",
      "source_ref": "kfx:section:s1",
      "chapter_recap": "..."
    }
  ]
}
```

---

### `GET /api/books/{book_id}/entities`
Query params:
- `up_to` *(optional, int ≥ 0)*
- `include_minor` *(default: `false`)*
- `category` *(optional)*: Exact case-insensitive category filter
- `q` *(optional)*: Substring search across canonical name, aliases, category, subtype, and summary

**Response `200 OK`:**
```json
{
  "effective_up_to": 12,
  "categories": ["Character", "Group/Faction", "Item/Vehicle", "Location", "Lore/Concept"],
  "minor_count": 7,
  "entities": [
    {
      "entity_id": "ent_portia_3a1c2d",
      "canonical_name": "Portia",
      "aliases": ["Portia lineage"],
      "category": "Character",
      "subtype": "Jumping Spider / Explorer",
      "prominence": "Major",
      "current_status": "Continuing her journey north.",
      "summary_so_far": "An explorer from the [[ent_great_nest_7f2a1b|Great Nest]]...",
      "last_updated_chapter": 7
    }
  ]
}
```

### `GET /api/books/{book_id}/entities/{entity_id}`
Query params: `up_to` *(optional, int ≥ 0)*.
Returns the entity's spoiler-free snapshot plus its full `timeline` (including events from merged aliases and prior books in the series). Returns `404` if not yet introduced by `up_to` or merged away.

### `GET /api/books/{book_id}/export`
Query params: `format=json|sqlite` *(default: `json`)*.
Downloads `<title>.storysofar.json` or `<title>.storysofar.sqlite`.

---

## 2. KOReader Auto-Sync API (`/api/sync/*`)

All `/api/sync/*` endpoints check `Authorization: Bearer <STORYSOFAR_API_TOKEN>` **only** if `STORYSOFAR_API_TOKEN` is configured on the server (disabled by default for local LAN use).

### `GET /api/sync/ping`
Health check for KOReader's **Test & Save** button.
```json
{ "ok": true, "service": "storysofar", "version": "0.1.0" }
```

### `POST /api/sync/match`
Identifies which book on the server corresponds to the book currently open in KOReader using a **4-tier cascade**:
1. `exact_hash`: Exact match on KOReader's Kosync `partial_md5` checksum.
2. `identifier`: Exact match on `asin` or `isbn` (handles cross-format `.kfx-zip` ↔ `.epub`).
3. `title_author`: Normalized title (strips subtitles & parenthetical series tags) + normalized author (`"Last, First"` ↔ `"First Last"`).
4. Fallback: Returns `match: null` with up to 5 ranked `candidates` for one-time manual linking.

**Request:**
```json
{
  "partial_md5": "d41d8cd98f00b204e9800998ecf8427e",
  "title": "Children of Time",
  "author": "Adrian Tchaikovsky",
  "asin": "B00UBL1ETE",
  "isbn": null,
  "filename": "Children of Time.epub"
}
```

**Response `200 OK`:**
```json
{
  "match": {
    "id": "bk_2e80faf618",
    "title": "Children of Time: Children of Time Book 1",
    "author": "Tchaikovsky, Adrian",
    "generated_chapters": 68,
    "total_story_chapters": 68,
    "updated_at": "2026-12-09T09:10:00+00:00",
    "etag": "\"bk_2e80faf618-68-2026-12-09T09:10:00+00:00\""
  },
  "confidence": "identifier",
  "candidates": [ ... ]
}
```

### `GET /api/sync/books`
Returns a lightweight catalog of all books on the server for manual linking in KOReader.

### `POST /api/sync/upload`
Uploads a new ebook file (`.epub`, `.kfx`, or `.kfx-zip`) directly from KOReader (`multipart/form-data`):
- `file` *(required)*: Ebook file
- `provider_name` *(optional)*: AI provider ID; defaults to the most recently used available provider or the first available detected provider
- `model_name` *(optional)*: Model name; defaults to the resolved provider's default model
- `auto_start` *(default: `true`)*: Immediately start background summary generation

Deduplicates against existing books by `partial_md5` (before parsing) and by ASIN/ISBN or normalized title + author (after parsing). If the book already exists, returns `"already_existed": true` with the existing book metadata without creating a duplicate.

**Response `200 OK`:**
```json
{
  "book": {
    "id": "bk_2e80faf618",
    "title": "Children of Time",
    "author": "Adrian Tchaikovsky",
    "generated_chapters": 0,
    "total_story_chapters": 68,
    "status": "pending",
    "updated_at": "2026-12-09T09:10:00+00:00",
    "etag": "\"bk_2e80faf618-0-2026-12-09T09:10:00+00:00\"",
    "is_running": true
  },
  "already_existed": false
}
```

### `GET /api/sync/books/{book_id}/status`
Lightweight metadata check returning `generated_chapters`, `total_story_chapters`, `status`, `updated_at`, and `etag`.

### `GET /api/sync/books/{book_id}/sidecar`
Query params: `format=sqlite|json` *(default: `sqlite`)*.
Headers:
- Request: optional `If-None-Match: <etag>`
- Response: `ETag: <etag>`

Returns `304 Not Modified` when the sidecar hasn't changed since the client's last download; otherwise streams the self-contained `.storysofar.sqlite` (or `.json`) file.
