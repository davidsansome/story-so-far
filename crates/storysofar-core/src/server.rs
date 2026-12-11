use crate::config::AppConfig;
use crate::db::Database;
use crate::exporter::{export_sidecar_json, export_sidecar_sqlite};
use crate::models::{BookRow, ParsedBook, ProviderInfo, StoryBeat, APP_VERSION};
use crate::parsers::hashing::koreader_partial_md5;
use crate::parsers::{parse_ebook, ParseError};
use crate::pipeline::BookGenerationManager;
use crate::providers::detect_providers;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::stream::Stream;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

const PROVIDERS_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<RwLock<AppConfig>>,
    pub db: Database,
    pub manager: BookGenerationManager,
    providers_cache: Arc<tokio::sync::Mutex<Option<(Instant, Vec<ProviderInfo>)>>>,
}

impl AppState {
    pub fn new(config: AppConfig) -> anyhow::Result<Self> {
        config.ensure_dirs()?;
        let db = Database::new(config.db_path())?;
        let manager = BookGenerationManager::new(db.clone());
        Ok(Self {
            config: Arc::new(RwLock::new(config)),
            db,
            manager,
            providers_cache: Arc::new(tokio::sync::Mutex::new(None)),
        })
    }

    pub fn config_snapshot(&self) -> AppConfig {
        self.config.read().unwrap().clone()
    }

    pub async fn get_or_detect_providers(&self) -> Vec<ProviderInfo> {
        let mut cache = self.providers_cache.lock().await;
        if let Some((cached_at, ref providers)) = *cache {
            if cached_at.elapsed() < PROVIDERS_CACHE_TTL {
                return providers.clone();
            }
        }
        let cfg = self.config_snapshot();
        let providers = detect_providers(&cfg).await;
        *cache = Some((Instant::now(), providers.clone()));
        providers
    }

    pub async fn invalidate_providers_cache(&self) {
        let mut cache = self.providers_cache.lock().await;
        *cache = None;
    }
}

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    detail: String,
}

impl ApiError {
    fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
        }
    }
    fn bad_request(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, msg)
    }
    fn not_found(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, msg)
    }
    fn unauthorized(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, msg)
    }
    fn internal(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, msg)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "detail": self.detail }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        Self::internal(err.to_string())
    }
}

fn verify_sync_token(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    let expected = state.config_snapshot().api_token.trim().to_string();
    if expected.is_empty() {
        return Ok(());
    }
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if auth != format!("Bearer {expected}") {
        return Err(ApiError::unauthorized(
            "Invalid or missing StorySoFar API token.",
        ));
    }
    Ok(())
}

fn compute_book_etag(book: &BookRow) -> String {
    format!(
        "\"{}-{}-{}\"",
        book.id, book.generated_chapters, book.updated_at
    )
}

fn safe_slug(title: &str, fallback: &str) -> String {
    static SLUG_RE: OnceLock<Regex> = OnceLock::new();
    let re = SLUG_RE.get_or_init(|| Regex::new(r"[^a-zA-Z0-9_-]+").unwrap());
    let slug: String = re
        .replace_all(title, "_")
        .trim_matches('_')
        .chars()
        .take(50)
        .collect();
    if slug.is_empty() {
        fallback.to_string()
    } else {
        slug
    }
}

fn safe_upload_filename(filename: &str) -> String {
    static FNAME_RE: OnceLock<Regex> = OnceLock::new();
    let re = FNAME_RE.get_or_init(|| Regex::new(r"[^a-zA-Z0-9._-]").unwrap());
    let clean = re.replace_all(filename, "_");
    format!("{}_{}", &Uuid::new_v4().simple().to_string()[..8], clean)
}

pub fn get_lan_urls(port: u16) -> Vec<String> {
    let mut urls = Vec::new();
    if let Ok(ip) = local_ip_address::local_ip() {
        if !ip.is_loopback() {
            urls.push(format!("http://{ip}:{port}"));
        }
    }
    if urls.is_empty() {
        urls.push(format!("http://localhost:{port}"));
    }
    urls
}

