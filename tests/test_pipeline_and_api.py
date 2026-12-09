from __future__ import annotations

import json
import sqlite3
from pathlib import Path
from typing import Any

from fastapi.testclient import TestClient
import pytest

from storysofar.app import create_app
from storysofar.db import Database
from storysofar.exporter import export_sidecar_json, export_sidecar_sqlite
from storysofar.models import ParsedBook, ParsedChapter
from storysofar.pipeline.runner import process_book
from storysofar.providers.base import LLMProvider
from tests.test_parsers import make_sample_epub


class ScriptedMockProvider(LLMProvider):
    """Deterministic mock LLM provider for testing spoiler boundaries, merges, chunking, and series."""

    name = "mock"
    model = "mock-v1"

    def __init__(self, responses: list[dict[str, Any]], chunk_char_limit: int = 24000) -> None:
        self._responses = list(responses)
        self.chunk_char_limit = chunk_char_limit
        self.calls: list[str] = []

    async def _complete_raw(
        self, system_prompt: str, user_prompt: str, json_schema: dict[str, Any]
    ) -> str:
        self.calls.append(user_prompt)
        if not self._responses:
            raise AssertionError("Mock provider ran out of scripted responses")
        return json.dumps(self._responses.pop(0))


def _make_parsed_book(title: str, chapters: list[tuple[str, str]], series: str = "Orbital Chronicles") -> ParsedBook:
    chs = [
        ParsedChapter(
            raw_index=i,
            story_index=i,
            title=t,
            source_ref=f"ch{i}.xhtml",
            text=txt,
            word_count=len(txt.split()),
        )
        for i, (t, txt) in enumerate(chapters, start=1)
    ]
    return ParsedBook(
        title=title,
        author="Ada Lovelace",
        series_name=series,
        source_format="epub",
        chapters=chs,
    )


