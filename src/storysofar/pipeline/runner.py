from __future__ import annotations

import asyncio
import json
import logging
import re
import uuid
from typing import Any, Callable, Optional

logger = logging.getLogger(__name__)

from storysofar.db import Database
from storysofar.models import (
    ChapterDeltaOutput,
    ChunkNotesOutput,
    EntitySnapshotView,
    SEED_CATEGORIES,
)
from storysofar.providers import LLMProvider, create_provider


SYSTEM_PROMPT = f"""You are StorySoFar, a meticulous, SPOILER-FREE literary continuity editor.
Your job is to process a book strictly one chapter at a time and produce a structured JSON update.

RULES:
1. ZERO SPOILERS: Only summarize facts explicitly revealed up through the end of the current chapter. Never guess, foreshadow, or reference anything outside the provided text and prior state.
2. GENERAL PLOT & RECENCY WEIGHTING:
   - `chapter_recap`: 1-2 concise paragraphs summarizing ONLY what happened in this chapter.
   - `story_beats`: An ordered list of individual sentences that together read as a cohesive **2-3 paragraph** overall "Story So Far" (assign `paragraph` = 1, 2, or 3 so sentences flow naturally as prose, NOT a chapter-by-chapter list).
     * WEIGHT RECENT CHAPTERS HIGHER: Condense distant/earlier chapters into brief high-level background sentences, while giving the most recent 1-2 chapters richer, fresher detail so a returning reader immediately remembers where things left off.
     * Each sentence MUST have `chapter_added`: preserve the original chapter number for carried-over earlier sentences (0 for prior-book series context), and set `chapter_added` to the current chapter number ONLY for sentences containing new information from this chapter.
3. INLINE CHARACTER & OBJECT TAGS:
   - Inside `story_beats[].text` and `chapter_recap`, tag notable characters and objects inline using `[[entity_id|Display Name]]` (using the exact `entity_id` from the registry).
   - For a brand-new character or object first introduced in THIS chapter (not yet in the registry), tag it as `[[Display Name]]` using the exact `canonical_name` you give it in `entity_updates`.
4. CHARACTERS & OBJECTS (`entity_updates`):
   - Track notable characters AND notable objects/world elements across any genre (towns, cities, planets, spaceships, species, factions, artifacts, technologies, institutions, etc.).
   - Seed categories: {", ".join(SEED_CATEGORIES)}. You may introduce a new concise category (e.g., "Species", "Event", "Technology") if this book clearly warrants one, and always use `subtype` for specific genre tags (e.g., "Spaceship", "Planet", "Guild").
   - Assign `prominence`: "Major" (central to the plot), "Secondary" (notable/recurring), or "Minor" (briefly relevant). Skip completely trivial one-off background mentions.
   - DELTA ONLY: Only include entities that are newly introduced, updated, aliased, promoted, or merged in THIS chapter. Reuse the exact `entity_id` from the provided registry when updating an existing entity.
   - ALIASES & MERGES: If an existing entity (e.g., "the Stranger") is revealed in this chapter to be another existing entity (e.g., "Marcus Vance"), emit the unified entity with `merged_from_ids` containing the old entity's `entity_id`, and include the old name in `aliases`.
   - Write `summary_so_far` and `current_status` strictly as of the END of this chapter, and `chapter_event` describing what specifically happened to/with this entity in THIS chapter.

Return ONLY valid JSON matching the requested schema."""


CHUNK_SYSTEM_PROMPT = """You are extracting chronological plot and entity notes from one excerpt of a long book chapter.
Be concise, factual, and preserve all character/location/object names, aliases, and status changes.
Return ONLY valid JSON matching the schema."""


def _slugify_id(name: str) -> str:
    slug = re.sub(r"[^a-z0-9]+", "_", name.lower()).strip("_")[:24] or "entity"
    return f"ent_{slug}_{uuid.uuid4().hex[:6]}"


def _split_into_chunks(text: str, max_chars: int) -> list[str]:
    paragraphs = [p.strip() for p in text.split("\n\n") if p.strip()]
    chunks: list[str] = []
    current: list[str] = []
    cur_len = 0

    for p in paragraphs:
        if len(p) > max_chars:
            if current:
                chunks.append("\n\n".join(current))
                current, cur_len = [], 0
            for i in range(0, len(p), max_chars):
                chunks.append(p[i : i + max_chars])
            continue

        if cur_len + len(p) + 2 > max_chars and current:
            chunks.append("\n\n".join(current))
            current = [p]
            cur_len = len(p)
        else:
            current.append(p)
            cur_len += len(p) + 2

    if current:
        chunks.append("\n\n".join(current))
    return chunks


