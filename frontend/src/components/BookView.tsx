import React, { useCallback, useEffect, useState } from "react";
import {
  confirm as confirmDialog,
  save as saveFileDialog,
} from "@tauri-apps/plugin-dialog";
import {
  ArrowLeft,
  BookOpen,
  ChevronLeft,
  ChevronRight,
  Download,
  Pause,
  Play,
  Shield,
  Trash2,
} from "lucide-react";
import { api, isTauri, resolveAssetUrl } from "../api";
import type {
  Book,
  BookSummaryResponse,
  ChapterMeta,
  EntitiesResponse,
  GenerationProgress,
  ProviderInfo,
  StoryBeat,
} from "../types";
import { EntityDrawer } from "./EntityDrawer";
import { RichText } from "./RichText";

interface BookViewProps {
  bookId: string;
  apiBase: string;
  providers: ProviderInfo[];
  onBack: () => void;
  onDeleted: () => void;
}

type TabId = "story" | "recaps" | "entities" | "chapters";

export const BookView: React.FC<BookViewProps> = ({
  bookId,
  apiBase,
  providers,
  onBack,
  onDeleted,
}) => {
  const [book, setBook] = useState<Book | null>(null);
  const [chapters, setChapters] = useState<ChapterMeta[]>([]);
  const [summary, setSummary] = useState<BookSummaryResponse | null>(null);
  const [entitiesRes, setEntitiesRes] = useState<EntitiesResponse | null>(null);
  const [activeTab, setActiveTab] = useState<TabId>("story");
  const [upTo, setUpTo] = useState<number>(0);
  const [recencyWindow, setRecencyWindow] = useState<number>(2); // 0 = off, 1 = last 1 ch, 2 = last 2 ch
  const [includeMinor, setIncludeMinor] = useState(false);
  const [categoryFilter, setCategoryFilter] = useState("");
  const [searchQuery, setSearchQuery] = useState("");
  const [selectedEntityId, setSelectedEntityId] = useState<string | null>(null);
  const [switchProvider, setSwitchProvider] = useState("");
  const [switchModel, setSwitchModel] = useState("");
  const [liveProgress, setLiveProgress] = useState<GenerationProgress | null>(null);
  const [phaseStartedAt, setPhaseStartedAt] = useState<number>(Date.now());
  const [tickNow, setTickNow] = useState<number>(Date.now());
  const [exportingFormat, setExportingFormat] = useState<"json" | "sqlite" | null>(null);
  const [exportMessage, setExportMessage] = useState<string | null>(null);
  const [pausing, setPausing] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadBook = useCallback(async () => {
    try {
      const data = await api.getBook(bookId);
      setBook(data.book);
      setChapters(data.chapters);
      setSwitchProvider((prev) => prev || data.book.provider_name);
      setSwitchModel((prev) => prev || data.book.model_name);
      return data.book;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      return null;
    }
  }, [bookId]);

  const loadCompanionData = useCallback(
    async (targetChapter: number) => {
      try {
        const [sum, ents] = await Promise.all([
          api.getSummary(bookId, targetChapter),
          api.getEntities(bookId, {
            upTo: targetChapter,
            includeMinor,
            category: categoryFilter || undefined,
            q: searchQuery.trim() || undefined,
          }),
        ]);
        setSummary(sum);
        setEntitiesRes(ents);
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      }
    },
    [bookId, includeMinor, categoryFilter, searchQuery]
  );

  // Initial load
  useEffect(() => {
    loadBook().then((b) => {
      if (b) {
        const initial = b.current_chapter_completed > 0
          ? b.current_chapter_completed
          : b.generated_chapters;
        setUpTo(initial);
      }
    });
  }, [bookId, loadBook]);

  // Reload summary + entities whenever spoiler cap or filters change
  useEffect(() => {
    if (book) {
      loadCompanionData(upTo);
    }
  }, [book?.generated_chapters, upTo, includeMinor, categoryFilter, searchQuery, loadCompanionData]);

  // Subscribe to live SSE progress stream while generating
  useEffect(() => {
    if (!book?.is_running && book?.status !== "processing") {
      setLiveProgress(null);
      return;
    }

    const url = `${apiBase}/api/books/${bookId}/events`;
    const es = new EventSource(url);
    let lastChapterSeen = -1;
    let lastAttemptSeen = -1;

    es.onmessage = (ev) => {
      try {
        const data = JSON.parse(ev.data) as GenerationProgress;
        setLiveProgress(data);
        if (data.chapter_index !== lastChapterSeen || data.attempt !== lastAttemptSeen) {
          setPhaseStartedAt(Date.now() - (data.elapsed_ms || 0));
        }
        if (
          data.phase === "saving" ||
          data.status === "completed" ||
          data.status === "paused" ||
          data.status === "error" ||
          (lastChapterSeen !== -1 && data.chapter_index !== lastChapterSeen)
        ) {
          loadBook();
        }
        lastChapterSeen = data.chapter_index;
        lastAttemptSeen = data.attempt;
      } catch {
        // ignore keep-alive / malformed chunks
      }
    };

    const clockTimer = setInterval(() => setTickNow(Date.now()), 1000);
    // Fallback poll every 5s in case SSE reconnects
    const timer = setInterval(() => {
      loadBook();
    }, 5000);

    return () => {
      es.close();
      clearInterval(clockTimer);
      clearInterval(timer);
    };
  }, [apiBase, bookId, book?.is_running, book?.status, loadBook]);

  const updateSpoilerBoundary = async (next: number) => {
    const clamped = Math.max(0, Math.min(next, book?.total_story_chapters ?? next));
    setUpTo(clamped);
    try {
      await api.setProgress(bookId, clamped);
    } catch {
      // ignore
    }
  };

  const handleStartOrResume = async (overrideProvider?: string, overrideModel?: string) => {
    setError(null);
    try {
      await api.startGeneration(bookId, overrideProvider, overrideModel);
      await loadBook();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const handlePause = async () => {
    setPausing(true);
    try {
      await api.pauseGeneration(bookId);
      await loadBook();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setPausing(false);
    }
  };

  const handleDelete = async () => {
    if (!book || deleting) return;
    setDeleting(true);
    setError(null);
    try {
      const msg = `Delete "${book.title}" and all generated snapshots?`;
      const confirmed = isTauri()
        ? await confirmDialog(msg, {
            title: "Delete Book",
            kind: "warning",
            okLabel: "Delete",
            cancelLabel: "Cancel",
          })
        : window.confirm(msg);
      if (!confirmed) return;
      await api.deleteBook(bookId);
      onDeleted();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setDeleting(false);
    }
  };

  const handleExport = async (fmt: "json" | "sqlite") => {
    setError(null);
    setExportMessage(null);
    try {
      if (isTauri()) {
        const slug =
          (book?.title ?? bookId)
            .replace(/[^a-zA-Z0-9_-]+/g, "_")
            .replace(/^_+|_+$/g, "")
            .slice(0, 50) || bookId;
        const ext = fmt === "sqlite" ? "sqlite" : "json";
        const dest = await saveFileDialog({
          title:
            fmt === "sqlite"
              ? "Export StorySoFar SQLite Sidecar"
              : "Export StorySoFar JSON Sidecar",
          defaultPath: `${slug}.storysofar.${ext}`,
          filters: [
            fmt === "sqlite"
              ? { name: "StorySoFar SQLite Sidecar", extensions: ["sqlite"] }
              : { name: "StorySoFar JSON Sidecar", extensions: ["json"] },
          ],
        });
        if (!dest) return;
        setExportingFormat(fmt);
        const savedPath = await api.exportBookSidecar(bookId, fmt, dest);
        setExportMessage(`Exported to ${savedPath}`);
      } else {
        const url = await api.getExportUrl(bookId, fmt);
        const a = document.createElement("a");
        a.href = url;
        a.download = "";
        document.body.appendChild(a);
        a.click();
        a.remove();
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setExportingFormat(null);
    }
  };

  if (!book) {
    return (
      <div className="container">
        <button type="button" className="btn btn-ghost" onClick={onBack}>
          <ArrowLeft size={16} /> Back to Library
        </button>
        {error ? <div className="error-text">{error}</div> : <p className="muted">Loading book...</p>}
      </div>
    );
  }

  const storyChapters = chapters.filter((c) => !c.is_skipped);
  const coverUrl = resolveAssetUrl(apiBase, book.cover_path);
  const activeSwitchProvider = providers.find((p) => p.id === switchProvider);

  // Group story_beats by paragraph
  const beatParagraphs: StoryBeat[][] = [];
  if (summary?.story_beats?.length) {
    const map = new Map<number, StoryBeat[]>();
    for (const beat of summary.story_beats) {
      const p = Math.max(1, beat.paragraph || 1);
      if (!map.has(p)) map.set(p, []);
      map.get(p)!.push(beat);
    }
    for (const key of Array.from(map.keys()).sort((a, b) => a - b)) {
      beatParagraphs.push(map.get(key)!);
    }
  }

  const effectiveCh = summary?.effective_up_to ?? 0;

  return (
    <div className="container">
      <div style={{ marginBottom: "0.85rem" }}>
        <button type="button" className="btn btn-ghost" onClick={onBack}>
          <ArrowLeft size={15} /> Library
        </button>
      </div>

      <div className="book-header">
        {coverUrl ? (
          <img src={coverUrl} alt={book.title} className="book-cover" />
        ) : (
          <div className="book-cover-placeholder">
            <BookOpen size={26} />
          </div>
        )}
        <div className="book-header-info">
          <h1>{book.title}</h1>
          <div className="book-meta-row muted small">
            <span>
              {book.author}
              {book.series_name ? ` · ${book.series_name}` : ""}
              {" · "}
              {book.generated_chapters}/{book.total_story_chapters} chapters generated
            </span>
            <span className={`status-badge status-${book.is_running ? "processing" : book.status}`}>
              {book.is_running ? "Generating..." : book.status}
            </span>
            <span>
              {book.provider_name}
              {book.model_name ? ` (${book.model_name})` : ""}
            </span>
          </div>
          {(book.is_running || book.status === "processing") && liveProgress && (
            <div className="live-progress-inline">
              <span
                className={`pulse-dot ${
                  liveProgress.phase === "prompt_eval"
                    ? "eval"
                    : liveProgress.phase === "retrying"
                    ? "retry"
                    : ""
                }`}
              />
              <span className="live-progress-chapter">
                Ch {liveProgress.chapter_index}/{liveProgress.total_chapters}
                {liveProgress.chapter_title ? ` — ${liveProgress.chapter_title}` : ""}
              </span>
              {liveProgress.chunk_current && liveProgress.chunk_total && (
                <span className="tag">
                  Excerpt {liveProgress.chunk_current}/{liveProgress.chunk_total}
                </span>
              )}
              {liveProgress.attempt > 1 && (
                <span className="tag">Attempt {liveProgress.attempt}/3</span>
              )}
              <span className="muted">·</span>
              <span className="muted">{liveProgress.milestone}</span>
              {liveProgress.tokens_received > 0 && (
                <>
                  <span className="muted">·</span>
                  <span className="live-progress-num">
                    <strong>{liveProgress.tokens_received.toLocaleString()}</strong> tok
                  </span>
                </>
              )}
              {liveProgress.tokens_per_sec > 0 && (
                <>
                  <span className="muted">·</span>
                  <span className="live-progress-num">{liveProgress.tokens_per_sec.toFixed(1)} tok/s</span>
                </>
              )}
              <span className="muted">·</span>
              <span className="live-progress-num">
                {(() => {
                  const ms = Math.max(liveProgress.elapsed_ms, tickNow - phaseStartedAt);
                  return `${Math.floor(ms / 60000)}:${String(Math.floor((ms % 60000) / 1000)).padStart(2, "0")}`;
                })()}
              </span>
              {liveProgress.last_error && (
                <span style={{ color: "var(--danger)" }}>({liveProgress.last_error})</span>
              )}
            </div>
          )}
          {book.last_error && <div className="error-text">{book.last_error}</div>}
          {error && <div className="error-text">{error}</div>}
        </div>

        <div className="book-header-actions">
          {book.is_running ? (
            <button
              type="button"
              className="btn btn-secondary"
              disabled={pausing}
              onClick={handlePause}
            >
              <Pause size={15} /> {pausing ? "Pausing..." : "Pause"}
            </button>
          ) : book.generated_chapters < book.total_story_chapters ? (
            <button
              type="button"
              className="btn btn-primary"
              onClick={() => handleStartOrResume()}
            >
              <Play size={15} /> {book.generated_chapters > 0 ? "Resume" : "Generate"}
            </button>
          ) : null}
          <button
            type="button"
            className="btn btn-danger-ghost"
            onClick={handleDelete}
            disabled={deleting}
            title="Delete book"
            aria-label="Delete book"
          >
            <Trash2 size={15} />
          </button>
        </div>
      </div>

      {/* Spoiler Shield */}
      <div className="spoiler-bar">
        <div className="spoiler-bar-left">
          <span className="spoiler-label">
            <Shield size={16} color="var(--accent)" /> Spoiler Shield
          </span>
          <div className="spoiler-controls">
            <button
              type="button"
              className="btn btn-icon"
              disabled={upTo <= 0}
              onClick={() => updateSpoilerBoundary(upTo - 1)}
              title="Previous chapter"
            >
              <ChevronLeft size={16} />
            </button>
            <select
              className="select"
              value={upTo}
              onChange={(e) => updateSpoilerBoundary(Number(e.target.value))}
            >
              <option value={0}>Before Chapter 1 (Start)</option>
              {storyChapters.map((ch) => (
                <option key={ch.id} value={ch.story_index ?? 0}>
                  Ch {ch.story_index}: {ch.title}
                  {ch.part_title ? ` (${ch.part_title})` : ""}
                  {ch.is_generated ? "" : " (not generated yet)"}
                </option>
              ))}
            </select>
            <button
              type="button"
              className="btn btn-icon"
              disabled={upTo >= book.total_story_chapters}
              onClick={() => updateSpoilerBoundary(upTo + 1)}
              title="Next chapter"
            >
              <ChevronRight size={16} />
            </button>
          </div>
        </div>
        <div className="small muted">
          No spoilers past <strong>Chapter {effectiveCh}</strong>
        </div>
      </div>

      {/* Tabs */}
      <div className="tabs">
        <button
          type="button"
          className={`tab ${activeTab === "story" ? "active" : ""}`}
          onClick={() => setActiveTab("story")}
        >
          Story So Far
        </button>
        <button
          type="button"
          className={`tab ${activeTab === "recaps" ? "active" : ""}`}
          onClick={() => setActiveTab("recaps")}
        >
          Chapter Recaps ({summary?.chapter_recaps.length ?? 0})
        </button>
        <button
          type="button"
          className={`tab ${activeTab === "entities" ? "active" : ""}`}
          onClick={() => setActiveTab("entities")}
        >
          Characters &amp; Objects ({entitiesRes?.entities.length ?? 0})
        </button>
        <button
          type="button"
          className={`tab ${activeTab === "chapters" ? "active" : ""}`}
          onClick={() => setActiveTab("chapters")}
        >
          Chapters &amp; Settings
        </button>
      </div>

      {/* Tab 1: Story So Far */}
      {activeTab === "story" && (
        <div className="card">
          <div className="card-header-row">
            <h2>The Story So Far (Through Ch {effectiveCh})</h2>
            <div style={{ display: "flex", alignItems: "center", gap: "0.5rem" }}>
              <span className="small muted">Highlight recent:</span>
              <div className="segmented">
                {[
                  { label: "Last 1 ch", val: 1 },
                  { label: "Last 2 ch", val: 2 },
                  { label: "Off", val: 0 },
                ].map((opt) => (
                  <button
                    key={opt.val}
                    type="button"
                    className={`seg-btn ${recencyWindow === opt.val ? "active" : ""}`}
                    onClick={() => setRecencyWindow(opt.val)}
                  >
                    {opt.label}
                  </button>
                ))}
              </div>
            </div>
          </div>

          {summary?.prior_series_summary && (
            <div
              className="small muted"
              style={{
                background: "var(--surface-2)",
                padding: "0.75rem 0.95rem",
                borderRadius: "8px",
                marginBottom: "1rem",
              }}
            >
              <strong>Previously in the series:</strong> {summary.prior_series_summary}
            </div>
          )}

          {effectiveCh === 0 && !summary?.prior_series_summary ? (
            <p className="muted">
              {book.generated_chapters === 0
                ? "No chapters have been generated yet. Click Generate above to start."
                : "Select Chapter 1 or higher in the Spoiler Shield above to view your recap."}
            </p>
          ) : beatParagraphs.length > 0 ? (
            <div className="prose">
              {beatParagraphs.map((beats, idx) => (
                <p key={idx}>
                  {beats.map((b, bi) => {
                    const isRecent =
                      recencyWindow > 0 &&
                      effectiveCh > 0 &&
                      b.chapter_added > effectiveCh - recencyWindow;
                    return (
                      <React.Fragment key={bi}>
                        {bi > 0 ? " " : ""}
                        <span className={isRecent ? "beat-recent" : undefined}>
                          <RichText text={b.text} onEntityClick={setSelectedEntityId} />
                        </span>
                      </React.Fragment>
                    );
                  })}
                </p>
              ))}
            </div>
          ) : (
            <div className="prose">
              <p>
                <RichText
                  text={summary?.story_so_far || "No summary available yet."}
                  onEntityClick={setSelectedEntityId}
                />
              </p>
            </div>
          )}
        </div>
      )}

      {/* Tab 2: Chapter Recaps */}
      {activeTab === "recaps" && (
        <div className="card">
          {!summary?.chapter_recaps.length ? (
            <p className="muted">No chapter recaps available up to Chapter {effectiveCh}.</p>
          ) : (
            [...summary.chapter_recaps].reverse().map((rec) => (
              <div key={rec.story_index} className="recap-item">
                <div className="recap-title">
                  <span>
                    Chapter {rec.story_index}: {rec.chapter_title}
                  </span>
                  {rec.part_title && <span className="small muted">({rec.part_title})</span>}
                </div>
                <div className="prose" style={{ fontSize: "0.97rem" }}>
                  <RichText text={rec.chapter_recap} onEntityClick={setSelectedEntityId} />
                </div>
              </div>
            ))
          )}
        </div>
      )}

      {/* Tab 3: Characters & Objects */}
      {activeTab === "entities" && (
        <>
          <div className="filter-bar">
            <input
              className="input"
              placeholder="Search characters, locations, items, aliases..."
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
            />
            <label className="small" style={{ display: "inline-flex", alignItems: "center", gap: "0.35rem" }}>
              <input
                type="checkbox"
                checked={includeMinor}
                onChange={(e) => setIncludeMinor(e.target.checked)}
              />
              Show minor ({entitiesRes?.minor_count ?? 0})
            </label>
          </div>

          <div className="chip-row">
            {["", ...(entitiesRes?.categories ?? [])].map((c) => (
              <button
                key={c || "__all"}
                type="button"
                className={`chip ${categoryFilter === c ? "active" : ""}`}
                onClick={() => setCategoryFilter(c)}
              >
                {c || "All Categories"}
              </button>
            ))}
          </div>

          {!entitiesRes?.entities.length ? (
            <div className="card">
              <p className="muted">No characters or objects match your filter up to Chapter {effectiveCh}.</p>
            </div>
          ) : (
            <div className="entity-grid">
              {entitiesRes.entities.map((ent) => (
                <div
                  key={ent.entity_id}
                  className="entity-card"
                  onClick={() => setSelectedEntityId(ent.entity_id)}
                >
                  <div className="entity-card-top">
                    <div className="entity-name">{ent.canonical_name}</div>
                    <span className={`tag ${ent.prominence === "Major" ? "tag-major" : ""}`}>
                      {ent.category}
                    </span>
                  </div>
                  <div className="entity-subtype">
                    {ent.subtype || ent.prominence}
                    {ent.aliases.length > 0 ? ` · aka ${ent.aliases.slice(0, 2).join(", ")}` : ""}
                  </div>
                  <p className="entity-summary">
                    <RichText text={ent.summary_so_far} onEntityClick={setSelectedEntityId} />
                  </p>
                  {ent.current_status && (
                    <div className="entity-status">
                      <strong>Status:</strong>{" "}
                      <RichText text={ent.current_status} onEntityClick={setSelectedEntityId} />
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}
        </>
      )}

      {/* Tab 4: Chapters & Settings */}
      {activeTab === "chapters" && (
        <>
          <div className="card">
            <div className="card-header-row">
              <h2>Generation Provider &amp; Sidecar Export</h2>
              <div style={{ display: "flex", gap: "0.45rem" }}>
                <button
                  type="button"
                  className="btn btn-secondary"
                  disabled={exportingFormat !== null}
                  onClick={() => handleExport("sqlite")}
                >
                  <Download size={14} /> {exportingFormat === "sqlite" ? "Exporting..." : "Export SQLite"}
                </button>
                <button
                  type="button"
                  className="btn btn-secondary"
                  disabled={exportingFormat !== null}
                  onClick={() => handleExport("json")}
                >
                  <Download size={14} /> {exportingFormat === "json" ? "Exporting..." : "Export JSON"}
                </button>
              </div>
            </div>
            {exportMessage && (
              <p className="small muted" style={{ marginBottom: "0.75rem" }}>
                {exportMessage}
              </p>
            )}

            <div className="form-row" style={{ alignItems: "end" }}>
              <div className="form-group" style={{ marginBottom: 0 }}>
                <label>Switch Provider</label>
                <select
                  className="select"
                  value={switchProvider}
                  onChange={(e) => {
                    const pid = e.target.value;
                    setSwitchProvider(pid);
                    const p = providers.find((x) => x.id === pid);
                    setSwitchModel(p?.default_model ?? "");
                  }}
                >
                  {providers.map((p) => (
                    <option key={p.id} value={p.id} disabled={!p.available}>
                      {p.label}
                    </option>
                  ))}
                </select>
              </div>
              <div className="form-group" style={{ marginBottom: 0 }}>
                <label>Model</label>
                <div style={{ display: "flex", gap: "0.45rem" }}>
                  {activeSwitchProvider && activeSwitchProvider.models.length > 0 ? (
                    <select
                      className="select"
                      value={switchModel}
                      onChange={(e) => setSwitchModel(e.target.value)}
                    >
                      {activeSwitchProvider.models.map((m) => (
                        <option key={m.id || "__default"} value={m.id}>
                          {m.label}
                        </option>
                      ))}
                    </select>
                  ) : (
                    <input
                      className="input"
                      value={switchModel}
                      onChange={(e) => setSwitchModel(e.target.value)}
                    />
                  )}
                  <button
                    type="button"
                    className="btn btn-primary"
                    disabled={book.is_running}
                    onClick={() => handleStartOrResume(switchProvider, switchModel)}
                  >
                    Resume
                  </button>
                </div>
              </div>
            </div>
          </div>

          <div className="card">
            <h2 style={{ marginBottom: "0.75rem" }}>
              Parsed Chapters ({book.total_story_chapters} story, {book.skipped_chapters} skipped)
            </h2>
            {chapters.map((ch) => (
              <div key={ch.id} className={`chapter-row ${ch.is_skipped ? "skipped" : ""}`}>
                <div>
                  <strong>{ch.is_skipped ? "Skipped" : `Ch ${ch.story_index}`}</strong>
                  {" — "}
                  {ch.title}
                  {ch.part_title && <span className="small muted"> ({ch.part_title})</span>}
                  {ch.skip_reason && <span className="small muted"> · {ch.skip_reason}</span>}
                </div>
                <div className="small muted" style={{ whiteSpace: "nowrap" }}>
                  {ch.word_count.toLocaleString()} words{" "}
                  {ch.is_generated ? (
                    <span className="status-badge status-completed" style={{ marginLeft: "0.35rem" }}>
                      Ready
                    </span>
                  ) : null}
                </div>
              </div>
            ))}
          </div>
        </>
      )}

      {selectedEntityId && (
        <EntityDrawer
          bookId={bookId}
          entityId={selectedEntityId}
          upTo={effectiveCh}
          onClose={() => setSelectedEntityId(null)}
          onSelectEntity={setSelectedEntityId}
        />
      )}
    </div>
  );
};
