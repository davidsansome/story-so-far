use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const SEED_CATEGORIES: &[&str] = &[
    "Character",
    "Location",
    "Group/Faction",
    "Item/Vehicle",
    "Lore/Concept",
];

// ---------------------------------------------------------------------------
// Parsed Ebook Models (Output of EPUB / KFX parsers)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedChapter {
    pub raw_index: i64,
    pub story_index: Option<i64>,
    pub title: String,
    pub part_title: Option<String>,
    pub source_ref: Option<String>,
    pub text: String,
    pub word_count: i64,
    pub is_skipped: bool,
    pub skip_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedBook {
    pub title: String,
    pub author: String,
    pub series_name: Option<String>,
    pub series_order: Option<f64>,
    pub language: Option<String>,
    pub description: Option<String>,
    pub isbn: Option<String>,
    pub asin: Option<String>,
    pub source_format: String, // "epub" | "kfx"
    #[serde(skip)]
    pub cover_bytes: Option<Vec<u8>>,
    pub cover_ext: Option<String>,
    pub chapters: Vec<ParsedChapter>,
}

// ---------------------------------------------------------------------------
// LLM Structured Output Schemas
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub enum Prominence {
    Major,
    Secondary,
    Minor,
}

impl Prominence {
    pub fn as_str(&self) -> &'static str {
        match self {
            Prominence::Major => "Major",
            Prominence::Secondary => "Secondary",
            Prominence::Minor => "Minor",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EntityUpdate {
    /// Existing entity_id from the registry if updating an existing entity; null if introducing a new entity.
    #[serde(default)]
    pub entity_id: Option<String>,
    /// Existing entity_ids revealed in this chapter to be the same entity as this one.
    #[serde(default)]
    pub merged_from_ids: Vec<String>,
    /// The entity's primary name as known to the reader as of this chapter (no future spoilers).
    pub canonical_name: String,
    /// Known nicknames, titles, or alternate names as of this chapter.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Broad category: Character, Location, Group/Faction, Item/Vehicle, Lore/Concept, or a fitting genre category.
    pub category: String,
    /// Required short role or genre-specific type label shown as a subtitle.
    pub subtype: String,
    /// Major (central to the story), Secondary (notable/recurring), or Minor (briefly important).
    pub prominence: Prominence,
    /// Short status as of the end of this chapter.
    pub current_status: String,
    /// Concise 1-3 sentence CUMULATIVE summary of who/what this entity is and their key actions/history across all chapters through this one. When updating an existing entity, preserve key earlier facts from its prior `summary` in the registry and integrate new developments rather than replacing it with just a current status.
    pub summary_so_far: String,
    /// Concise 1-2 sentence summary of what specifically happened with this entity in this chapter.
    pub chapter_event: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StoryBeat {
    /// A single cohesive sentence of the Story So Far. Tag known characters/objects inline as [[entity_id|Display Name]] (or [[Name]] if newly introduced in this chapter).
    pub text: String,
    /// Paragraph number (1, 2, or 3) grouping sentences into a natural 2-3 paragraph overall summary.
    pub paragraph: i64,
    /// The story chapter number (1..current_chapter, or 0 for prior book in series) when this sentence's information was introduced.
    pub chapter_added: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ChapterDeltaOutput {
    /// 1-2 concise paragraphs recapping the events of this chapter alone. Tag notable characters/objects inline as [[entity_id|Display Name]] or [[Name]].
    pub chapter_recap: String,
    /// Ordered list of individual sentences forming a cohesive 2-3 paragraph cumulative Story So Far through this chapter.
    pub story_beats: Vec<StoryBeat>,
    /// Only entities newly introduced, updated, aliased, promoted, or merged in this chapter.
    #[serde(default)]
    pub entity_updates: Vec<EntityUpdate>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ChunkNotesOutput {
    /// Chronological bullet points of key plot events in this chapter excerpt.
    #[serde(default)]
    pub events: Vec<String>,
    /// Key character/object actions, new names/aliases, locations, and status changes in this excerpt.
    #[serde(default)]
    pub entity_mentions: Vec<String>,
}

// ---------------------------------------------------------------------------
// API / Read Models
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookRow {
    pub id: String,
    pub title: String,
    pub author: String,
    pub series_id: Option<String>,
    pub series_name: Option<String>,
    pub series_order: Option<f64>,
    pub previous_book_id: Option<String>,
    pub source_format: String,
    pub source_filename: String,
    pub partial_md5: Option<String>,
    pub asin: Option<String>,
    pub isbn: Option<String>,
    pub cover_path: Option<String>,
    pub current_chapter_completed: i64,
    pub provider_name: String,
    pub model_name: String,
    pub status: String,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub total_story_chapters: i64,
    pub skipped_chapters: i64,
    pub generated_chapters: i64,
    #[serde(default)]
    pub is_running: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChapterMetaRow {
    pub id: i64,
    pub raw_index: i64,
    pub story_index: Option<i64>,
    pub title: String,
    pub part_title: Option<String>,
    pub source_ref: Option<String>,
    pub word_count: i64,
    pub is_skipped: bool,
    pub skip_reason: Option<String>,
    pub is_generated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoryChapterRow {
    pub id: i64,
    pub book_id: String,
    pub raw_index: i64,
    pub story_index: i64,
    pub title: String,
    pub part_title: Option<String>,
    pub source_ref: Option<String>,
    pub text: String,
    pub word_count: i64,
    pub is_skipped: bool,
    pub skip_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChapterSnapshotRow {
    pub id: i64,
    pub book_id: String,
    pub story_index: i64,
    pub chapter_id: Option<i64>,
    pub chapter_recap: String,
    pub story_so_far: String,
    pub story_beats_json: String,
    pub prior_series_summary: Option<String>,
    pub provider_used: Option<String>,
    pub model_used: Option<String>,
    pub created_at: String,
    pub chapter_title: Option<String>,
    pub part_title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChapterRecapView {
    pub story_index: i64,
    pub chapter_title: String,
    pub part_title: Option<String>,
    pub source_ref: Option<String>,
    pub chapter_recap: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntitySnapshotInput {
    pub entity_id: String,
    pub canonical_name: String,
    pub aliases: Vec<String>,
    pub category: String,
    pub subtype: Option<String>,
    pub prominence: String,
    pub current_status: String,
    pub summary_so_far: String,
    pub is_merged_away: bool,
    pub merged_into_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntityEventInput {
    pub entity_id: String,
    pub event_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntitySnapshotView {
    pub entity_id: String,
    pub canonical_name: String,
    pub aliases: Vec<String>,
    pub category: String,
    pub subtype: Option<String>,
    pub prominence: String,
    pub current_status: String,
    pub summary_so_far: String,
    pub last_updated_chapter: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntityEventView {
    pub book_id: String,
    pub book_title: String,
    pub story_index: i64,
    pub chapter_title: String,
    pub part_title: Option<String>,
    pub event_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntityDetailView {
    pub entity_id: String,
    pub canonical_name: String,
    pub aliases: Vec<String>,
    pub category: String,
    pub subtype: Option<String>,
    pub prominence: String,
    pub current_status: String,
    pub summary_so_far: String,
    pub last_updated_chapter: i64,
    pub timeline: Vec<EntityEventView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookMatchResult {
    pub r#match: Option<BookRow>,
    pub confidence: Option<String>,
    pub candidates: Vec<BookRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderInfo {
    pub id: String,
    pub label: String,
    pub available: bool,
    pub reason: Option<String>,
    pub models: Vec<ModelInfo>,
    pub default_model: String,
}