pub fn build_router(state: AppState, static_dir: Option<PathBuf>) -> Router {
    let covers_dir = state.config_snapshot().covers_dir();

    let api = Router::new()
        // System & Settings
        .route("/api/server-info", get(get_server_info))
        .route("/api/settings", get(get_settings).put(update_settings))
        // Providers
        .route("/api/providers", get(get_providers))
        // Books
        .route("/api/books", get(list_books))
        .route("/api/books/upload", post(upload_book))
        .route("/api/books/import-path", post(import_book_from_path))
        .route("/api/books/{book_id}", get(get_book).delete(delete_book))
        .route("/api/books/{book_id}/generate", post(start_generation))
        .route("/api/books/{book_id}/pause", post(pause_generation))
        .route("/api/books/{book_id}/events", get(book_progress_events))
        .route("/api/books/{book_id}/progress", put(set_progress))
        .route("/api/books/{book_id}/summary", get(get_summary))
        .route("/api/books/{book_id}/entities", get(list_entities))
        .route(
            "/api/books/{book_id}/entities/{entity_id}",
            get(get_entity_detail),
        )
        .route("/api/books/{book_id}/export", get(export_book))
        // KOReader Auto-Sync API
        .route("/api/sync/ping", get(sync_ping))
        .route("/api/sync/books", get(sync_list_books))
        .route("/api/sync/match", post(sync_match))
        .route("/api/sync/upload", post(sync_upload_book))
        .route("/api/sync/books/{book_id}/status", get(sync_book_status))
        .route(
            "/api/sync/books/{book_id}/sidecar",
            get(sync_download_sidecar),
        )
        .nest_service("/covers", ServeDir::new(covers_dir))
        .layer(DefaultBodyLimit::max(256 * 1024 * 1024)) // 256 MB max ebook upload
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        )
        .with_state(state);

    if let Some(dir) = static_dir {
        if dir.is_dir() {
            let index = dir.join("index.html");
            return api.fallback_service(ServeDir::new(dir).fallback(ServeFile::new(index)));
        }
    }

    api
}

// ---------------------------------------------------------------------------
// System & Settings Handlers
// ---------------------------------------------------------------------------

async fn get_server_info(State(state): State<AppState>) -> Json<Value> {
    let cfg = state.config_snapshot();
    let lan_urls = get_lan_urls(cfg.server_port);
    Json(json!({
        "version": APP_VERSION,
        "host": cfg.server_host,
        "port": cfg.server_port,
        "lan_urls": lan_urls,
        "data_dir": cfg.data_dir.to_string_lossy(),
        "sync_token_enabled": !cfg.api_token.trim().is_empty(),
    }))
}

async fn get_settings(State(state): State<AppState>) -> Json<AppConfig> {
    Json(state.config_snapshot())
}

#[derive(Debug, Deserialize)]
struct SettingsPatch {
    data_dir: Option<String>,
    server_host: Option<String>,
    server_port: Option<u16>,
    ollama_base_url: Option<String>,
    default_ollama_model: Option<String>,
    claude_cli_path: Option<String>,
    agy_cli_path: Option<String>,
    api_token: Option<String>,
    close_to_tray: Option<bool>,
}

async fn update_settings(
    State(state): State<AppState>,
    Json(patch): Json<SettingsPatch>,
) -> Result<Json<Value>, ApiError> {
    let mut restart_required = false;
    let updated = {
        let mut cfg = state.config.write().unwrap();
        if let Some(v) = patch.data_dir {
            let p = PathBuf::from(v.trim());
            if !v.trim().is_empty() && p != cfg.data_dir {
                cfg.data_dir = p;
                restart_required = true;
            }
        }
        if let Some(v) = patch.server_host {
            if !v.trim().is_empty() && v.trim() != cfg.server_host {
                cfg.server_host = v.trim().to_string();
                restart_required = true;
            }
        }
        if let Some(v) = patch.server_port {
            if v > 0 && v != cfg.server_port {
                cfg.server_port = v;
                restart_required = true;
            }
        }
        if let Some(v) = patch.ollama_base_url {
            if !v.trim().is_empty() {
                cfg.ollama_base_url = v.trim().to_string();
            }
        }
        if let Some(v) = patch.default_ollama_model {
            cfg.default_ollama_model = v.trim().to_string();
        }
        if let Some(v) = patch.claude_cli_path {
            if !v.trim().is_empty() {
                cfg.claude_cli_path = v.trim().to_string();
            }
        }
        if let Some(v) = patch.agy_cli_path {
            if !v.trim().is_empty() {
                cfg.agy_cli_path = v.trim().to_string();
            }
        }
        if let Some(v) = patch.api_token {
            cfg.api_token = v.trim().to_string();
        }
        if let Some(v) = patch.close_to_tray {
            cfg.close_to_tray = v;
        }
        cfg.save()?;
        cfg.clone()
    };

    state.invalidate_providers_cache().await;

    Ok(Json(json!({
        "settings": updated,
        "restart_required": restart_required,
    })))
}

