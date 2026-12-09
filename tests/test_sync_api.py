from __future__ import annotations

import sqlite3
from pathlib import Path

from fastapi.testclient import TestClient

from storysofar.app import create_app
from storysofar.models import ParsedBook, ParsedChapter
from storysofar.parsers.hashing import koreader_partial_md5
from tests.test_parsers import make_sample_epub


def test_sync_api_4_tier_matching_and_etag_sidecar(tmp_path: Path) -> None:
    app = create_app(db_path=tmp_path / "sync.db")
    client = TestClient(app)

    # 1. Ping
    ping = client.get("/api/sync/ping")
    assert ping.status_code == 200
    assert ping.json()["ok"] is True

    # 2. Upload an EPUB so partial_md5 is computed
    epub_path = make_sample_epub(tmp_path / "starlight.epub")
    expected_md5 = koreader_partial_md5(epub_path)

    with epub_path.open("rb") as f:
        up = client.post(
            "/api/books/upload",
            files={"file": ("starlight.epub", f, "application/epub+zip")},
            data={"provider_name": "ollama", "model_name": "llama3.1:8b", "auto_start": "false"},
        )
    assert up.status_code == 200
    book1 = up.json()["book"]

    # Also insert a KFX-style book with ASIN + "Last, First" author for cross-format matching tests
    db = app.state.db
    kfx_parsed = ParsedBook(
        title="Children of Time: Children of Time Book 1",
        author="Tchaikovsky, Adrian",
        asin="B00UBL1ETE",
        source_format="kfx",
        chapters=[
            ParsedChapter(
                raw_index=1,
                story_index=1,
                title="1.1 JUST A BARREL OF MONKEYS",
                source_ref="kfx:section:s1",
                text="Doctor Avrana Kern watched the planet below.",
                word_count=8,
            )
        ],
    )
    book2_id = db.create_book(kfx_parsed, "cot.kfx-zip", "ollama", "gemma4:31b")

    # Tier 1: Exact partial_md5 match
    m1 = client.post("/api/sync/match", json={"partial_md5": expected_md5})
    assert m1.status_code == 200
    assert m1.json()["confidence"] == "exact_hash"
    assert m1.json()["match"]["id"] == book1["id"]

    # Tier 2: Cross-format ASIN match (e.g. EPUB on Kindle vs KFX on PC)
    m2 = client.post("/api/sync/match", json={"partial_md5": "different_hash", "asin": "B00UBL1ETE"})
    assert m2.status_code == 200
    assert m2.json()["confidence"] == "identifier"
    assert m2.json()["match"]["id"] == book2_id

    # Tier 3: Normalized Title + Author match ("Children of Time" + "Adrian Tchaikovsky")
    m3 = client.post(
        "/api/sync/match",
        json={"title": "Children of Time", "author": "Adrian Tchaikovsky"},
    )
    assert m3.status_code == 200
    assert m3.json()["confidence"] == "title_author"
    assert m3.json()["match"]["id"] == book2_id

    # Status & Catalog endpoints
    catalog = client.get("/api/sync/books")
    assert catalog.status_code == 200
    assert len(catalog.json()["books"]) == 2

    st = client.get(f"/api/sync/books/{book2_id}/status")
    assert st.status_code == 200
    etag = st.json()["etag"]
    assert etag

    # Sidecar SQLite download + ETag 304 check
    dl = client.get(f"/api/sync/books/{book2_id}/sidecar?format=sqlite")
    assert dl.status_code == 200
    assert dl.headers.get("etag") == etag

    # Verify downloaded SQLite is readable with the exact tables store.lua expects
    sidecar_file = tmp_path / "downloaded.sqlite"
    sidecar_file.write_bytes(dl.content)
    conn = sqlite3.connect(str(sidecar_file))
    tables = {r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}
    conn.close()
    assert {"meta", "chapters", "chapter_snapshots", "entity_snapshots", "entity_events"} <= tables

    # Repeat request with If-None-Match -> 304 Not Modified
    dl_cached = client.get(
        f"/api/sync/books/{book2_id}/sidecar?format=sqlite",
        headers={"If-None-Match": etag},
    )
    assert dl_cached.status_code == 304
