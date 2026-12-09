const state = {
  providers: [],
  books: [],
  activeBook: null,
  activeChapters: [],
  activeTab: "story",
  selectedCategory: "",
  searchQuery: "",
  showMinor: false,
  newestFirst: true,
  recentWindow: 2,
  allEntitiesAtChapter: [],
  lastSummaryData: null,
  pollTimer: null,
};

const $ = (id) => document.getElementById(id);

async function api(path, opts = {}) {
  const res = await fetch(path, opts);
  if (!res.ok) {
    let msg = `Request failed (${res.status})`;
    try {
      const data = await res.json();
      if (data.detail) msg = data.detail;
    } catch {}
    throw new Error(msg);
  }
  return res.json();
}

function esc(str) {
  return String(str ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function statusBadgeClass(status) {
  if (status === "completed") return "badge-ok";
  if (status === "processing") return "badge-accent";
  if (status === "error") return "badge-danger";
  return "badge-warn";
}

// ---------------------------------------------------------------------------
// Providers & Library
// ---------------------------------------------------------------------------

async function loadProviders() {
  const data = await api("/api/providers");
  state.providers = data.providers || [];
  populateProviderSelect($("upload-provider"), $("upload-model"));
  populateProviderSelect($("resume-provider"), $("resume-model"));
}

function populateModelSelect(modelSelectEl, provider, desiredModel = null) {
  modelSelectEl.innerHTML = "";
  const models = provider?.models || [];
  if (!models.length) {
    const opt = document.createElement("option");
    opt.value = "";
    opt.textContent = provider?.available ? "Default" : "No models available";
    opt.disabled = !provider?.available;
    modelSelectEl.appendChild(opt);
    return;
  }
  for (const m of models) {
    const id = typeof m === "string" ? m : m.id;
    const label = typeof m === "string" ? m : m.label;
    const opt = document.createElement("option");
    opt.value = id;
    opt.textContent = label;
    modelSelectEl.appendChild(opt);
  }
  const target = desiredModel !== null ? desiredModel : (provider.default_model ?? "");
  const exists = Array.from(modelSelectEl.options).some((o) => o.value === target);
  if (exists) {
    modelSelectEl.value = target;
  } else if (desiredModel) {
    const custom = document.createElement("option");
    custom.value = desiredModel;
    custom.textContent = desiredModel;
    modelSelectEl.appendChild(custom);
    modelSelectEl.value = desiredModel;
  }
}

function populateProviderSelect(selectEl, modelSelectEl) {
  selectEl.innerHTML = "";
  let firstAvailable = null;
  for (const p of state.providers) {
    const opt = document.createElement("option");
    opt.value = p.id;
    opt.disabled = !p.available;
    opt.textContent = p.available
      ? p.label
      : `${p.label} (${p.reason || "not available"})`;
    selectEl.appendChild(opt);
    if (p.available && firstAvailable === null) {
      firstAvailable = p.id;
    }
  }
  if (firstAvailable !== null) {
    selectEl.value = firstAvailable;
  }
  const syncModels = () => {
    const selected = state.providers.find((p) => p.id === selectEl.value);
    populateModelSelect(modelSelectEl, selected);
  };
  selectEl.onchange = syncModels;
  syncModels();
}

async function loadLibrary() {
  const data = await api("/api/books");
  state.books = data.books || [];
  renderLibrary();
  updatePreviousBookOptions();
  ensurePolling();
}

function renderLibrary() {
  const grid = $("library-grid");
  const empty = $("library-empty");
  if (!state.books.length) {
    grid.innerHTML = "";
    empty.classList.remove("hidden");
    return;
  }
  empty.classList.add("hidden");
  grid.innerHTML = state.books
    .map((b) => {
      const total = b.total_story_chapters || 0;
      const done = b.generated_chapters || 0;
      const pct = total ? Math.round((done / total) * 100) : 0;
      const cover = b.cover_path
        ? `<img class="book-cover" src="${esc(b.cover_path)}" alt="" />`
        : `<div class="book-cover">📘</div>`;
      const series = b.series_name
        ? `<span class="badge badge-accent">${esc(b.series_name)}${b.series_order ? ` #${b.series_order}` : ""}</span>`
        : "";
      return `
        <article class="book-card" data-book-id="${esc(b.id)}">
          ${cover}
          <div class="book-info">
            <div class="reader-meta-row">
              ${series}
              <span class="badge">${esc(b.source_format.toUpperCase())}</span>
              <span class="badge ${statusBadgeClass(b.status)}">${esc(b.status)}</span>
            </div>
            <h3 class="book-title" title="${esc(b.title)}">${esc(b.title)}</h3>
            <p class="book-author">${esc(b.author)}</p>
            <div class="book-progress-meta">
              <span>${done} / ${total} chapters ready</span>
              <span>${pct}%</span>
            </div>
            <div class="progress-track"><div class="progress-fill" style="width:${pct}%"></div></div>
            ${b.status === "error" ? `<div class="error-text small" title="${esc(b.last_error || "Generation error")}">⚠ ${esc((b.last_error || "Generation failed — open book for details").slice(0, 110))}</div>` : ""}
          </div>
        </article>`;
    })
    .join("");

  grid.querySelectorAll(".book-card").forEach((card) => {
    card.addEventListener("click", () => openBook(card.dataset.bookId));
  });
}

function updatePreviousBookOptions() {
  const sel = $("upload-prev-book");
  const currentVal = sel.value;
  sel.innerHTML = `<option value="">Standalone book (fresh start)</option>`;
  for (const b of state.books) {
    const opt = document.createElement("option");
    opt.value = b.id;
    opt.textContent = `${b.title} (${b.generated_chapters}/${b.total_story_chapters} ch ready)`;
    sel.appendChild(opt);
  }
  sel.value = currentVal;
}

function ensurePolling() {
  const anyRunning =
    state.books.some((b) => b.is_running || b.status === "processing") ||
    (state.activeBook && (state.activeBook.is_running || state.activeBook.status === "processing"));

  if (anyRunning && !state.pollTimer) {
    state.pollTimer = setInterval(async () => {
      if (state.activeBook) {
        await refreshActiveBookMeta();
      } else {
        await loadLibrary();
      }
    }, 3000);
  } else if (!anyRunning && state.pollTimer) {
    clearInterval(state.pollTimer);
    state.pollTimer = null;
  }
}

// ---------------------------------------------------------------------------
// Reader Companion View
// ---------------------------------------------------------------------------

async function openBook(bookId) {
  $("library-view").classList.add("hidden");
  $("reader-view").classList.remove("hidden");
  state.selectedCategory = "";
  state.searchQuery = "";
  $("entity-search").value = "";
  await refreshActiveBookMeta(bookId);
  await loadReaderData();
  ensurePolling();
}

function showLibrary() {
  state.activeBook = null;
  $("reader-view").classList.add("hidden");
  $("library-view").classList.remove("hidden");
  loadLibrary();
}

async function refreshActiveBookMeta(bookIdOverride) {
  const id = bookIdOverride || state.activeBook?.id;
  if (!id) return;
  const prevGen = state.activeBook?.generated_chapters ?? -1;
  const data = await api(`/api/books/${id}`);
  state.activeBook = data.book;
  state.activeChapters = data.chapters || [];
  renderReaderHeader();
  renderChapterPicker();
  renderChaptersList();
  if (prevGen !== -1 && state.activeBook.generated_chapters !== prevGen) {
    await loadReaderData();
  }
  ensurePolling();
}

function renderReaderHeader() {
  const b = state.activeBook;
  if (!b) return;
  $("reader-title").textContent = b.title;
  $("reader-author").textContent = b.author;
  $("reader-format-badge").textContent = b.source_format.toUpperCase();

  const sb = $("reader-status-badge");
  sb.textContent = b.is_running ? "processing" : b.status;
  sb.className = `badge ${statusBadgeClass(b.is_running ? "processing" : b.status)}`;

  const ser = $("reader-series-badge");
  if (b.series_name) {
    ser.textContent = `${b.series_name}${b.series_order ? ` #${b.series_order}` : ""}`;
    ser.classList.remove("hidden");
  } else {
    ser.classList.add("hidden");
  }

  $("export-json-btn").href = `/api/books/${b.id}/export?format=json`;
  $("export-sqlite-btn").href = `/api/books/${b.id}/export?format=sqlite`;

  const total = b.total_story_chapters || 0;
  const done = b.generated_chapters || 0;
  const toggleBtn = $("gen-toggle-btn");
  if (b.is_running) {
    toggleBtn.textContent = "Pause";
    toggleBtn.classList.remove("hidden");
  } else if (done < total) {
    toggleBtn.textContent = done === 0 ? "Generate" : "Resume";
    toggleBtn.classList.remove("hidden");
  } else {
    toggleBtn.classList.add("hidden");
  }

  const banner = $("reader-gen-banner");
  if (b.is_running || done < total || b.last_error || b.status === "error") {
    banner.classList.remove("hidden");
    const pct = total ? Math.round((done / total) * 100) : 0;
    $("reader-gen-fill").style.width = `${pct}%`;
    $("reader-gen-text").textContent = b.is_running
      ? `Generating chapter ${Math.min(done + 1, total)} of ${total}...`
      : b.status === "error"
      ? `Generation stopped with an error (${done} of ${total} chapters ready)`
      : `${done} of ${total} story chapters generated`;
    $("reader-gen-provider").textContent = `${b.provider_name}${b.model_name ? ` · ${b.model_name}` : ""}`;
    const errEl = $("reader-gen-error");
    if (b.last_error || b.status === "error") {
      errEl.textContent = b.last_error || "Generation failed with an unknown error. Check server logs or try switching providers in Chapters & Settings.";
      errEl.classList.remove("hidden");
    } else {
      errEl.classList.add("hidden");
    }
  } else {
    banner.classList.add("hidden");
  }

  const resumeProvSel = $("resume-provider");
  const bookProv = state.providers.find((p) => p.id === b.provider_name);
  if (bookProv && bookProv.available) {
    resumeProvSel.value = b.provider_name;
    populateModelSelect($("resume-model"), bookProv, b.model_name || "");
  } else {
    const selected = state.providers.find((p) => p.id === resumeProvSel.value);
    populateModelSelect($("resume-model"), selected);
  }
}

function renderChapterPicker() {
  const b = state.activeBook;
  const storyChapters = state.activeChapters.filter((c) => !c.is_skipped);
  const sel = $("chapter-select");
  const completed = Math.min(b.current_chapter_completed || 0, storyChapters.length);

  sel.innerHTML = "";
  const opt0 = document.createElement("option");
  opt0.value = "0";
  opt0.textContent = "Before Ch 1";
  sel.appendChild(opt0);

  for (const ch of storyChapters) {
    const opt = document.createElement("option");
    opt.value = String(ch.story_index);
    const lock = ch.is_generated ? "" : " (generating...)";
    opt.textContent = `Ch ${ch.story_index}: ${ch.title}${lock}`;
    sel.appendChild(opt);
  }

  sel.value = String(completed);
}

async function setCompletedChapter(newVal) {
  const b = state.activeBook;
  if (!b) return;
  const maxCh = state.activeChapters.filter((c) => !c.is_skipped).length;
  const clamped = Math.max(0, Math.min(newVal, maxCh));
  b.current_chapter_completed = clamped;
  renderChapterPicker();
  await api(`/api/books/${b.id}/progress`, {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ completed_chapter: clamped }),
  });
  await loadReaderData();
}