def _format_entity_registry(entities: list[EntitySnapshotView]) -> str:
    if not entities:
        return "(None tracked yet — this is the start of the story.)"
    compact = [
        {
            "entity_id": e.entity_id,
            "name": e.canonical_name,
            "aliases": e.aliases,
            "category": e.category,
            "subtype": e.subtype,
            "prominence": e.prominence,
            "status": e.current_status,
        }
        for e in entities
    ]
    return json.dumps(compact, ensure_ascii=False)


def _dedupe_aliases(aliases: list[str], canonical_name: str) -> list[str]:
    seen: set[str] = {canonical_name.strip().lower()}
    out: list[str] = []
    for a in aliases:
        clean = a.strip()
        if clean and clean.lower() not in seen:
            seen.add(clean.lower())
            out.append(clean)
    return out


_ENTITY_TAG_RE = re.compile(r"\[\[([^\[\]]+)\]\]")


def _resolve_entity_tags(
    text: str,
    valid_ids: set[str],
    name_to_id: dict[str, str],
    merged_map: dict[str, str],
) -> str:
    """Normalize [[entity_id|Label]] or [[Name]] tags to valid [[entity_id|Label]] tokens."""
    if not text or "[[" not in text:
        return text

    def _repl(match: re.Match[str]) -> str:
        inner = match.group(1).strip()
        if "|" in inner:
            raw_ref, label = [p.strip() for p in inner.split("|", 1)]
        else:
            raw_ref, label = inner, inner

        if not label:
            return ""

        resolved_id = merged_map.get(raw_ref, raw_ref)
        if resolved_id in valid_ids:
            return f"[[{resolved_id}|{label}]]"

        for candidate in (raw_ref.lower(), label.lower()):
            if candidate in name_to_id:
                return f"[[{name_to_id[candidate]}|{label}]]"

        return label

    return _ENTITY_TAG_RE.sub(_repl, text)


def _strip_entity_tags(text: str) -> str:
    """Convert [[entity_id|Display Name]] to plain 'Display Name'."""
    if not text or "[[" not in text:
        return text

    def _repl(match: re.Match[str]) -> str:
        inner = match.group(1).strip()
        return inner.split("|", 1)[1].strip() if "|" in inner else inner

    return _ENTITY_TAG_RE.sub(_repl, text)


async def _prepare_chapter_material(
    provider: LLMProvider,
    book_title: str,
    chapter_title: str,
    chapter_text: str,
) -> tuple[str, bool]:
    """Return (text_for_main_pass, was_chunked). Chunks long chapters via sub-pass notes."""
    limit = max(4000, provider.chunk_char_limit)
    if len(chapter_text) <= limit:
        return chapter_text, False

    chunks = _split_into_chunks(chapter_text, int(limit * 0.75))
    combined_notes: list[str] = []
    for idx, chunk in enumerate(chunks, start=1):
        prompt = (
            f"Book: {book_title}\n"
            f"Chapter: {chapter_title} (Excerpt {idx} of {len(chunks)})\n\n"
            f"EXCERPT TEXT:\n{chunk}"
        )
        notes = await provider.generate_structured(
            CHUNK_SYSTEM_PROMPT, prompt, ChunkNotesOutput
        )
        section_lines = [f"### Excerpt {idx}/{len(chunks)}"]
        if notes.events:
            section_lines.append("Events:\n" + "\n".join(f"- {e}" for e in notes.events))
        if notes.entity_mentions:
            section_lines.append(
                "Entity Moments:\n" + "\n".join(f"- {m}" for m in notes.entity_mentions)
            )
        combined_notes.append("\n".join(section_lines))

    return "\n\n".join(combined_notes), True