@pytest.mark.asyncio
async def test_rolling_pipeline_spoiler_safety_entity_merge_and_series(tmp_path: Path) -> None:
    db = Database(tmp_path / "test.db")

    book1_parsed = _make_parsed_book(
        "Starlight Drift",
        [
            ("The Signal", "Elena aboard the Meridian notices a hooded Stranger."),
            ("Europa Orbit", "The Meridian reaches Europa Station. A minor dockworker waves."),
            ("The Reveal", "The Stranger removes his hood—he is Marcus Vance, Elena's brother!"),
        ],
    )
    b1_id = db.create_book(book1_parsed, "book1.epub", "mock", "mock-v1")

    # Scripted responses for Book 1 Ch 1..3
    ch1_resp = {
        "chapter_recap": "[[Elena Vance]] detects a mysterious signal while [[The Stranger]] boards the [[Meridian]].",
        "story_beats": [
            {
                "text": "Captain [[Elena Vance]] aboard the starship [[Meridian]] picks up a signal as [[The Stranger]] slips aboard.",
                "paragraph": 1,
                "chapter_added": 1,
            }
        ],
        "entity_updates": [
            {
                "entity_id": None,
                "merged_from_ids": [],
                "canonical_name": "Elena Vance",
                "aliases": ["Captain Vance"],
                "category": "Character",
                "subtype": "Starship Captain",
                "prominence": "Major",
                "current_status": "Alive, commanding the Meridian",
                "summary_so_far": "Captain of the starship Meridian investigating a signal from Europa.",
                "chapter_event": "Detects the signal and sets course for Europa.",
            },
            {
                "entity_id": None,
                "merged_from_ids": [],
                "canonical_name": "The Stranger",
                "aliases": ["Hooded figure"],
                "category": "Character",
                "subtype": "Unknown",
                "prominence": "Secondary",
                "current_status": "Hiding on the lower decks",
                "summary_so_far": "An unidentified hooded passenger who snuck aboard the Meridian.",
                "chapter_event": "Boards the Meridian before departure and disappears below decks.",
            },
            {
                "entity_id": None,
                "merged_from_ids": [],
                "canonical_name": "Meridian",
                "aliases": [],
                "category": "Item/Vehicle",
                "subtype": "Spaceship",
                "prominence": "Major",
                "current_status": "En route to Europa",
                "summary_so_far": "Elena Vance's starship.",
                "chapter_event": "Departs toward Europa Station.",
            },
        ],
    }

    ch2_resp = {
        "chapter_recap": "The Meridian docks at Europa Station.",
        "story_beats": [
            {
                "text": "Elena brings the Meridian into Europa Station while the hooded Stranger remains hidden aboard.",
                "paragraph": 1,
                "chapter_added": 2,
            }
        ],
        "entity_updates": [
            {
                "entity_id": None,
                "merged_from_ids": [],
                "canonical_name": "Dockworker",
                "aliases": [],
                "category": "Character",
                "subtype": "Crew",
                "prominence": "Minor",
                "current_status": "Working at Bay 4",
                "summary_so_far": "A station dockworker who guides the Meridian in.",
                "chapter_event": "Waves the Meridian into Bay 4.",
            }
        ],
    }

    # Run Ch 1 and Ch 2 first to capture the generated entity_id for "The Stranger"
    provider_part1 = ScriptedMockProvider([ch1_resp, ch2_resp])
    # Pause after Ch 2? Easier: run Ch 1-2 by mocking Ch 3 dynamically in a custom provider!
    class MergeAwareProvider(LLMProvider):
        name = "mock"
        model = "mock-v1"

        async def _complete_raw(self, system_prompt: str, user_prompt: str, json_schema: dict[str, Any]) -> str:
            if "Current Chapter: #1" in user_prompt:
                return json.dumps(ch1_resp)
            if "Current Chapter: #2" in user_prompt:
                return json.dumps(ch2_resp)
            # Chapter 3: extract The Stranger's ID from the registry in user_prompt
            ents = db.get_entities_at_chapter(b1_id, 2, include_minor=True)
            stranger_id = next(e.entity_id for e in ents if e.canonical_name == "The Stranger")
            return json.dumps(
                {
                    "chapter_recap": "The Stranger reveals himself to be Marcus Vance, Elena's presumed-dead brother.",
                    "story_beats": [
                        {
                            "text": "At Europa Station, Elena learns the stowaway Stranger is actually her brother Marcus Vance.",
                            "paragraph": 1,
                            "chapter_added": 3,
                        }
                    ],
                    "entity_updates": [
                        {
                            "entity_id": None,
                            "merged_from_ids": [stranger_id],
                            "canonical_name": "Marcus Vance",
                            "aliases": ["The Stranger"],
                            "category": "Character",
                            "subtype": "Fugitive",
                            "prominence": "Major",
                            "current_status": "Reunited with Elena on Europa Station",
                            "summary_so_far": "Elena's brother, previously thought dead, who stowed away as the Stranger.",
                            "chapter_event": "Reveals his true identity to Elena.",
                        }
                    ],
                }
            )

    await process_book(db, b1_id, provider=MergeAwareProvider())
    assert db.get_book(b1_id)["status"] == "completed"

    # --- Verify ZERO SPOILERS at Chapter 2 ---
    ents_ch2_default = db.get_entities_at_chapter(b1_id, 2, include_minor=False)
    names_ch2 = {e.canonical_name for e in ents_ch2_default}
    assert "Elena Vance" in names_ch2
    assert "The Stranger" in names_ch2
    assert "Marcus Vance" not in names_ch2  # Spoiler from Ch 3 MUST NOT appear at Ch 2!
    assert "Dockworker" not in names_ch2  # Minor excluded by default

    ents_ch2_with_minor = db.get_entities_at_chapter(b1_id, 2, include_minor=True)
    assert "Dockworker" in {e.canonical_name for e in ents_ch2_with_minor}

    # --- Verify SEAMLESS MERGE at Chapter 3 ---
    ents_ch3 = db.get_entities_at_chapter(b1_id, 3, include_minor=False)
    names_ch3 = {e.canonical_name for e in ents_ch3}
    assert "Marcus Vance" in names_ch3
    assert "The Stranger" not in names_ch3  # Merged away at Ch 3!

    marcus = next(e for e in ents_ch3 if e.canonical_name == "Marcus Vance")
    assert "The Stranger" in marcus.aliases

    # Marcus's timeline at Ch 3 should inherit Ch 1's event from "The Stranger" + Ch 3's reveal!
    marcus_detail = db.get_entity_detail_at_chapter(b1_id, marcus.entity_id, 3)
    assert marcus_detail is not None
    assert len(marcus_detail.timeline) == 2
    assert marcus_detail.timeline[0].story_index == 1
    assert marcus_detail.timeline[1].story_index == 3

    # --- Verify MULTI-BOOK SERIES CONTINUITY (Book 2 seeded from Book 1) ---
    book2_parsed = _make_parsed_book(
        "Starlight Burn",
        [("Aftermath", "Elena and Marcus leave Europa aboard the Meridian.")],
    )
    b2_id = db.create_book(book2_parsed, "book2.epub", "mock", "mock-v1", previous_book_id=b1_id)

    # Before generating Book 2 Ch 1, Chapter 0 should already have Book 1's state!
    b2_ch0_ents = db.get_entities_at_chapter(b2_id, 0, include_minor=False)
    assert "Marcus Vance" in {e.canonical_name for e in b2_ch0_ents}

    b2_provider = ScriptedMockProvider(
        [
            {
                "chapter_recap": "Elena and Marcus escape Europa Station aboard the Meridian.",
                "story_beats": [
                    {
                        "text": "Following their reunion in Book 1, Elena and Marcus flee Europa aboard the Meridian.",
                        "paragraph": 1,
                        "chapter_added": 1,
                    }
                ],
                "entity_updates": [
                    {
                        "entity_id": marcus.entity_id,
                        "merged_from_ids": [],
                        "canonical_name": "Marcus Vance",
                        "aliases": ["The Stranger"],
                        "category": "Character",
                        "subtype": "Fugitive",
                        "prominence": "Major",
                        "current_status": "Aboard the Meridian heading to Mars",
                        "summary_so_far": "Elena's brother, now escaping Europa with her.",
                        "chapter_event": "Helps pilot the Meridian out of Europa's gravity well.",
                    }
                ],
            }
        ]
    )
    await process_book(db, b2_id, provider=b2_provider)

    # Book 2 timeline for Marcus should span Book 1 AND Book 2!
    b2_marcus = db.get_entity_detail_at_chapter(b2_id, marcus.entity_id, 1)
    assert b2_marcus is not None
    assert [ev.book_title for ev in b2_marcus.timeline] == [
        "Starlight Drift",
        "Starlight Burn",
    ]

    # --- Verify Portable Sidecar Exports ---
    json_out = export_sidecar_json(db, b1_id, tmp_path / "b1.storysofar.json")
    exported_json = json.loads(json_out.read_text(encoding="utf-8"))
    assert exported_json["schema_version"] == 1
    assert len(exported_json["chapter_snapshots"]) == 3

    sqlite_out = export_sidecar_sqlite(db, b1_id, tmp_path / "b1.storysofar.sqlite")
    conn = sqlite3.connect(str(sqlite_out))
    snap_count = conn.execute("SELECT COUNT(*) FROM chapter_snapshots").fetchone()[0]
    conn.close()
    assert snap_count == 3