async function loadReaderData() {
  const b = state.activeBook;
  if (!b) return;
  const upTo = b.current_chapter_completed || 0;

  const [sumData, allEntData, entData] = await Promise.all([
    api(`/api/books/${b.id}/summary?up_to=${upTo}`),
    api(`/api/books/${b.id}/entities?up_to=${upTo}&include_minor=true`),
    api(
      `/api/books/${b.id}/entities?up_to=${upTo}&include_minor=${state.showMinor}` +
        (state.selectedCategory ? `&category=${encodeURIComponent(state.selectedCategory)}` : "") +
        (state.searchQuery ? `&q=${encodeURIComponent(state.searchQuery)}` : "")
    ),
  ]);

  state.allEntitiesAtChapter = allEntData.entities || [];
  state.lastSummaryData = sumData;

  renderStoryTab(sumData);
  renderRecapsTab(sumData);
  renderEntitiesTab(entData);
}

function escapeRegExp(s) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function renderRichText(rawText) {
  if (!rawText) return "";
  const entities = state.allEntitiesAtChapter || [];
  const byId = new Map(entities.map((e) => [e.entity_id, e]));
  const byName = new Map();
  for (const e of entities) {
    byName.set(e.canonical_name.toLowerCase(), e);
    for (const al of e.aliases || []) {
      if (al && al.length >= 3 && !byName.has(al.toLowerCase())) {
        byName.set(al.toLowerCase(), e);
      }
    }
  }

  // Case 1: Explicit [[entity_id|Label]] or [[Name]] tags from structured generation
  if (rawText.includes("[[")) {
    const parts = [];
    const re = /\[\[([^\[\]]+)\]\]/g;
    let last = 0;
    let m;
    while ((m = re.exec(rawText)) !== null) {
      if (m.index > last) parts.push(esc(rawText.slice(last, m.index)));
      const inner = m[1].trim();
      const pipeIdx = inner.indexOf("|");
      const rawRef = pipeIdx >= 0 ? inner.slice(0, pipeIdx).trim() : inner;
      const label = pipeIdx >= 0 ? inner.slice(pipeIdx + 1).trim() : inner;
      const ent = byId.get(rawRef) || byName.get(rawRef.toLowerCase()) || byName.get(label.toLowerCase());
      if (ent) {
        parts.push(
          `<button type="button" class="entity-link" data-eid="${esc(ent.entity_id)}" title="${esc(ent.category)}${ent.subtype ? ` · ${esc(ent.subtype)}` : ""}">${esc(label)}</button>`
        );
      } else {
        parts.push(esc(label));
      }
      last = re.lastIndex;
    }
    if (last < rawText.length) parts.push(esc(rawText.slice(last)));
    return parts.join("");
  }

  // Case 2: Fallback auto-linking for already-generated plain-text chapters (spoiler-free)
  const terms = [];
  for (const [k, ent] of byName.entries()) {
    if (k.length >= 3) terms.push({ key: k, ent });
  }
  if (!terms.length) return esc(rawText);
  terms.sort((a, b) => b.key.length - a.key.length);
  const pattern = new RegExp(`\\b(${terms.slice(0, 80).map((t) => escapeRegExp(t.key)).join("|")})\\b`, "gi");
  const out = [];
  let last = 0;
  let match;
  while ((match = pattern.exec(rawText)) !== null) {
    if (match.index > last) out.push(esc(rawText.slice(last, match.index)));
    const matchedText = match[0];
    const ent = byName.get(matchedText.toLowerCase());
    if (ent) {
      out.push(
        `<button type="button" class="entity-link" data-eid="${esc(ent.entity_id)}" title="${esc(ent.category)}${ent.subtype ? ` · ${esc(ent.subtype)}` : ""}">${esc(matchedText)}</button>`
      );
    } else {
      out.push(esc(matchedText));
    }
    last = pattern.lastIndex;
  }
  if (last < rawText.length) out.push(esc(rawText.slice(last)));
  return out.join("");
}