async def process_book(
    db: Database,
    book_id: str,
    provider: Optional[LLMProvider] = None,
    cancel_event: Optional[asyncio.Event] = None,
    on_progress: Optional[Callable[[int, int], None]] = None,
) -> None:
    """Run (or resume) the rolling zero-spoiler summarization pipeline for a book."""
    book = db.get_book(book_id)
    if not book:
        raise ValueError(f"Book not found: {book_id}")

    if provider is None:
        provider = create_provider(book["provider_name"], book["model_name"])

    chapters = db.get_story_chapters(book_id)
    total = len(chapters)
    if total == 0:
        db.update_book_status(book_id, "error", "No readable story chapters found.")
        return

    db.update_book_status(
        book_id,
        "processing",
        last_error=None,
        provider_name=provider.name,
        model_name=provider.model,
    )

    latest_done = db.get_latest_generated_story_index(book_id)

    # Check if Book 2+ has a Chapter 0 seed from a previous book in the series
    ch0_snap = db.get_chapter_snapshot(book_id, 0)
    prior_series_summary = ch0_snap["prior_series_summary"] if ch0_snap else None

    try:
        for ch in chapters:
            story_idx = int(ch["story_index"])
            if story_idx <= latest_done:
                continue

            if cancel_event and cancel_event.is_set():
                db.update_book_status(book_id, "paused", last_error=None)
                return

            prev_snap = db.get_chapter_snapshot(book_id, story_idx - 1)
            prev_beats_raw = []
            if prev_snap and prev_snap.get("story_beats_json"):
                try:
                    prev_beats_raw = json.loads(prev_snap["story_beats_json"] or "[]")
                except json.JSONDecodeError:
                    prev_beats_raw = []
            if prev_beats_raw:
                prev_story_block = json.dumps(prev_beats_raw, ensure_ascii=False)
            elif prev_snap and prev_snap.get("story_so_far"):
                prev_story_block = prev_snap["story_so_far"]
            else:
                prev_story_block = "(This is Chapter 1 — no prior events yet.)"
            existing_entities = db.get_entities_at_chapter(
                book_id, story_idx - 1, include_minor=True
            )
            existing_by_id = {e.entity_id: e for e in existing_entities}
            existing_by_name = {
                e.canonical_name.strip().lower(): e.entity_id for e in existing_entities
            }

            material, was_chunked = await _prepare_chapter_material(
                provider, book["title"], ch["title"], ch["text"]
            )
            material_label = (
                "CHAPTER CHRONOLOGICAL NOTES (condensed from long chapter)"
                if was_chunked
                else "CHAPTER TEXT"
            )

            part_line = f"Part/Section: {ch['part_title']}\n" if ch.get("part_title") else ""
            series_line = (
                f"Prior Book(s) in Series Summary:\n{prior_series_summary}\n\n"
                if prior_series_summary and story_idx == 1
                else ""
            )

            user_prompt = (
                f"Book: {book['title']} by {book['author']}\n"
                f"{part_line}"
                f"Current Chapter: #{story_idx} — {ch['title']}\n\n"
                f"{series_line}"
                f"STORY SO FAR (through Chapter {story_idx - 1}):\n{prev_story_block}\n\n"
                f"KNOWN ENTITIES REGISTRY (as of Chapter {story_idx - 1}):\n"
                f"{_format_entity_registry(existing_entities)}\n\n"
                f"{material_label}:\n{material}"
            )

            delta: ChapterDeltaOutput = await provider.generate_structured(
                SYSTEM_PROMPT, user_prompt, ChapterDeltaOutput
            )

            entity_rows: list[dict[str, Any]] = []
            event_rows: list[dict[str, Any]] = []
            seen_target_ids: set[str] = set()

            for upd in delta.entity_updates:
                canon = upd.canonical_name.strip()
                if not canon:
                    continue

                # Resolve entity_id: explicit valid ID -> exact name match -> new ID
                eid = upd.entity_id if (upd.entity_id and upd.entity_id in existing_by_id) else None
                if not eid:
                    eid = existing_by_name.get(canon.lower())
                if not eid:
                    eid = _slugify_id(canon)

                if eid in seen_target_ids:
                    continue
                seen_target_ids.add(eid)

                # Carry over previous aliases and add any merged entity names/aliases
                merged_aliases: list[str] = list(upd.aliases)
                if eid in existing_by_id:
                    prev_ent = existing_by_id[eid]
                    merged_aliases.extend(prev_ent.aliases)
                    if prev_ent.canonical_name.lower() != canon.lower():
                        merged_aliases.append(prev_ent.canonical_name)

                for old_id in upd.merged_from_ids:
                    if old_id and old_id != eid and old_id in existing_by_id:
                        old_ent = existing_by_id[old_id]
                        merged_aliases.append(old_ent.canonical_name)
                        merged_aliases.extend(old_ent.aliases)
                        # Mark the old entity as merged away strictly from this chapter onward
                        entity_rows.append(
                            {
                                "entity_id": old_id,
                                "canonical_name": old_ent.canonical_name,
                                "aliases": old_ent.aliases,
                                "category": old_ent.category,
                                "subtype": old_ent.subtype,
                                "prominence": old_ent.prominence,
                                "current_status": f"Merged into {canon}",
                                "summary_so_far": old_ent.summary_so_far,
                                "is_merged_away": True,
                                "merged_into_id": eid,
                            }
                        )

                clean_aliases = _dedupe_aliases(merged_aliases, canon)

                prev_subtype = existing_by_id[eid].subtype if eid in existing_by_id else None
                resolved_subtype = (upd.subtype.strip() if upd.subtype else "") or prev_subtype

                entity_rows.append(
                    {
                        "entity_id": eid,
                        "canonical_name": canon,
                        "aliases": clean_aliases,
                        "category": upd.category.strip() or "Lore/Concept",
                        "subtype": resolved_subtype,
                        "prominence": upd.prominence,
                        "current_status": upd.current_status.strip(),
                        "summary_so_far": upd.summary_so_far.strip(),
                        "is_merged_away": False,
                        "merged_into_id": None,
                    }
                )

                if upd.chapter_event.strip():
                    event_rows.append(
                        {
                            "entity_id": eid,
                            "event_text": upd.chapter_event.strip(),
                        }
                    )

            # Build full lookup of all active entities as of THIS chapter to resolve [[...]] tags
            merged_map: dict[str, str] = {}
            for er in entity_rows:
                if er.get("is_merged_away") and er.get("merged_into_id"):
                    merged_map[er["entity_id"]] = er["merged_into_id"]

            valid_ids: set[str] = {
                e.entity_id for e in existing_entities if e.entity_id not in merged_map
            }
            name_to_id: dict[str, str] = {}
            for e in existing_entities:
                target_eid = merged_map.get(e.entity_id, e.entity_id)
                name_to_id[e.canonical_name.strip().lower()] = target_eid
                for al in e.aliases:
                    name_to_id[al.strip().lower()] = target_eid

            for er in entity_rows:
                if not er.get("is_merged_away"):
                    eid = er["entity_id"]
                    valid_ids.add(eid)
                    name_to_id[er["canonical_name"].strip().lower()] = eid
                    for al in er.get("aliases", []):
                        name_to_id[al.strip().lower()] = eid

            resolved_recap = _resolve_entity_tags(
                delta.chapter_recap.strip(), valid_ids, name_to_id, merged_map
            )
            for er in entity_rows:
                if not er.get("is_merged_away"):
                    er["summary_so_far"] = _resolve_entity_tags(
                        er["summary_so_far"], valid_ids, name_to_id, merged_map
                    )
                    er["current_status"] = _resolve_entity_tags(
                        er["current_status"], valid_ids, name_to_id, merged_map
                    )
            for ev in event_rows:
                ev["event_text"] = _resolve_entity_tags(
                    ev["event_text"], valid_ids, name_to_id, merged_map
                )

            resolved_beats: list[dict[str, Any]] = []
            for beat in delta.story_beats:
                btxt = _resolve_entity_tags(beat.text.strip(), valid_ids, name_to_id, merged_map)
                if btxt:
                    ch_num = max(0, min(int(beat.chapter_added), story_idx))
                    resolved_beats.append(
                        {
                            "text": btxt,
                            "paragraph": max(1, int(beat.paragraph)),
                            "chapter_added": ch_num,
                        }
                    )

            plain_story_so_far = " ".join(_strip_entity_tags(b["text"]) for b in resolved_beats)

            db.save_chapter_result(
                book_id=book_id,
                story_index=story_idx,
                chapter_id=int(ch["id"]),
                chapter_title=ch["title"],
                chapter_recap=resolved_recap,
                story_so_far=plain_story_so_far,
                story_beats=resolved_beats,
                prior_series_summary=prior_series_summary,
                provider_used=provider.name,
                model_used=provider.model,
                entity_rows=entity_rows,
                event_rows=event_rows,
            )

            if on_progress:
                on_progress(story_idx, total)

        db.update_book_status(book_id, "completed", last_error=None)

    except asyncio.CancelledError:
        db.update_book_status(book_id, "paused", last_error=None)
        raise
    except Exception as exc:
        logger.exception("Generation failed for book %s", book_id)
        err_msg = f"{type(exc).__name__}: {exc}" if str(exc).strip() else f"{type(exc).__name__} (no error message)"
        db.update_book_status(book_id, "error", last_error=err_msg)