// ---------------------------------------------------------------------------
// Providers & Books Handlers
// ---------------------------------------------------------------------------

async fn get_providers(State(state): State<AppState>) -> Json<Value> {
    let providers = state.get_or_detect_providers().await;
    Json(json!({ "providers": providers }))
}

async fn list_books(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let mut books = state.db.list_books()?;
    for b in &mut books {
        b.is_running = state.manager.is_running(&b.id);
    }
    Ok(Json(json!({ "books": books })))
}

fn parse_uploaded_ebook(
    dest: &std::path::Path,
    original_filename: &str,
) -> Result<ParsedBook, ApiError> {
    match parse_ebook(dest, Some(original_filename)) {
        Ok(p) => Ok(p),
        Err(ParseError::KfxDrm(msg)) => {
            let _ = std::fs::remove_file(dest);
            Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg))
        }
        Err(err) => {
            let _ = std::fs::remove_file(dest);
            Err(ApiError::bad_request(err.to_string()))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn ingest_parsed_book(
    state: &AppState,
    parsed: &ParsedBook,
    original_filename: &str,
    file_hash: Option<&str>,
    provider_name: &str,
    model_name: &str,
    previous_book_id: Option<&str>,
    series_name: Option<&str>,
    auto_start: bool,
) -> Result<BookRow, ApiError> {
    let cfg = state.config_snapshot();
    let mut cover_rel: Option<String> = None;
    if let Some(ref bytes) = parsed.cover_bytes {
        let ext = parsed.cover_ext.as_deref().unwrap_or(".jpg");
        let cover_fname = format!("{}{}", &Uuid::new_v4().simple().to_string()[..10], ext);
        let cover_path = cfg.covers_dir().join(&cover_fname);
        if std::fs::write(&cover_path, bytes).is_ok() {
            cover_rel = Some(format!("/covers/{cover_fname}"));
        }
    }

    let prev_id = previous_book_id
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(pid) = prev_id {
        if state.db.get_book(pid)?.is_none() {
            return Err(ApiError::not_found("Selected previous book was not found."));
        }
    }

    let ser_override = series_name.map(str::trim).filter(|s| !s.is_empty());

    let book_id = state.db.create_book(
        parsed,
        original_filename,
        provider_name,
        model_name,
        cover_rel.as_deref(),
        prev_id,
        ser_override,
        file_hash,
    )?;

    if auto_start {
        let _ = state
            .manager
            .start(&cfg, &book_id, Some(provider_name), Some(model_name));
    }

    let mut book = state
        .db
        .get_book(&book_id)?
        .ok_or_else(|| ApiError::internal("Failed to load newly created book"))?;
    book.is_running = state.manager.is_running(&book_id);
    Ok(book)
}

#[allow(clippy::too_many_arguments)]
fn ingest_ebook_file(
    state: &AppState,
    dest: &std::path::Path,
    original_filename: &str,
    provider_name: &str,
    model_name: &str,
    previous_book_id: Option<&str>,
    series_name: Option<&str>,
    auto_start: bool,
) -> Result<BookRow, ApiError> {
    let file_hash = koreader_partial_md5(dest).ok();
    let parsed = parse_uploaded_ebook(dest, original_filename)?;
    ingest_parsed_book(
        state,
        &parsed,
        original_filename,
        file_hash.as_deref(),
        provider_name,
        model_name,
        previous_book_id,
        series_name,
        auto_start,
    )
}

async fn resolve_default_provider(state: &AppState) -> (String, String) {
    let cfg = state.config_snapshot();
    let providers = detect_providers(&cfg).await;
    if let Ok(existing_books) = state.db.list_books() {
        if let Some(latest) = existing_books.first() {
            let prev_provider = latest.provider_name.trim();
            if !prev_provider.is_empty() {
                if let Some(avail) = providers
                    .iter()
                    .find(|p| p.available && p.id == prev_provider)
                {
                    let prev_model = latest.model_name.trim();
                    let model = if !prev_model.is_empty() {
                        prev_model.to_string()
                    } else {
                        avail.default_model.clone()
                    };
                    return (prev_provider.to_string(), model);
                }
            }
        }
    }
    if let Some(p) = providers.iter().find(|p| p.available) {
        return (p.id.clone(), p.default_model.clone());
    }
    ("ollama".to_string(), cfg.default_ollama_model)
}

async fn upload_book(
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<Json<Value>, ApiError> {
    let mut filename: Option<String> = None;
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut provider_name = "ollama".to_string();
    let mut model_name = String::new();
    let mut previous_book_id: Option<String> = None;
    let mut series_name: Option<String> = None;
    let mut auto_start = true;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("Invalid multipart payload: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                filename = field.file_name().map(str::to_string);
                let data = field
                    .bytes()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("Failed reading upload: {e}")))?;
                file_bytes = Some(data.to_vec());
            }
            "provider_name" => {
                if let Ok(v) = field.text().await {
                    if !v.trim().is_empty() {
                        provider_name = v.trim().to_string();
                    }
                }
            }
            "model_name" => {
                if let Ok(v) = field.text().await {
                    model_name = v.trim().to_string();
                }
            }
            "previous_book_id" => {
                if let Ok(v) = field.text().await {
                    if !v.trim().is_empty() {
                        previous_book_id = Some(v.trim().to_string());
                    }
                }
            }
            "series_name" => {
                if let Ok(v) = field.text().await {
                    if !v.trim().is_empty() {
                        series_name = Some(v.trim().to_string());
                    }
                }
            }
            "auto_start" => {
                if let Ok(v) = field.text().await {
                    auto_start = !matches!(v.trim().to_lowercase().as_str(), "false" | "0" | "no");
                }
            }
            _ => {}
        }
    }

    let bytes = file_bytes.ok_or_else(|| ApiError::bad_request("Missing 'file' field."))?;
    let original_filename = filename.unwrap_or_else(|| "upload.epub".to_string());
    let lower = original_filename.to_lowercase();
    if !(lower.ends_with(".epub") || lower.ends_with(".kfx") || lower.ends_with(".kfx-zip")) {
        return Err(ApiError::bad_request(
            "Unsupported file type. Please upload an .epub, .kfx, or .kfx-zip file.",
        ));
    }

    let cfg = state.config_snapshot();
    cfg.ensure_dirs().map_err(|e| ApiError::internal(e.to_string()))?;
    let dest = cfg.uploads_dir().join(safe_upload_filename(&original_filename));
    std::fs::write(&dest, &bytes).map_err(|e| ApiError::internal(e.to_string()))?;

    let book = ingest_ebook_file(
        &state,
        &dest,
        &original_filename,
        &provider_name,
        &model_name,
        previous_book_id.as_deref(),
        series_name.as_deref(),
        auto_start,
    )?;

    Ok(Json(json!({ "book": book })))
}

