from __future__ import annotations

from pathlib import Path

from storysofar.models import ParsedBook
from storysofar.parsers.epub import parse_epub
from storysofar.parsers.kfx import KFXDRMError, KFXError, parse_kfx

SUPPORTED_EXTENSIONS = {".epub", ".kfx", ".kfx-zip"}


def parse_ebook(file_path: Path, original_filename: str | None = None) -> ParsedBook:
    """Dispatch ebook parsing by file extension (.epub, .kfx, .kfx-zip)."""
    name = (original_filename or file_path.name).lower()
    if name.endswith(".epub"):
        return parse_epub(file_path)
    if name.endswith(".kfx") or name.endswith(".kfx-zip"):
        return parse_kfx(file_path)
    raise ValueError(
        f"Unsupported ebook format for '{original_filename or file_path.name}'. "
        "Supported formats: .epub, .kfx, .kfx-zip"
    )


__all__ = ["parse_ebook", "parse_epub", "parse_kfx", "KFXError", "KFXDRMError", "SUPPORTED_EXTENSIONS"]