function wireEntityLinks(containerEl) {
  containerEl.querySelectorAll(".entity-link").forEach((btn) => {
    btn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      openEntityDetail(btn.dataset.eid);
    });
  });
}

function renderStoryTab(data) {
  const priorBox = $("prior-series-box");
  if (data.prior_series_summary) {
    priorBox.classList.remove("hidden");
    $("prior-series-text").innerHTML = renderRichText(data.prior_series_summary);
    wireEntityLinks($("prior-series-text"));
  } else {
    priorBox.classList.add("hidden");
  }

  $("story-heading").textContent =
    data.effective_up_to > 0
      ? `Story So Far (Through Chapter ${data.effective_up_to})`
      : "Story So Far";

  const container = $("story-so-far-text");
  const beats = data.story_beats || [];
  if (beats.length) {
    const win = state.recentWindow;
    const hasExplicitParas = beats.some((b) => Number(b.paragraph || 0) > 1);
    const paraGroups = [];
    if (hasExplicitParas) {
      let lastP = null;
      for (const b of beats) {
        const p = Number(b.paragraph || 1);
        if (p !== lastP) {
          paraGroups.push([]);
          lastP = p;
        }
        paraGroups[paraGroups.length - 1].push(b);
      }
    } else {
      // Backwards-compatible grouping for chapters generated before paragraph numbers existed
      const perPara = Math.max(2, Math.ceil(beats.length / 3));
      for (let i = 0; i < beats.length; i += perPara) {
        paraGroups.push(beats.slice(i, i + perPara));
      }
    }

    container.innerHTML = `<div class="story-paragraphs">${paraGroups
      .map((group) => {
        const inlineHtml = group
          .map((beat) => {
            const chNum = Number(beat.chapter_added ?? 0);
            const isRecent = win > 0 && chNum > 0 && data.effective_up_to - chNum < win;
            const rich = renderRichText(beat.text);
            return isRecent
              ? `<mark class="recent-sentence" title="New in Ch ${chNum}">${rich}</mark>`
              : rich;
          })
          .join(" ");
        return `<p>${inlineHtml}</p>`;
      })
      .join("")}</div>`;
    wireEntityLinks(container);
  } else if (data.story_so_far) {
    container.innerHTML = renderRichText(data.story_so_far);
    wireEntityLinks(container);
  } else if (data.requested_up_to === 0) {
    container.textContent =
      "You're at the start of the book. Use the Spoiler Shield picker above to select the last chapter you finished.";
  } else {
    container.textContent =
      "Summaries for these chapters haven't finished generating yet.";
  }
}