class BookGenerationManager:
    """Tracks background generation tasks per book with clean pause/resume."""

    def __init__(self, db: Database) -> None:
        self.db = db
        self._tasks: dict[str, asyncio.Task[None]] = {}
        self._cancel_events: dict[str, asyncio.Event] = {}

    def is_running(self, book_id: str) -> bool:
        task = self._tasks.get(book_id)
        return task is not None and not task.done()

    def start(
        self,
        book_id: str,
        provider_name: Optional[str] = None,
        model_name: Optional[str] = None,
    ) -> bool:
        if self.is_running(book_id):
            return False

        book = self.db.get_book(book_id)
        if not book:
            raise ValueError(f"Book not found: {book_id}")

        p_name = provider_name or book["provider_name"]
        m_name = model_name if model_name is not None else book["model_name"]
        provider = create_provider(p_name, m_name)

        cancel_event = asyncio.Event()
        self._cancel_events[book_id] = cancel_event

        async def _runner() -> None:
            try:
                await process_book(self.db, book_id, provider=provider, cancel_event=cancel_event)
            finally:
                self._tasks.pop(book_id, None)
                self._cancel_events.pop(book_id, None)

        self._tasks[book_id] = asyncio.create_task(_runner())
        return True

    def pause(self, book_id: str) -> bool:
        ev = self._cancel_events.get(book_id)
        if ev:
            ev.set()
            return True
        return False
