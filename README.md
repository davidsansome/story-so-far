# StorySoFar

A local, **zero-spoiler** ebook companion that pre-generates instant summaries of what has happened so far—overall plot, chapter-by-chapter recaps, and characters/objects (locations, factions, vessels, species, artifacts, etc.)—strictly up to the chapter you have reached, with **multi-book series continuity** and **portable sidecar export** for future e-reader plugins.

## Features
- **Formats:** DRM-free **EPUB** (`.epub`) and **KFX / KFX-ZIP** (`.kfx`, `.kfx-zip`) with pure-Python parsing (no external tools required).
- **Zero-Spoiler by Construction:** Rolling chapter-by-chapter state machine—future chapters never enter the prompt, and entity aliases/merges are snapshotted per chapter.
- **Multi-Book Series Continuity:** Chain Book 2's Chapter 0 state from Book 1's final state.
- **Pluggable AI Backends:**
  - **Ollama** (local HTTP API, structured JSON schema output)
  - **Claude Code CLI** (`claude -p --output-format json --json-schema ...`)
  - **Antigravity CLI** (`agy -p --output-format json --json-schema ...`)
- **Portable E-Reader Sidecar Export:** Export any book to a self-contained `.storysofar.json` or `.storysofar.sqlite` bundle.

## Quickstart

```powershell
# Activate the virtual environment
.\.venv\Scripts\Activate.ps1

# Run the local web app
uvicorn storysofar.app:app --reload --host 0.0.0.0 --port 8000
```

Then open http://localhost:8000 in your browser (or `http://<your-pc-ip>:8000` on your phone/tablet).

## Running Tests

```powershell
.\.venv\Scripts\pytest
```