#[derive(Debug, Deserialize)]
struct ImportPathRequest {
    file_path: String,
    #[serde(default = "default_provider")]
    provider_name: String,
    #[serde(default)]
    model_name: String,
    previous_book_id: Option<String>,
    series_name: Option<String>,
    #[serde(default = "default_true")]
    auto_start: bool,
}

fn default_provider() -> String {
    "ollama".to_string()
}
fn default_true() -> bool {
    true
}

/// Native desktop import directly from a local file path (used by Tauri file dialog / drag-drop).
async fn import_book_from_path(
    State(state): State<AppState>,
    Json(req): Json<ImportPathRequest>,
) -> Result<Json<Value>, ApiError> {
    let src = PathBuf::from(req.file_path.trim());
    if !src.is_file() {
        return Err(ApiError::bad_request("Selected file does not exist."));
    }
    let original_filename = src
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("upload.epub")
        .to_string();
    let lower = original_filename.to_lowercase();
    if !(lower.ends_with(".epub") || lower.ends_with(".kfx") || lower.ends_with(".kfx-zip")) {
        return Err(ApiError::bad_request(
            "Unsupported file type. Please select an .epub, .kfx, or .kfx-zip file.",
        ));
    }

    let cfg = state.config_snapshot();
    cfg.ensure_dirs().map_err(|e| ApiError::internal(e.to_string()))?;
    let dest = cfg.uploads_dir().join(safe_upload_filename(&original_filename));
    std::fs::copy(&src, &dest).map_err(|e| ApiError::internal(e.to_string()))?;

    let book = ingest_ebook_file(
        &state,
        &dest,
        &original_filename,
        &req.provider_name,
        &req.model_name,
        req.previous_book_id.as_deref(),
        req.series_name.as_deref(),
        req.auto_start,
    )?;

    Ok(Json(json!({ "book": book })))
}

