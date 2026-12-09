from __future__ import annotations

from typing import Literal, Optional
from pydantic import BaseModel, Field


# ---------------------------------------------------------------------------
# Parsed Ebook Models (Output of EPUB / KFX parsers)
# ---------------------------------------------------------------------------

class ParsedChapter(BaseModel):
    raw_index: int
    story_index: Optional[int] = None
    title: str
    part_title: Optional[str] = None
    source_ref: Optional[str] = None
    text: str
    word_count: int
    is_skipped: bool = False
    skip_reason: Optional[str] = None


class ParsedBook(BaseModel):
    title: str
    author: str = "Unknown Author"
    series_name: Optional[str] = None
    series_order: Optional[float] = None
    language: Optional[str] = None
    description: Optional[str] = None
    isbn: Optional[str] = None
    asin: Optional[str] = None
    source_format: Literal["epub", "kfx"]
    cover_bytes: Optional[bytes] = None
    cover_ext: Optional[str] = None
    chapters: list[ParsedChapter] = Field(default_factory=list)


# ---------------------------------------------------------------------------
# LLM Structured Output Schemas
# ---------------------------------------------------------------------------

Prominence = Literal["Major", "Secondary", "Minor"]

SEED_CATEGORIES = [
    "Character",
    "Location",
    "Group/Faction",
    "Item/Vehicle",
    "Lore/Concept",
]


class EntityUpdate(BaseModel):
    entity_id: Optional[str] = Field(
        default=None,
        description="Existing entity_id from the registry if updating an existing entity; null if introducing a new entity.",
    )
    merged_from_ids: list[str] = Field(
        default_factory=list,
        description="Existing entity_ids revealed in this chapter to be the same entity as this one.",
    )
    canonical_name: str = Field(
        description="The entity's primary name as known to the reader as of this chapter (no future spoilers).",
    )
    aliases: list[str] = Field(
        default_factory=list,
        description="Known nicknames, titles, or alternate names as of this chapter.",
    )
    category: str = Field(
        description="Broad category: Character, Location, Group/Faction, Item/Vehicle, Lore/Concept, or a fitting genre category (e.g. Species, Event, Technology).",
    )
    subtype: str = Field(
        description="Required short role or genre-specific type label shown as a subtitle, e.g. 'Chief Classicist', 'Generation Ship', 'Terraformed Planet', 'Jumping Spider', 'Nanovirus'.",
    )
    prominence: Prominence = Field(
        description="Major (central to the story), Secondary (notable/recurring), or Minor (briefly important).",
    )
    current_status: str = Field(
        description="Short status as of the end of this chapter (e.g. 'Alive, aboard the ship', 'Destroyed', 'Missing').",
    )
    summary_so_far: str = Field(
        description="Concise 1-3 sentence cumulative summary of who/what this entity is and what has happened to them up through this chapter.",
    )
    chapter_event: str = Field(
        description="Concise 1-2 sentence summary of what specifically happened with this entity in this chapter.",
    )


class StoryBeat(BaseModel):
    text: str = Field(
        description="A single cohesive sentence of the Story So Far. Tag known characters/objects inline as [[entity_id|Display Name]] (or [[Name]] if newly introduced in this chapter).",
    )
    paragraph: int = Field(
        ge=1,
        description="Paragraph number (1, 2, or 3) grouping sentences into a natural 2-3 paragraph overall summary.",
    )
    chapter_added: int = Field(
        ge=0,
        description="The story chapter number (1..current_chapter, or 0 for prior book in series) when this sentence's information was introduced.",
    )


class ChapterDeltaOutput(BaseModel):
    chapter_recap: str = Field(
        description="1-2 concise paragraphs recapping the events of this chapter alone. Tag notable characters/objects inline as [[entity_id|Display Name]] or [[Name]].",
    )
    story_beats: list[StoryBeat] = Field(
        min_length=1,
        description="Ordered list of individual sentences forming a cohesive 2-3 paragraph cumulative Story So Far through this chapter. Condense distant chapters into brief background sentences and give the most recent 1-2 chapters richer detail.",
    )
    entity_updates: list[EntityUpdate] = Field(
        default_factory=list,
        description="Only entities newly introduced, updated, aliased, promoted, or merged in this chapter.",
    )


class ChunkNotesOutput(BaseModel):
    events: list[str] = Field(
        default_factory=list,
        description="Chronological bullet points of key plot events in this chapter excerpt.",
    )
    entity_mentions: list[str] = Field(
        default_factory=list,
        description="Key character/object actions, new names/aliases, locations, and status changes in this excerpt.",
    )


# ---------------------------------------------------------------------------
# API / Read Models
# ---------------------------------------------------------------------------

class EntitySnapshotView(BaseModel):
    entity_id: str
    canonical_name: str
    aliases: list[str]
    category: str
    subtype: Optional[str] = None
    prominence: str
    current_status: str
    summary_so_far: str
    last_updated_chapter: int


class EntityEventView(BaseModel):
    book_id: str
    book_title: str
    story_index: int
    chapter_title: str
    event_text: str


class EntityDetailView(EntitySnapshotView):
    timeline: list[EntityEventView] = Field(default_factory=list)
