from __future__ import annotations

import json
import re
import shutil
import uuid
from pathlib import Path
from typing import Any, Optional

from fastapi import Depends, FastAPI, File, Form, Header, HTTPException, Query, Response, UploadFile
from fastapi.responses import FileResponse, HTMLResponse
from fastapi.staticfiles import StaticFiles
from pydantic import BaseModel

from storysofar import __version__
from storysofar.config import settings
from storysofar.db import Database
from storysofar.exporter import export_sidecar_json, export_sidecar_sqlite
from storysofar.parsers import KFXDRMError, KFXError, parse_ebook
from storysofar.parsers.hashing import koreader_partial_md5
from storysofar.pipeline import BookGenerationManager
from storysofar.providers import detect_providers

STATIC_DIR = Path(__file__).parent / "static"


class GenerateRequest(BaseModel):
    provider_name: Optional[str] = None
    model_name: Optional[str] = None


class ProgressRequest(BaseModel):
    completed_chapter: int


class SyncMatchRequest(BaseModel):
    partial_md5: Optional[str] = None
    title: Optional[str] = None
    author: Optional[str] = None
    asin: Optional[str] = None
    isbn: Optional[str] = None
    filename: Optional[str] = None


def _verify_sync_token(authorization: Optional[str] = Header(default=None)) -> None:
    expected = settings.api_token.strip()
    if not expected:
        return
    if not authorization or authorization.strip() != f"Bearer {expected}":
        raise HTTPException(status_code=401, detail="Invalid or missing StorySoFar API token.")


def _compute_book_etag(book: dict[str, Any]) -> str:
    return f'"{book["id"]}-{book.get("generated_chapters", 0)}-{book.get("updated_at", "")}"'