async fn get_book(
    State(state): State<AppState>,
    Path(book_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let mut book = state
        .db
        .get_book(&book_id)?
        .ok_or_else(|| ApiError::not_found("Book not found"))?;
    book.is_running = state.manager.is_running(&book_id);
    let chapters = state.db.get_all_chapters_meta(&book_id)?;
    Ok(Json(json!({ "book": book, "chapters": chapters })))
}

async fn delete_book(
    State(state): State<AppState>,
    Path(book_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if state.db.get_book(&book_id)?.is_none() {
        return Err(ApiError::not_found("Book not found"));
    }
    state.manager.pause(&book_id).await;
    state.db.delete_book(&book_id)?;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Debug, Deserialize)]
struct GenerateRequest {
    provider_name: Option<String>,
    model_name: Option<String>,
}

async fn start_generation(
    State(state): State<AppState>,
    Path(book_id): Path<String>,
    Json(req): Json<GenerateRequest>,
) -> Result<Json<Value>, ApiError> {
    if state.db.get_book(&book_id)?.is_none() {
        return Err(ApiError::not_found("Book not found"));
    }
    let cfg = state.config_snapshot();
    let started = state.manager.start(
        &cfg,
        &book_id,
        req.provider_name.as_deref(),
        req.model_name.as_deref(),
    )?;
    Ok(Json(json!({
        "started": started,
        "is_running": state.manager.is_running(&book_id),
    })))
}

async fn pause_generation(
    State(state): State<AppState>,
    Path(book_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if state.db.get_book(&book_id)?.is_none() {
        return Err(ApiError::not_found("Book not found"));
    }
    let paused = state.manager.pause(&book_id).await;
    Ok(Json(json!({ "pause_requested": paused })))
}

async fn book_progress_events(
    State(state): State<AppState>,
    Path(book_id): Path<String>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let hub = state.manager.progress_hub();
    let (initial, rx) = hub.subscribe(&book_id);

    let stream = futures_util::stream::unfold(
        (initial, rx),
        |(mut initial_opt, mut rx)| async move {
            if let Some(first) = initial_opt.take() {
                if let Ok(data) = serde_json::to_string(&first) {
                    return Some((Ok(Event::default().data(data)), (None, rx)));
                }
            }
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if let Ok(data) = serde_json::to_string(&ev) {
                            return Some((Ok(Event::default().data(data)), (None, rx)));
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    );

    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(10))
            .text("keep-alive"),
    )
}

#[derive(Debug, Deserialize)]
struct ProgressRequest {
    completed_chapter: i64,
}

async fn set_progress(
    State(state): State<AppState>,
    Path(book_id): Path<String>,
    Json(req): Json<ProgressRequest>,
) -> Result<Json<Value>, ApiError> {
    if state.db.get_book(&book_id)?.is_none() {
        return Err(ApiError::not_found("Book not found"));
    }
    let clamped = req.completed_chapter.max(0);
    state.db.update_reading_progress(&book_id, clamped)?;
    Ok(Json(json!({ "completed_chapter": clamped })))
}

#[derive(Debug, Deserialize)]
struct UpToQuery {
    up_to: Option<i64>,
}

async fn get_summary(
    State(state): State<AppState>,
    Path(book_id): Path<String>,
    Query(q): Query<UpToQuery>,
) -> Result<Json<Value>, ApiError> {
    let book = state
        .db
        .get_book(&book_id)?
        .ok_or_else(|| ApiError::not_found("Book not found"))?;
    let target = q.up_to.unwrap_or(book.current_chapter_completed).max(0);
    let latest_gen = state.db.get_latest_generated_story_index(&book_id)?;
    let effective = target.min(latest_gen);

    let snap = state.db.get_chapter_snapshot(&book_id, effective)?;
    let recaps = if effective > 0 {
        state.db.get_chapter_recaps_up_to(&book_id, effective)?
    } else {
        vec![]
    };
    let story_beats: Vec<StoryBeat> = snap
        .as_ref()
        .and_then(|s| serde_json::from_str(&s.story_beats_json).ok())
        .unwrap_or_default();

    Ok(Json(json!({
        "requested_up_to": target,
        "effective_up_to": effective,
        "latest_generated": latest_gen,
        "story_so_far": snap.as_ref().map(|s| s.story_so_far.as_str()).unwrap_or(""),
        "story_beats": story_beats,
        "prior_series_summary": snap.as_ref().and_then(|s| s.prior_series_summary.as_deref()),
        "chapter_recaps": recaps,
    })))
}

#[derive(Debug, Deserialize)]
struct EntitiesQuery {
    up_to: Option<i64>,
    #[serde(default)]
    include_minor: bool,
    category: Option<String>,
    q: Option<String>,
}

async fn list_entities(
    State(state): State<AppState>,
    Path(book_id): Path<String>,
    Query(query): Query<EntitiesQuery>,
) -> Result<Json<Value>, ApiError> {
    let book = state
        .db
        .get_book(&book_id)?
        .ok_or_else(|| ApiError::not_found("Book not found"))?;
    let target = query.up_to.unwrap_or(book.current_chapter_completed).max(0);
    let latest_gen = state.db.get_latest_generated_story_index(&book_id)?;
    let effective = target.min(latest_gen);

    let all_at_point = state
        .db
        .get_entities_at_chapter(&book_id, effective, true, None, None)?;
    let categories: Vec<String> = all_at_point
        .iter()
        .map(|e| e.category.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let minor_count = all_at_point
        .iter()
        .filter(|e| e.prominence == "Minor")
        .count();

    let filtered = state.db.get_entities_at_chapter(
        &book_id,
        effective,
        query.include_minor,
        query.category.as_deref(),
        query.q.as_deref(),
    )?;

    Ok(Json(json!({
        "effective_up_to": effective,
        "categories": categories,
        "minor_count": minor_count,
        "entities": filtered,
    })))
}

async fn get_entity_detail(
    State(state): State<AppState>,
    Path((book_id, entity_id)): Path<(String, String)>,
    Query(q): Query<UpToQuery>,
) -> Result<Json<Value>, ApiError> {
    let book = state
        .db
        .get_book(&book_id)?
        .ok_or_else(|| ApiError::not_found("Book not found"))?;
    let target = q.up_to.unwrap_or(book.current_chapter_completed).max(0);
    let latest_gen = state.db.get_latest_generated_story_index(&book_id)?;
    let effective = target.min(latest_gen);

    let detail = state
        .db
        .get_entity_detail_at_chapter(&book_id, &entity_id, effective)?
        .ok_or_else(|| {
            ApiError::not_found("Entity not found or not yet introduced by this chapter.")
        })?;
    Ok(Json(json!({ "entity": detail })))
}

#[derive(Debug, Deserialize)]
struct ExportQuery {
    #[serde(default = "default_json_fmt")]
    format: String,
}
fn default_json_fmt() -> String {
    "json".to_string()
}

fn build_file_download_response(
    path: &std::path::Path,
    content_type: &str,
    etag: Option<&str>,
) -> Result<Response, ApiError> {
    let bytes = std::fs::read(path).map_err(|e| ApiError::internal(e.to_string()))?;
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("export");
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{fname}\""),
        );
    if let Some(tag) = etag {
        builder = builder.header(header::ETAG, tag);
    }
    builder
        .body(Body::from(bytes))
        .map_err(|e| ApiError::internal(e.to_string()))
}

async fn export_book(
    State(state): State<AppState>,
    Path(book_id): Path<String>,
    Query(q): Query<ExportQuery>,
) -> Result<Response, ApiError> {
    let book = state
        .db
        .get_book(&book_id)?
        .ok_or_else(|| ApiError::not_found("Book not found"))?;
    let cfg = state.config_snapshot();
    let slug = safe_slug(&book.title, &book_id);

    match q.format.as_str() {
        "sqlite" => {
            let out = cfg.exports_dir().join(format!("{slug}.storysofar.sqlite"));
            export_sidecar_sqlite(&state.db, &book_id, &out)?;
            build_file_download_response(&out, "application/x-sqlite3", None)
        }
        "json" => {
            let out = cfg.exports_dir().join(format!("{slug}.storysofar.json"));
            export_sidecar_json(&state.db, &book_id, &out)?;
            build_file_download_response(&out, "application/json", None)
        }
        _ => Err(ApiError::bad_request("format must be 'json' or 'sqlite'")),
    }
}

// ---------------------------------------------------------------------------
// KOReader Auto-Sync API (/api/sync/*)
// ---------------------------------------------------------------------------

async fn sync_ping(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    verify_sync_token(&state, &headers)?;
    Ok(Json(json!({
        "ok": true,
        "service": "storysofar",
        "version": APP_VERSION,
    })))
}

async fn sync_list_books(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    verify_sync_token(&state, &headers)?;
    let books = state.db.list_books()?;
    let items: Vec<Value> = books
        .iter()
        .map(|b| {
            json!({
                "id": b.id,
                "title": b.title,
                "author": b.author,
                "series_name": b.series_name,
                "series_order": b.series_order,
                "generated_chapters": b.generated_chapters,
                "total_story_chapters": b.total_story_chapters,
                "updated_at": b.updated_at,
                "etag": compute_book_etag(b),
            })
        })
        .collect();
    Ok(Json(json!({ "books": items })))
}

#[derive(Debug, Deserialize)]
struct SyncMatchRequest {
    partial_md5: Option<String>,
    title: Option<String>,
    author: Option<String>,
    asin: Option<String>,
    isbn: Option<String>,
    filename: Option<String>,
}

fn slim_sync_book(b: &BookRow, is_running: Option<bool>) -> Value {
    let mut obj = json!({
        "id": b.id,
        "title": b.title,
        "author": b.author,
        "generated_chapters": b.generated_chapters,
        "total_story_chapters": b.total_story_chapters,
        "status": b.status,
        "updated_at": b.updated_at,
        "etag": compute_book_etag(b),
    });
    if let Some(running) = is_running {
        if let Some(map) = obj.as_object_mut() {
            map.insert("is_running".to_string(), Value::Bool(running));
        }
    }
    obj
}

async fn sync_match(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SyncMatchRequest>,
) -> Result<Json<Value>, ApiError> {
    verify_sync_token(&state, &headers)?;
    let res = state.db.match_book(
        req.partial_md5.as_deref(),
        req.title.as_deref(),
        req.author.as_deref(),
        req.asin.as_deref(),
        req.isbn.as_deref(),
        req.filename.as_deref(),
    )?;

    Ok(Json(json!({
        "match": res.r#match.as_ref().map(|b| slim_sync_book(b, None)),
        "confidence": res.confidence,
        "candidates": res.candidates.iter().map(|b| slim_sync_book(b, None)).collect::<Vec<_>>(),
    })))
}

async fn sync_upload_book(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Json<Value>, ApiError> {
    verify_sync_token(&state, &headers)?;

    let mut filename: Option<String> = None;
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut provider_name: Option<String> = None;
    let mut model_name: Option<String> = None;
    let mut auto_start = true;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("Invalid multipart payload: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                filename = field.file_name().map(str::to_string);
                let data = field
                    .bytes()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("Failed reading upload: {e}")))?;
                file_bytes = Some(data.to_vec());
            }
            "provider_name" => {
                if let Ok(v) = field.text().await {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        provider_name = Some(trimmed.to_string());
                    }
                }
            }
            "model_name" => {
                if let Ok(v) = field.text().await {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        model_name = Some(trimmed.to_string());
                    }
                }
            }
            "auto_start" => {
                if let Ok(v) = field.text().await {
                    auto_start = !matches!(v.trim().to_lowercase().as_str(), "false" | "0" | "no");
                }
            }
            _ => {}
        }
    }

    let bytes = file_bytes.ok_or_else(|| ApiError::bad_request("Missing 'file' field."))?;
    let original_filename = filename.unwrap_or_else(|| "upload.epub".to_string());
    let lower = original_filename.to_lowercase();
    if !(lower.ends_with(".epub") || lower.ends_with(".kfx") || lower.ends_with(".kfx-zip")) {
        return Err(ApiError::bad_request(
            "Unsupported file type. Please upload an .epub, .kfx, or .kfx-zip file.",
        ));
    }

    let cfg = state.config_snapshot();
    cfg.ensure_dirs().map_err(|e| ApiError::internal(e.to_string()))?;
    let dest = cfg.uploads_dir().join(safe_upload_filename(&original_filename));
    std::fs::write(&dest, &bytes).map_err(|e| ApiError::internal(e.to_string()))?;
    let file_hash = koreader_partial_md5(&dest).ok();

    // Fast-path dedupe by exact KOReader partial_md5 before parsing
    if let Some(ref h) = file_hash {
        let existing_hash = state
            .db
            .match_book(Some(h.as_str()), None, None, None, None, None)?;
        if existing_hash.confidence.as_deref() == Some("exact_hash") {
            if let Some(book) = existing_hash.r#match {
                let _ = std::fs::remove_file(&dest);
                let is_running = state.manager.is_running(&book.id);
                return Ok(Json(json!({
                    "book": slim_sync_book(&book, Some(is_running)),
                    "already_existed": true,
                })));
            }
        }
    }

    let parsed = parse_uploaded_ebook(&dest, &original_filename)?;

    // Secondary dedupe by identifier or normalized title+author (cross-format)
    let existing_meta = state.db.match_book(
        file_hash.as_deref(),
        Some(&parsed.title),
        Some(&parsed.author),
        parsed.asin.as_deref(),
        parsed.isbn.as_deref(),
        Some(&original_filename),
    )?;
    if matches!(
        existing_meta.confidence.as_deref(),
        Some("exact_hash" | "identifier" | "title_author")
    ) {
        if let Some(book) = existing_meta.r#match {
            let _ = std::fs::remove_file(&dest);
            let is_running = state.manager.is_running(&book.id);
            return Ok(Json(json!({
                "book": slim_sync_book(&book, Some(is_running)),
                "already_existed": true,
            })));
        }
    }

    let mut chosen_model = model_name.unwrap_or_default();
    let chosen_provider = match provider_name {
        Some(p) => p,
        None => {
            let (default_provider, default_model) = resolve_default_provider(&state).await;
            if chosen_model.is_empty() {
                chosen_model = default_model;
            }
            default_provider
        }
    };

    let book = ingest_parsed_book(
        &state,
        &parsed,
        &original_filename,
        file_hash.as_deref(),
        &chosen_provider,
        &chosen_model,
        None,
        None,
        auto_start,
    )?;

    Ok(Json(json!({
        "book": slim_sync_book(&book, Some(book.is_running)),
        "already_existed": false,
    })))
}

