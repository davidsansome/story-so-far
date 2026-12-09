export interface ModelInfo {
  id: string;
  label: string;
}

export interface ProviderInfo {
  id: string;
  label: string;
  available: boolean;
  reason: string | null;
  models: ModelInfo[];
  default_model: string;
}

export interface Book {
  id: string;
  title: string;
  author: string;
  series_id: string | null;
  series_name: string | null;
  series_order: number | null;
  previous_book_id: string | null;
  source_format: string;
  source_filename: string;
  cover_path: string | null;
  current_chapter_completed: number;
  provider_name: string;
  model_name: string;
  status: string;
  last_error: string | null;
  created_at: string;
  updated_at: string;
  total_story_chapters: number;
  skipped_chapters: number;
  generated_chapters: number;
  is_running: boolean;
}

export interface ChapterMeta {
  id: number;
  raw_index: number;
  story_index: number | null;
  title: string;
  part_title: string | null;
  source_ref: string | null;
  word_count: number;
  is_skipped: boolean;
  skip_reason: string | null;
  is_generated: boolean;
}

export interface StoryBeat {
  text: string;
  paragraph: number;
  chapter_added: number;
}

export interface ChapterRecap {
  story_index: number;
  chapter_title: string;
  part_title: string | null;
  source_ref: string | null;
  chapter_recap: string;
}

export interface BookSummaryResponse {
  requested_up_to: number;
  effective_up_to: number;
  latest_generated: number;
  story_so_far: string;
  story_beats: StoryBeat[];
  prior_series_summary: string | null;
  chapter_recaps: ChapterRecap[];
}

export interface EntitySnapshot {
  entity_id: string;
  canonical_name: string;
  aliases: string[];
  category: string;
  subtype: string | null;
  prominence: string;
  current_status: string;
  summary_so_far: string;
  last_updated_chapter: number;
}

export interface EntityEvent {
  book_id: string;
  book_title: string;
  story_index: number;
  chapter_title: string;
  part_title: string | null;
  event_text: string;
}

export interface EntityDetail extends EntitySnapshot {
  timeline: EntityEvent[];
}

export interface EntitiesResponse {
  effective_up_to: number;
  categories: string[];
  minor_count: number;
  entities: EntitySnapshot[];
}

export interface ServerInfo {
  version: string;
  host: string;
  port: number;
  lan_urls: string[];
  data_dir: string;
  sync_token_enabled: boolean;
}

export interface AppSettings {
  data_dir: string;
  server_host: string;
  server_port: number;
  ollama_base_url: string;
  default_ollama_model: string;
  claude_cli_path: string;
  agy_cli_path: string;
  default_claude_model: string;
  default_agy_model: string;
  default_chunk_char_limit: number;
  api_token: string;
  close_to_tray: boolean;
}

export interface GenerationProgress {
  book_id: string;
  status: string;
  chapter_index: number;
  total_chapters: number;
  chapter_title: string;
  provider: string;
  model: string;
  phase: string;
  milestone: string;
  chunk_current: number | null;
  chunk_total: number | null;
  attempt: number;
  tokens_received: number;
  chars_received: number;
  tokens_per_sec: number;
  elapsed_ms: number;
  last_error: string | null;
}