@pytest.mark.asyncio
async def test_long_chapter_chunking_subpass(tmp_path: Path) -> None:
    db = Database(tmp_path / "chunk.db")
    long_text = "\n\n".join([f"Paragraph {i}: Captain Elena examines the ancient alien artifact." for i in range(120)])
    parsed = _make_parsed_book("Long Chapter Book", [("Giant Chapter", long_text)])
    bid = db.create_book(parsed, "long.epub", "mock", "mock-v1")

    # Force chunking with a small chunk_char_limit=4000
    chunk_resp = {"events": ["Elena examines the artifact."], "entity_mentions": ["Elena", "Artifact"]}
    final_resp = {
        "chapter_recap": "Elena examines the ancient alien artifact.",
        "story_beats": [
            {
                "text": "Elena finds and studies an ancient artifact.",
                "paragraph": 1,
                "chapter_added": 1,
            }
        ],
        "entity_updates": [],
    }
    provider = ScriptedMockProvider([chunk_resp, chunk_resp, chunk_resp, final_resp], chunk_char_limit=4000)
    await process_book(db, bid, provider=provider)
    assert db.get_book(bid)["status"] == "completed"
    # Should have run at least 2 chunk sub-passes + 1 main chapter pass
    assert len(provider.calls) >= 3


def test_fastapi_upload_and_endpoints(tmp_path: Path) -> None:
    app = create_app(db_path=tmp_path / "api.db")
    client = TestClient(app)

    # Index page loads
    resp = client.get("/")
    assert resp.status_code == 200
    assert "StorySoFar" in resp.text

    # Upload an EPUB with auto_start=false so we don't hit a live LLM during unit tests
    epub_path = make_sample_epub(tmp_path / "sample.epub")
    with epub_path.open("rb") as f:
        up = client.post(
            "/api/books/upload",
            files={"file": ("sample.epub", f, "application/epub+zip")},
            data={"provider_name": "ollama", "model_name": "llama3.1:8b", "auto_start": "false"},
        )
    assert up.status_code == 200
    book = up.json()["book"]
    assert book["title"] == "Starlight Drift"
    assert book["total_story_chapters"] == 2
    assert book["skipped_chapters"] == 2

    # Export endpoints work
    exp_json = client.get(f"/api/books/{book['id']}/export?format=json")
    assert exp_json.status_code == 200
    exp_sq = client.get(f"/api/books/{book['id']}/export?format=sqlite")
    assert exp_sq.status_code == 200
