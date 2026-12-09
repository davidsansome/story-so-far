# StorySoFar

A local, **zero-spoiler** ebook companion that pre-generates instant summaries of what has happened so far—overall plot, chapter-by-chapter recaps, and characters/objects (locations, factions, ships, planets, species, artifacts, etc.)—strictly up to the chapter you have reached, with **multi-book series continuity** and a native **KOReader plugin** for Kindle/Kobo.

---

## Features
- **Zero Spoilers by Construction:** Processes books strictly one chapter at a time in a rolling state machine; future chapters never enter the prompt, and entity aliases/merges are snapshotted per chapter.
- **EPUB & Pure-Python KFX/KFX-ZIP Support:** Parses DRM-free `.epub`, `.kfx`, and `.kfx-zip` files with zero external tools (no Calibre required), extracting metadata, covers, TOC hierarchy, and auto-skipping front/back matter.
- **Pluggable AI Backends:**
  - **Ollama** (local models with structured JSON schema output & automatic model discovery)
  - **Claude Code CLI** (`claude -p` using your existing Claude subscription)
  - **Antigravity CLI** (`agy -p` using your existing Gemini/Antigravity subscription)
- **Recency-Weighted "Story So Far" + Clickable Entities:** Flowing 2–3 paragraph summary with subtle highlights on sentences from the last 1–2 chapters and clickable character/object links everywhere.
- **Multi-Book Series Continuity:** Chain Book 2's starting state from Book 1's final state so character histories and timelines carry across the entire series.
- **Native KOReader Plugin (`storysofar.koplugin`):** Auto-matches the open book on your Kindle/Kobo, downloads the compact SQLite sidecar over Wi-Fi, caches it for **100% offline reading in airplane mode**, surfaces **"On This Page"** characters/objects, and supports **instant single-word long-press lookup**.

---

## 1. Setting Up the PC Server

### Prerequisites
- **Python 3.11+**
- At least one AI backend installed:
  - **[Ollama](https://ollama.com/)** running locally with a model pulled (e.g., `ollama pull gemma4:31b` or `ollama pull llama3.1:8b`), **and/or**
  - **Claude Code CLI (`claude`)** signed in, **and/or**
  - **Antigravity CLI (`agy`)** signed in.

### Installation (Windows PowerShell)
```powershell
cd C:\Users\Dave\story-so-far
python -m venv .venv
.\.venv\Scripts\python.exe -m pip install --upgrade pip
.\.venv\Scripts\python.exe -m pip install -e ".[dev]"
```

### Running the Server
```powershell
cd C:\Users\Dave\story-so-far
.\.venv\Scripts\storysofar.exe --host 0.0.0.0 --port 8000
```
Open **http://localhost:8000** on your PC (or `http://<your-pc-lan-ip>:8000` on your phone/tablet).

### Adding & Generating Your First Book
1. Click **+ Add Book**.
2. Choose a DRM-free `.epub`, `.kfx`, or `.kfx-zip` file.
3. Select your AI provider (**Ollama**, **Claude Code CLI**, or **Antigravity CLI**) and model from the dropdowns.
4. *(Optional)* If this is Book 2+ in a series, select the previous book under **Continue from previous book in series**.
5. Click **Upload & Generate**. Chapters save to SQLite one-by-one as they complete—you can start reading recaps immediately, pause/resume anytime, or switch providers/models mid-book under **Chapters & Settings**.

### Optional Environment Variables
| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `STORYSOFAR_DATA_DIR` | `data` | Directory for SQLite DB, uploads, covers, and sidecar exports |
| `OLLAMA_BASE_URL` | `http://localhost:11434` | Local or remote Ollama endpoint |
| `STORYSOFAR_OLLAMA_MODEL` | `llama3.1:8b` | Fallback Ollama model |
| `STORYSOFAR_CLAUDE_CLI` | `claude` | Path to Claude Code CLI executable |
| `STORYSOFAR_AGY_CLI` | `agy` | Path to Antigravity CLI executable |
| `STORYSOFAR_API_TOKEN` | *(empty / disabled)* | Optional Bearer token required for `/api/sync/*` endpoints |
| `STORYSOFAR_CHUNK_CHAR_LIMIT` | `24000` | Character threshold above which a chapter uses chunked sub-pass notes |

---

## 2. Setting Up the KOReader Plugin (Kindle / Kobo)

### Install via USB
1. Connect your e-reader to your PC.
2. Copy the folder `koreader/storysofar.koplugin` into KOReader's plugins directory:
   - **Kindle:** `<Kindle>/koreader/plugins/storysofar.koplugin`
   - **Kobo:** `<Kobo>/.adds/koreader/plugins/storysofar.koplugin`
3. Restart KOReader (**Top menu → Exit → Restart KOReader**).

### Install / Update via SSH (Kindle)
```powershell
scp -r .\koreader\storysofar.koplugin root@<kindle-ip>:/mnt/us/koreader/plugins/
```
Then tap **Exit → Restart KOReader** on the Kindle.

### First-Time Configuration on the E-Reader
1. Ensure the StorySoFar server is running on your PC (`--host 0.0.0.0 --port 8000`) and both devices are on the same Wi-Fi (or Tailscale) network.
2. Open a book in KOReader.
3. Tap the top edge of the screen → **Tools (wrench icon)** → **StorySoFar** → **Server URL...**
4. Enter `http://<your-pc-ip>:8000` and tap **Test & Save**.
5. Tap **Sync with PC Server**. StorySoFar automatically matches your open book (even across formats like `.kfx-zip` on PC vs `.epub` on Kindle) and caches `storysofar.sqlite` locally.

### Reading Offline on Your Kindle
Once synced, everything works in **airplane mode**:
- **Long-press any character or object name** in the book → tap **`StorySoFar: <Name>`** in the dictionary/highlight popup to open their spoiler-free card immediately. *(Normal words stay uncluttered.)*
- **Tools → StorySoFar → On This Page** lists every known character/object appearing on the current page.
- **Tools → StorySoFar → Story So Far** opens the recency-highlighted overall summary with tappable entity links and `− Ch` / `+ Ch` spoiler boundary controls.
- **Gestures:** Bind *Story So Far*, *Characters & Objects*, or *On This Page* to any tap/swipe gesture under KOReader's **Settings → Taps and gestures → Gesture manager**.

---

## 3. Running Tests & Documentation
```powershell
cd C:\Users\Dave\story-so-far
.\.venv\Scripts\pytest.exe -v
```

For architecture, design decisions, database schemas, and the full API specification (including onboarding notes for contributors and AI agents):
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- [docs/API.md](docs/API.md)