function renderRecapsTab(data) {
  const recaps = [...(data.chapter_recaps || [])];
  if (state.newestFirst) recaps.reverse();
  $("recaps-count").textContent = `${recaps.length} chapter recap${recaps.length === 1 ? "" : "s"} shown`;
  const list = $("recaps-list");
  if (!recaps.length) {
    list.innerHTML = `<div class="card muted">No completed chapter recaps available for this reading position yet.</div>`;
    return;
  }
  list.innerHTML = recaps
    .map(
      (r) => `
      <article class="card">
        <div class="card-header">
          <div>
            ${r.part_title ? `<div class="muted small">${esc(r.part_title)}</div>` : ""}
            <h3>Chapter ${r.story_index}: ${esc(r.chapter_title)}</h3>
          </div>
        </div>
        <div class="prose">${renderRichText(r.chapter_recap)}</div>
      </article>`
    )
    .join("");
  wireEntityLinks(list);
}

function renderProminenceIcon(prominence) {
  const level = prominence === "Major" ? 3 : prominence === "Secondary" ? 2 : 1;
  const label = `${prominence} prominence`;
  const xs = [6, 18, 30];
  const shapes = xs
    .map((cx, i) => {
      const filled = i < level;
      const d = `M${cx} 1.5 L${cx + 3.2} 4.8 L${cx + 6.5} 8 L${cx + 3.2} 11.2 L${cx} 14.5 L${cx - 3.2} 11.2 L${cx - 6.5} 8 L${cx - 3.2} 4.8 Z`;
      // Compact 4-point sparkle diamond centered at (cx, 8)
      const sparkle = `M${cx} 2 Q${cx + 0.8} 7.2 ${cx + 5.2} 8 Q${cx + 0.8} 8.8 ${cx} 14 Q${cx - 0.8} 8.8 ${cx - 5.2} 8 Q${cx - 0.8} 7.2 ${cx} 2 Z`;
      return filled
        ? `<path d="${sparkle}" fill="currentColor"/>`
        : `<path d="${sparkle}" fill="none" stroke="currentColor" stroke-width="1.2" opacity="0.35"/>`;
    })
    .join("");
  return `<span class="prominence-icon-wrap" title="${esc(label)}" aria-label="${esc(label)}"><svg class="prominence-svg" width="36" height="16" viewBox="0 0 36 16" aria-hidden="true">${shapes}</svg></span>`;
}