async fn sync_book_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    verify_sync_token(&state, &headers)?;
    let book = state
        .db
        .get_book(&book_id)?
        .ok_or_else(|| ApiError::not_found("Book not found"))?;
    Ok(Json(json!({
        "id": book.id,
        "title": book.title,
        "generated_chapters": book.generated_chapters,
        "total_story_chapters": book.total_story_chapters,
        "status": book.status,
        "updated_at": book.updated_at,
        "etag": compute_book_etag(&book),
    })))
}

#[derive(Debug, Deserialize)]
struct SidecarQuery {
    #[serde(default = "default_sqlite_fmt")]
    format: String,
}
fn default_sqlite_fmt() -> String {
    "sqlite".to_string()
}

async fn sync_download_sidecar(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<SidecarQuery>,
) -> Result<Response, ApiError> {
    verify_sync_token(&state, &headers)?;
    let book = state
        .db
        .get_book(&book_id)?
        .ok_or_else(|| ApiError::not_found("Book not found"))?;

    let etag = compute_book_etag(&book);
    if let Some(inm) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        if inm.trim() == etag {
            let mut resp = StatusCode::NOT_MODIFIED.into_response();
            if let Ok(hv) = HeaderValue::from_str(&etag) {
                resp.headers_mut().insert(header::ETAG, hv);
            }
            return Ok(resp);
        }
    }

    let cfg = state.config_snapshot();
    let slug = safe_slug(&book.title, &book_id);
    match q.format.as_str() {
        "json" => {
            let out = cfg.exports_dir().join(format!("{slug}.storysofar.json"));
            export_sidecar_json(&state.db, &book_id, &out)?;
            build_file_download_response(&out, "application/json", Some(&etag))
        }
        "sqlite" => {
            let out = cfg.exports_dir().join(format!("{slug}.storysofar.sqlite"));
            export_sidecar_sqlite(&state.db, &book_id, &out)?;
            build_file_download_response(&out, "application/x-sqlite3", Some(&etag))
        }
        _ => Err(ApiError::bad_request("format must be 'json' or 'sqlite'")),
    }
}
