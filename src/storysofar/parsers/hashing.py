"""KOReader-compatible partial_md5 hashing and title/author normalization."""
from __future__ import annotations

import hashlib
import re
from pathlib import Path
from typing import Optional


def koreader_partial_md5(file_path: Path) -> str:
    """Compute KOReader's exact `util.partialMD5(file)` checksum (Kosync compatible).

    Reads 1024-byte chunks at offsets `1024 << (2 * i)` for i in -1..10
    (i.e. 0, 1024, 4096, 16384, ..., 1073741824) while within file bounds.
    """
    md5 = hashlib.md5()
    step = 1024
    size = 1024
    with file_path.open("rb") as f:
        for i in range(-1, 11):
            offset = 0 if i == -1 else (step << (2 * i))
            f.seek(offset)
            chunk = f.read(size)
            if not chunk:
                break
            md5.update(chunk)
    return md5.hexdigest()


def normalize_title(title: Optional[str]) -> str:
    """Normalize a book title by stripping subtitles, parenthetical series tags, and punctuation."""
    if not title:
        return ""
    s = title.strip().lower()
    # Strip trailing parentheticals like "(The Expanse Book 3)" or "(Silo)"
    s = re.sub(r"\([^)]*\)", " ", s)
    # Drop subtitle after ':' or ' - ' if there's a substantial main title before it
    if ":" in s:
        head = s.split(":", 1)[0].strip()
        if len(head) >= 3:
            s = head
    s = re.sub(r"[^a-z0-9]+", " ", s).strip()
    # Strip leading articles
    s = re.sub(r"^(the|a|an)\s+", "", s)
    return s


def normalize_author(author: Optional[str]) -> str:
    """Normalize author names so 'Tchaikovsky, Adrian' matches 'Adrian Tchaikovsky'."""
    if not author:
        return ""
    s = author.strip().lower()
    # Handle "Last, First" -> "First Last"
    if "," in s:
        parts = [p.strip() for p in s.split(",", 1)]
        if len(parts) == 2 and parts[0] and parts[1]:
            s = f"{parts[1]} {parts[0]}"
    tokens = sorted(re.findall(r"[a-z0-9]+", s))
    return " ".join(tokens)


def clean_identifier(raw: Optional[str]) -> Optional[str]:
    if not raw:
        return None
    cleaned = re.sub(r"[^0-9A-Za-z]+", "", raw).upper()
    return cleaned if len(cleaned) >= 8 else None