function stripEntityTags(rawText) {
  if (!rawText || !rawText.includes("[[")) return rawText || "";
  return rawText.replace(/\[\[([^\[\]]+)\]\]/g, (_, inner) => {
    const idx = inner.indexOf("|");
    return (idx >= 0 ? inner.slice(idx + 1) : inner).trim();
  });
}

function renderEntitiesTab(data) {
  $("show-minor-label").textContent = `Show Minor (${data.minor_count || 0})`;

  const chips = $("category-chips");
  const cats = ["", ...(data.categories || [])];
  chips.innerHTML = cats
    .map(
      (c) =>
        `<button class="chip ${state.selectedCategory === c ? "active" : ""}" data-cat="${esc(c)}" type="button">${
          c ? esc(c) : "All Categories"
        }</button>`
    )
    .join("");
  chips.querySelectorAll(".chip").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.selectedCategory = btn.dataset.cat;
      loadReaderData();
    });
  });

  const grid = $("entities-grid");
  const ents = data.entities || [];
  if (!ents.length) {
    grid.innerHTML = `<div class="card muted">No characters or objects match this filter up to Chapter ${data.effective_up_to}.</div>`;
    return;
  }
  grid.innerHTML = ents
    .map(
      (e) => `
      <article class="entity-card" data-eid="${esc(e.entity_id)}">
        <div class="entity-title-row">
          <div class="entity-name">${esc(e.canonical_name)}</div>
          ${renderProminenceIcon(e.prominence)}
        </div>
        ${e.subtype ? `<div class="entity-subtype">${esc(e.subtype)}</div>` : ""}
        ${e.aliases?.length ? `<div class="muted small">aka ${esc(e.aliases.join(", "))}</div>` : ""}
        <div class="entity-status">${esc(stripEntityTags(e.current_status))}</div>
        <div class="entity-summary">${esc(stripEntityTags(e.summary_so_far))}</div>
      </article>`
    )
    .join("");

  grid.querySelectorAll(".entity-card").forEach((card) => {
    card.addEventListener("click", () => openEntityDetail(card.dataset.eid));
  });
}

