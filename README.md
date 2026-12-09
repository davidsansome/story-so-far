# StorySoFar

A local, **zero-spoiler** ebook companion built as a combined **Rust + Tauri v2 + React** desktop application. It pre-generates instant summaries of what has happened so far—overall plot, chapter-by-chapter recaps, and characters/objects (locations, factions, ships, planets, species, artifacts, etc.)—strictly up to the chapter you have reached, with **multi-book series continuity**, an embedded LAN/KOReader sync server, and a native **KOReader plugin** for Kindle/Kobo.

---

## Features
- **Single Combined Desktop App (Rust + Tauri v2 + React):** Native file picker, system tray background mode (keeps chapter generation and KOReader Wi-Fi sync running when minimized), and an embedded **Axum** HTTP server on port `8000` (configurable in Settings).
- **Zero Spoilers by Construction:** Processes books strictly one chapter at a time in a rolling state machine; future chapters never enter the prompt, and entity aliases/merges are snapshotted per chapter.
- **Native Rust EPUB & KFX/KFX-ZIP Support:** Parses DRM-free `.epub`, `.kfx`, and `.kfx-zip` files with zero external tools (no Calibre required), extracting metadata, covers, TOC hierarchy, and auto-skipping front/back matter.
- **Pluggable AI Backends:**
  - **Ollama** (local models with structured JSON schema output & automatic model discovery via `ollama-rs`)
  - **Claude Code CLI** (`claude -p` using your existing Claude subscription)
  - **Antigravity CLI** (`agy -p` using your existing Gemini/Antigravity subscription)
- **Recency-Weighted "Story So Far" + Clickable Entities:** Flowing 2–3 paragraph summary with subtle highlights on sentences from the last 1–2 chapters and clickable character/object links everywhere.
- **Multi-Book Series Continuity:** Chain Book 2's starting state from Book 1's final state so character histories and timelines carry across the entire series.
- **Native KOReader Plugin (`koreader/storysofar.koplugin`):** Auto-matches the open book on your Kindle/Kobo, downloads the compact SQLite sidecar over Wi-Fi, caches it for **100% offline reading in airplane mode**, surfaces **"On This Page"** characters/objects, and supports **instant single-word long-press lookup**.

---

## 1. Building & Running the Desktop App

### Prerequisites
- **Rust** (stable toolchain) + **Node.js 20+**
- At least one AI backend installed:
  - **[Ollama](https://ollama.com/)** running locally with a model pulled (e.g., `ollama pull gemma4:31b` or `ollama pull llama3.1:8b`), **and/or**
  - **Claude Code CLI (`claude`)** signed in, **and/or**
  - **Antigravity CLI (`agy`)** signed in.

### Build & Run (Windows PowerShell)
```powershell
# 1. Install & build the React + TypeScript frontend
npm --prefix frontend install
npm --prefix frontend run build

# 2. Run the combined Rust + Tauri desktop app
cargo run -p storysofar-desktop

# (Or build an optimized release binary)
cargo build -p storysofar-desktop --release
```

### Data Directory & Settings
By default, StorySoFar stores its SQLite database (`storysofar.db`), uploads, covers, and sidecar exports in your OS app-data folder (e.g. `%APPDATA%\StorySoFar\StorySoFar\data` on Windows).
- Click **Settings** in the top bar to change the **Data Directory** (including pointing it at an existing `data/` folder), server port, Ollama URL, CLI paths, optional KOReader Bearer token, or system-tray behavior.
- You can also override settings via environment variables: `STORYSOFAR_DATA_DIR`, `STORYSOFAR_HOST`, `STORYSOFAR_PORT`, `OLLAMA_BASE_URL`, `STORYSOFAR_OLLAMA_MODEL`, `STORYSOFAR_CLAUDE_CLI`, `STORYSOFAR_AGY_CLI`, `STORYSOFAR_API_TOKEN`, `STORYSOFAR_CHUNK_CHAR_LIMIT`.

---

## 2. Setting Up the KOReader Plugin (Kindle / Kobo)

### Install via USB
1. Connect your e-reader to your PC.
2. Copy `koreader/storysofar.koplugin` into KOReader's plugins directory:
   - **Kindle:** `<Kindle>/koreader/plugins/storysofar.koplugin`
   - **Kobo:** `<Kobo>/.adds/koreader/plugins/storysofar.koplugin`
3. Restart KOReader (**Top menu → Exit → Restart KOReader**).

### Install / Update via SSH (Kindle)
```powershell
scp -r .\koreader\storysofar.koplugin root@<kindle-ip>:/mnt/us/koreader/plugins/
```
Then tap **Exit → Restart KOReader** on the Kindle.

### First-Time Configuration on the E-Reader
1. Launch **StorySoFar** on your PC (the top bar displays your LAN sync URL, e.g. `http://192.168.x.x:8000`).
2. Open a book in KOReader on the same Wi-Fi (or Tailscale) network.
3. Tap the top edge of the screen → **Tools (wrench icon)** → **StorySoFar** → **Server URL...**
4. Enter the LAN URL shown in StorySoFar and tap **Test & Save**.
5. Tap **Sync with PC Server**. StorySoFar automatically matches your open book and caches `storysofar.sqlite` locally for offline reading.

---

## 3. Running Tests & Documentation
```powershell
cargo test --workspace
```

For architecture details and the full Web + KOReader Sync API specification:
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- [docs/API.md](docs/API.md)