def create_app(db_path: Optional[Path] = None) -> FastAPI:
    settings.ensure_dirs()
    database = Database(db_path or settings.db_path)
    manager = BookGenerationManager(database)

    app = FastAPI(title="StorySoFar", version="0.1.0")
    app.state.db = database
    app.state.manager = manager

    app.mount("/static", StaticFiles(directory=str(STATIC_DIR)), name="static")
    app.mount("/covers", StaticFiles(directory=str(settings.covers_dir)), name="covers")

    @app.get("/", response_class=HTMLResponse)
    async def index() -> HTMLResponse:
        return HTMLResponse((STATIC_DIR / "index.html").read_text(encoding="utf-8"))

    @app.get("/api/providers")
    async def get_providers() -> dict[str, Any]:
        return {"providers": await detect_providers()}

    @app.get("/api/books")
    async def list_books() -> dict[str, Any]:
        books = database.list_books()
        for b in books:
            b["is_running"] = manager.is_running(b["id"])
        return {"books": books}

    @app.post("/api/books/upload")
    async def upload_book(
        file: UploadFile = File(...),
        provider_name: str = Form("ollama"),
        model_name: str = Form(""),
        previous_book_id: Optional[str] = Form(None),
        series_name: Optional[str] = Form(None),
        auto_start: bool = Form(True),
    ) -> dict[str, Any]:
        filename = file.filename or "upload.epub"
        lower = filename.lower()
        if not (lower.endswith(".epub") or lower.endswith(".kfx") or lower.endswith(".kfx-zip")):
            raise HTTPException(
                status_code=400,
                detail="Unsupported file type. Please upload an .epub, .kfx, or .kfx-zip file.",
            )

        safe_name = f"{uuid.uuid4().hex[:8]}_{re.sub(r'[^a-zA-Z0-9._-]', '_', filename)}"
        dest = settings.uploads_dir / safe_name
        with dest.open("wb") as out:
            shutil.copyfileobj(file.file, out)

        try:
            parsed = parse_ebook(dest, original_filename=filename)
        except KFXDRMError as exc:
            dest.unlink(missing_ok=True)
            raise HTTPException(status_code=422, detail=str(exc)) from exc
        except (KFXError, ValueError) as exc:
            dest.unlink(missing_ok=True)
            raise HTTPException(status_code=400, detail=str(exc)) from exc
        except Exception as exc:
            dest.unlink(missing_ok=True)
            raise HTTPException(status_code=400, detail=f"Failed to parse ebook: {exc}") from exc

        cover_rel: Optional[str] = None
        if parsed.cover_bytes:
            ext = parsed.cover_ext or ".jpg"
            cover_fname = f"{uuid.uuid4().hex[:10]}{ext}"
            (settings.covers_dir / cover_fname).write_bytes(parsed.cover_bytes)
            cover_rel = f"/covers/{cover_fname}"

        prev_id = previous_book_id.strip() if previous_book_id and previous_book_id.strip() else None
        if prev_id and not database.get_book(prev_id):
            raise HTTPException(status_code=404, detail="Selected previous book was not found.")

        ser_override = series_name.strip() if series_name and series_name.strip() else None

        file_hash = koreader_partial_md5(dest)

        book_id = database.create_book(
            parsed=parsed,
            source_filename=filename,
            provider_name=provider_name,
            model_name=model_name,
            cover_path=cover_rel,
            previous_book_id=prev_id,
            series_name_override=ser_override,
            partial_md5=file_hash,
        )

        if auto_start:
            manager.start(book_id, provider_name=provider_name, model_name=model_name)

        book = database.get_book(book_id)
        if book:
            book["is_running"] = manager.is_running(book_id)
        return {"book": book}

    @app.get("/api/books/{book_id}")
    async def get_book(book_id: str) -> dict[str, Any]:
        book = database.get_book(book_id)
        if not book:
            raise HTTPException(status_code=404, detail="Book not found")
        book["is_running"] = manager.is_running(book_id)
        chapters = database.get_all_chapters_meta(book_id)
        return {"book": book, "chapters": chapters}

    @app.delete("/api/books/{book_id}")
    async def delete_book(book_id: str) -> dict[str, Any]:
        if not database.get_book(book_id):
            raise HTTPException(status_code=404, detail="Book not found")
        manager.pause(book_id)
        database.delete_book(book_id)
        return {"deleted": True}

    @app.post("/api/books/{book_id}/generate")
    async def start_generation(book_id: str, req: GenerateRequest) -> dict[str, Any]:
        if not database.get_book(book_id):
            raise HTTPException(status_code=404, detail="Book not found")
        started = manager.start(
            book_id,
            provider_name=req.provider_name,
            model_name=req.model_name,
        )
        return {"started": started, "is_running": manager.is_running(book_id)}

    @app.post("/api/books/{book_id}/pause")
    async def pause_generation(book_id: str) -> dict[str, Any]:
        if not database.get_book(book_id):
            raise HTTPException(status_code=404, detail="Book not found")
        paused = manager.pause(book_id)
        return {"pause_requested": paused}

    @app.put("/api/books/{book_id}/progress")
    async def set_progress(book_id: str, req: ProgressRequest) -> dict[str, Any]:
        if not database.get_book(book_id):
            raise HTTPException(status_code=404, detail="Book not found")
        database.update_reading_progress(book_id, req.completed_chapter)
        return {"completed_chapter": max(0, req.completed_chapter)}

    @app.get("/api/books/{book_id}/summary")
    async def get_summary(
        book_id: str,
        up_to: Optional[int] = Query(None, ge=0),
    ) -> dict[str, Any]:
        book = database.get_book(book_id)
        if not book:
            raise HTTPException(status_code=404, detail="Book not found")

        target = int(book["current_chapter_completed"]) if up_to is None else up_to
        latest_gen = database.get_latest_generated_story_index(book_id)
        effective = min(target, latest_gen)

        snap = database.get_chapter_snapshot(book_id, effective) if effective >= 0 else None
        recaps = database.get_chapter_recaps_up_to(book_id, effective) if effective > 0 else []
        story_beats: list[dict[str, Any]] = []
        if snap and snap.get("story_beats_json"):
            try:
                story_beats = json.loads(snap["story_beats_json"] or "[]")
            except json.JSONDecodeError:
                story_beats = []

        return {
            "requested_up_to": target,
            "effective_up_to": effective,
            "latest_generated": latest_gen,
            "story_so_far": snap["story_so_far"] if snap else "",
            "story_beats": story_beats,
            "prior_series_summary": snap["prior_series_summary"] if snap else None,
            "chapter_recaps": recaps,
        }

    @app.get("/api/books/{book_id}/entities")
    async def list_entities(
        book_id: str,
        up_to: Optional[int] = Query(None, ge=0),
        include_minor: bool = Query(False),
        category: Optional[str] = Query(None),
        q: Optional[str] = Query(None),
    ) -> dict[str, Any]:
        book = database.get_book(book_id)
        if not book:
            raise HTTPException(status_code=404, detail="Book not found")

        target = int(book["current_chapter_completed"]) if up_to is None else up_to
        latest_gen = database.get_latest_generated_story_index(book_id)
        effective = min(target, latest_gen)

        all_at_point = database.get_entities_at_chapter(book_id, effective, include_minor=True)
        categories = sorted({e.category for e in all_at_point})
        minor_count = sum(1 for e in all_at_point if e.prominence == "Minor")

        filtered = database.get_entities_at_chapter(
            book_id,
            effective,
            include_minor=include_minor,
            category=category,
            query=q,
        )
        return {
            "effective_up_to": effective,
            "categories": categories,
            "minor_count": minor_count,
            "entities": [e.model_dump() for e in filtered],
        }

    @app.get("/api/books/{book_id}/entities/{entity_id}")
    async def get_entity_detail(
        book_id: str,
        entity_id: str,
        up_to: Optional[int] = Query(None, ge=0),
    ) -> dict[str, Any]:
        book = database.get_book(book_id)
        if not book:
            raise HTTPException(status_code=404, detail="Book not found")

        target = int(book["current_chapter_completed"]) if up_to is None else up_to
        latest_gen = database.get_latest_generated_story_index(book_id)
        effective = min(target, latest_gen)

        detail = database.get_entity_detail_at_chapter(book_id, entity_id, effective)
        if not detail:
            raise HTTPException(
                status_code=404,
                detail="Entity not found or not yet introduced by this chapter.",
            )
        return {"entity": detail.model_dump()}

    @app.get("/api/books/{book_id}/export")
    async def export_book(
        book_id: str,
        format: str = Query("json", pattern="^(json|sqlite)$"),
    ) -> FileResponse:
        book = database.get_book(book_id)
        if not book:
            raise HTTPException(status_code=404, detail="Book not found")

        slug = re.sub(r"[^a-zA-Z0-9_-]+", "_", book["title"]).strip("_")[:50] or book_id
        if format == "sqlite":
            out = settings.exports_dir / f"{slug}.storysofar.sqlite"
            export_sidecar_sqlite(database, book_id, out)
            return FileResponse(
                path=str(out),
                filename=out.name,
                media_type="application/x-sqlite3",
            )
        out = settings.exports_dir / f"{slug}.storysofar.json"
        export_sidecar_json(database, book_id, out)
        return FileResponse(
            path=str(out),
            filename=out.name,
            media_type="application/json",
        )

    # ------------------------------------------------------------------
    # KOReader Auto-Sync API (/api/sync/*)
    # ------------------------------------------------------------------

    @app.get("/api/sync/ping", dependencies=[Depends(_verify_sync_token)])
    async def sync_ping() -> dict[str, Any]:
        return {"ok": True, "service": "storysofar", "version": __version__}

    @app.get("/api/sync/books", dependencies=[Depends(_verify_sync_token)])
    async def sync_list_books() -> dict[str, Any]:
        books = database.list_books()
        return {
            "books": [
                {
                    "id": b["id"],
                    "title": b["title"],
                    "author": b["author"],
                    "series_name": b.get("series_name"),
                    "series_order": b.get("series_order"),
                    "generated_chapters": b.get("generated_chapters", 0),
                    "total_story_chapters": b.get("total_story_chapters", 0),
                    "updated_at": b.get("updated_at"),
                    "etag": _compute_book_etag(b),
                }
                for b in books
            ]
        }

    @app.post("/api/sync/match", dependencies=[Depends(_verify_sync_token)])
    async def sync_match(req: SyncMatchRequest) -> dict[str, Any]:
        res = database.match_book(
            partial_md5=req.partial_md5,
            title=req.title,
            author=req.author,
            asin=req.asin,
            isbn=req.isbn,
            filename=req.filename,
        )

        def _slim(b: Optional[dict[str, Any]]) -> Optional[dict[str, Any]]:
            if not b:
                return None
            return {
                "id": b["id"],
                "title": b["title"],
                "author": b["author"],
                "generated_chapters": b.get("generated_chapters", 0),
                "total_story_chapters": b.get("total_story_chapters", 0),
                "updated_at": b.get("updated_at"),
                "etag": _compute_book_etag(b),
            }

        return {
            "match": _slim(res["match"]),
            "confidence": res["confidence"],
            "candidates": [_slim(c) for c in res["candidates"]],
        }

    @app.get("/api/sync/books/{book_id}/status", dependencies=[Depends(_verify_sync_token)])
    async def sync_book_status(book_id: str) -> dict[str, Any]:
        book = database.get_book(book_id)
        if not book:
            raise HTTPException(status_code=404, detail="Book not found")
        return {
            "id": book["id"],
            "title": book["title"],
            "generated_chapters": book.get("generated_chapters", 0),
            "total_story_chapters": book.get("total_story_chapters", 0),
            "status": book["status"],
            "updated_at": book["updated_at"],
            "etag": _compute_book_etag(book),
        }

    @app.get("/api/sync/books/{book_id}/sidecar", dependencies=[Depends(_verify_sync_token)])
    async def sync_download_sidecar(
        book_id: str,
        format: str = Query("sqlite", pattern="^(json|sqlite)$"),
        if_none_match: Optional[str] = Header(default=None),
    ) -> Response:
        book = database.get_book(book_id)
        if not book:
            raise HTTPException(status_code=404, detail="Book not found")

        etag = _compute_book_etag(book)
        if if_none_match and if_none_match.strip() == etag:
            return Response(status_code=304, headers={"ETag": etag})

        slug = re.sub(r"[^a-zA-Z0-9_-]+", "_", book["title"]).strip("_")[:50] or book_id
        if format == "json":
            out = settings.exports_dir / f"{slug}.storysofar.json"
            export_sidecar_json(database, book_id, out)
            return FileResponse(
                path=str(out),
                filename=out.name,
                media_type="application/json",
                headers={"ETag": etag},
            )
        out = settings.exports_dir / f"{slug}.storysofar.sqlite"
        export_sidecar_sqlite(database, book_id, out)
        return FileResponse(
            path=str(out),
            filename=out.name,
            media_type="application/x-sqlite3",
            headers={"ETag": etag},
        )

    return app


app = create_app()