async function openEntityDetail(entityId) {
  const b = state.activeBook;
  if (!b) return;
  const upTo = b.current_chapter_completed || 0;
  const data = await api(`/api/books/${b.id}/entities/${encodeURIComponent(entityId)}?up_to=${upTo}`);
  const e = data.entity;

  $("entity-detail-name").textContent = e.canonical_name;
  $("entity-detail-prominence").innerHTML = renderProminenceIcon(e.prominence);

  const subEl = $("entity-detail-subtype");
  if (e.subtype) {
    subEl.textContent = e.subtype;
    subEl.classList.remove("hidden");
  } else {
    subEl.classList.add("hidden");
  }

  const aliasEl = $("entity-detail-aliases");
  if (e.aliases?.length) {
    aliasEl.textContent = `aka ${e.aliases.join(", ")}`;
    aliasEl.classList.remove("hidden");
  } else {
    aliasEl.classList.add("hidden");
  }

  const statusEl = $("entity-detail-status");
  statusEl.innerHTML = renderRichText(e.current_status || "Unknown");
  wireEntityLinks(statusEl);

  const summaryEl = $("entity-detail-summary");
  summaryEl.innerHTML = renderRichText(e.summary_so_far);
  wireEntityLinks(summaryEl);

  const tl = $("entity-detail-timeline");
  const timelineItems = [...(e.timeline || [])].reverse();
  if (!timelineItems.length) {
    tl.innerHTML = `<div class="muted small">No chapter events recorded yet.</div>`;
  } else {
    tl.innerHTML = timelineItems
      .map(
        (ev) => `
        <div class="timeline-item">
          <div class="timeline-meta">${esc(ev.book_title)} · Ch ${ev.story_index}: ${esc(ev.chapter_title)}</div>
          <div class="timeline-text">${renderRichText(ev.event_text)}</div>
        </div>`
      )
      .join("");
    wireEntityLinks(tl);
  }

  $("entity-modal").classList.remove("hidden");
}

function renderChaptersList() {
  const el = $("chapters-table");
  el.innerHTML = state.activeChapters
    .map((c) => {
      const status = c.is_skipped
        ? `<span class="badge">Skipped: ${esc(c.skip_reason || "front/back matter")}</span>`
        : c.is_generated
        ? `<span class="badge badge-ok">Ready</span>`
        : `<span class="badge badge-warn">Pending</span>`;
      const label = c.story_index ? `Ch ${c.story_index} · ${c.title}` : c.title;
      return `
        <div class="chapter-row ${c.is_skipped ? "skipped" : ""}">
          <div>
            <strong>${esc(label)}</strong>
            <span class="muted small"> (${c.word_count.toLocaleString()} words)</span>
          </div>
          ${status}
        </div>`;
    })
    .join("");
}

// ---------------------------------------------------------------------------
// Event Wiring
// ---------------------------------------------------------------------------

function wireEvents() {
  $("home-btn").addEventListener("click", showLibrary);
  $("back-to-library").addEventListener("click", showLibrary);

  const openUpload = () => {
    $("upload-error").classList.add("hidden");
    $("upload-modal").classList.remove("hidden");
  };
  const closeUpload = () => $("upload-modal").classList.add("hidden");
  $("open-upload-btn").addEventListener("click", openUpload);
  $("empty-upload-btn").addEventListener("click", openUpload);
  $("close-upload-btn").addEventListener("click", closeUpload);
  $("cancel-upload-btn").addEventListener("click", closeUpload);
  $("upload-modal").querySelector(".modal-backdrop").addEventListener("click", closeUpload);

  const closeEntity = () => $("entity-modal").classList.add("hidden");
  $("close-entity-btn").addEventListener("click", closeEntity);
  $("entity-modal").querySelector(".modal-backdrop").addEventListener("click", closeEntity);

  $("upload-form").addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const fileInput = $("upload-file");
    if (!fileInput.files.length) return;

    const btn = $("submit-upload-btn");
    btn.disabled = true;
    btn.textContent = "Parsing...";
    $("upload-error").classList.add("hidden");

    try {
      const fd = new FormData();
      fd.append("file", fileInput.files[0]);
      fd.append("provider_name", $("upload-provider").value);
      fd.append("model_name", $("upload-model").value.trim());
      fd.append("previous_book_id", $("upload-prev-book").value);
      fd.append("series_name", $("upload-series-name").value.trim());
      fd.append("auto_start", "true");

      const data = await api("/api/books/upload", { method: "POST", body: fd });
      closeUpload();
      fileInput.value = "";
      await loadLibrary();
      await openBook(data.book.id);
    } catch (err) {
      $("upload-error").textContent = err.message;
      $("upload-error").classList.remove("hidden");
    } finally {
      btn.disabled = false;
      btn.textContent = "Upload & Generate";
    }
  });

  $("chapter-select").addEventListener("change", (e) => setCompletedChapter(Number(e.target.value)));
  $("prev-ch-btn").addEventListener("click", () =>
    setCompletedChapter((state.activeBook?.current_chapter_completed || 0) - 1)
  );
  $("next-ch-btn").addEventListener("click", () =>
    setCompletedChapter((state.activeBook?.current_chapter_completed || 0) + 1)
  );

  document.querySelectorAll(".tab").forEach((tab) => {
    tab.addEventListener("click", () => {
      state.activeTab = tab.dataset.tab;
      document.querySelectorAll(".tab").forEach((t) => t.classList.toggle("active", t === tab));
      document.querySelectorAll(".tab-panel").forEach((p) => {
        p.classList.toggle("hidden", p.id !== `tab-${state.activeTab}`);
      });
    });
  });

  $("recaps-newest-first").addEventListener("change", (e) => {
    state.newestFirst = e.target.checked;
    loadReaderData();
  });

  $("recent-window-select").addEventListener("change", (e) => {
    state.recentWindow = Number(e.target.value);
    if (state.lastSummaryData) renderStoryTab(state.lastSummaryData);
  });

  $("show-minor-toggle").addEventListener("change", (e) => {
    state.showMinor = e.target.checked;
    loadReaderData();
  });

  let searchTimer = null;
  $("entity-search").addEventListener("input", (e) => {
    state.searchQuery = e.target.value;
    clearTimeout(searchTimer);
    searchTimer = setTimeout(loadReaderData, 150);
  });

  $("gen-toggle-btn").addEventListener("click", async () => {
    const b = state.activeBook;
    if (!b) return;
    if (b.is_running) {
      await api(`/api/books/${b.id}/pause`, { method: "POST" });
    } else {
      await api(`/api/books/${b.id}/generate`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({}),
      });
    }
    await refreshActiveBookMeta();
  });

  $("resume-with-provider-btn").addEventListener("click", async () => {
    const b = state.activeBook;
    if (!b) return;
    await api(`/api/books/${b.id}/generate`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        provider_name: $("resume-provider").value,
        model_name: $("resume-model").value.trim(),
      }),
    });
    await refreshActiveBookMeta();
  });

  $("delete-book-btn").addEventListener("click", async () => {
    const b = state.activeBook;
    if (!b) return;
    if (!confirm(`Delete "${b.title}" and all its generated summaries?`)) return;
    await api(`/api/books/${b.id}`, { method: "DELETE" });
    showLibrary();
  });
}

(async function init() {
  wireEvents();
  await loadProviders();
  await loadLibrary();
})();
