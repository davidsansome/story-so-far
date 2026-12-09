from __future__ import annotations

import re
import warnings
from pathlib import Path
from typing import Any, Optional

from bs4 import BeautifulSoup, XMLParsedAsHTMLWarning
import ebooklib
from ebooklib import epub

from storysofar.models import ParsedBook, ParsedChapter
from storysofar.parsers.filters import apply_chapter_filters

warnings.filterwarnings("ignore", category=XMLParsedAsHTMLWarning)


def _clean_href(href: str) -> str:
    return href.split("#", 1)[0].lstrip("./")


def _extract_toc_map(
    toc: Any, current_part: Optional[str] = None
) -> dict[str, tuple[str, Optional[str]]]:
    """Map normalized spine href -> (chapter_title, part_title)."""
    mapping: dict[str, tuple[str, Optional[str]]] = {}
    if not toc:
        return mapping

    items = toc if isinstance(toc, (list, tuple)) else [toc]
    for item in items:
        if isinstance(item, epub.Link):
            href = _clean_href(item.href)
            if href and href not in mapping:
                mapping[href] = (item.title.strip() if item.title else "", current_part)
        elif isinstance(item, tuple) and len(item) == 2:
            section, children = item
            sec_title = getattr(section, "title", None)
            sec_href = getattr(section, "href", None)
            part_name = sec_title.strip() if sec_title else current_part
            if sec_href:
                href = _clean_href(sec_href)
                if href and href not in mapping:
                    mapping[href] = (part_name or "", current_part)
            child_map = _extract_toc_map(children, current_part=part_name)
            for k, v in child_map.items():
                # Specific child chapter entries take precedence over a parent Part sharing the same href
                mapping[k] = v
    return mapping


def _extract_series_metadata(book: epub.EpubBook) -> tuple[Optional[str], Optional[float]]:
    """Extract series name & index from Calibre or EPUB3 belongs-to-collection metadata."""
    series_name: Optional[str] = None
    series_order: Optional[float] = None

    opf_meta = book.metadata.get("http://www.idpf.org/2007/opf", {})
    for meta_key, values in opf_meta.items():
        for val, attrs in values:
            attrs = attrs or {}
            name_attr = attrs.get("name", "")
            prop_attr = attrs.get("property", "")
            if name_attr == "calibre:series":
                series_name = attrs.get("content") or val
            elif name_attr == "calibre:series_index":
                raw = attrs.get("content") or val
                try:
                    series_order = float(raw)
                except (TypeError, ValueError):
                    pass
            elif prop_attr == "belongs-to-collection" and val:
                series_name = str(val).strip()
            elif prop_attr == "group-position" and val:
                try:
                    series_order = float(val)
                except (TypeError, ValueError):
                    pass

    return (series_name.strip() if series_name else None), series_order


def _extract_cover(book: epub.EpubBook) -> tuple[Optional[bytes], Optional[str]]:
    """Try to locate cover image bytes and extension."""
    for item in book.get_items_of_type(ebooklib.ITEM_COVER):
        ext = Path(item.get_name()).suffix.lower() or ".jpg"
        return item.get_content(), ext

    for item in book.get_items_of_type(ebooklib.ITEM_IMAGE):
        name = item.get_name().lower()
        if "cover" in name:
            ext = Path(name).suffix.lower() or ".jpg"
            return item.get_content(), ext

    return None, None


def _html_to_text_and_heading(html_bytes: bytes) -> tuple[str, Optional[str]]:
    soup = BeautifulSoup(html_bytes, "lxml")

    # Remove non-readable elements
    for tag in soup(["script", "style", "svg", "nav"]):
        tag.decompose()

    # Inline footnote asides cleanly in parentheses rather than dropping or mangling them
    for aside in soup.find_all("aside"):
        aside_text = aside.get_text(" ", strip=True)
        if aside_text:
            aside.replace_with(f" [Note: {aside_text}] ")
        else:
            aside.decompose()

    heading: Optional[str] = None
    for h_tag in ("h1", "h2", "h3"):
        found = soup.find(h_tag)
        if found:
            candidate = re.sub(r"\s+", " ", found.get_text(" ", strip=True)).strip()
            if candidate and len(candidate) <= 160:
                heading = candidate
                break

    paragraphs: list[str] = []
    block_tags = soup.find_all(["p", "h1", "h2", "h3", "h4", "blockquote", "li"])
    if block_tags:
        for blk in block_tags:
            txt = re.sub(r"\s+", " ", blk.get_text(" ", strip=True)).strip()
            if txt:
                paragraphs.append(txt)
        text = "\n\n".join(paragraphs)
    else:
        text = re.sub(r"\n{3,}", "\n\n", soup.get_text("\n", strip=True)).strip()

    return text, heading


def parse_epub(file_path: Path) -> ParsedBook:
    """Parse a DRM-free EPUB into a normalized ParsedBook with chapters and metadata."""
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        book = epub.read_epub(str(file_path), options={"ignore_ncx": False})

    # Book metadata
    title_meta = book.get_metadata("DC", "title")
    title = title_meta[0][0].strip() if title_meta and title_meta[0][0] else file_path.stem

    creator_meta = book.get_metadata("DC", "creator")
    author = (
        ", ".join(c[0].strip() for c in creator_meta if c and c[0])
        if creator_meta
        else "Unknown Author"
    )

    lang_meta = book.get_metadata("DC", "language")
    language = lang_meta[0][0].strip() if lang_meta and lang_meta[0][0] else None

    desc_meta = book.get_metadata("DC", "description")
    description = desc_meta[0][0].strip() if desc_meta and desc_meta[0][0] else None

    isbn: Optional[str] = None
    asin: Optional[str] = None
    for val, attrs in book.get_metadata("DC", "identifier") or []:
        raw_id = str(val or "").strip()
        scheme = str((attrs or {}).get("scheme", "")).lower()
        if not raw_id:
            continue
        if "isbn" in scheme or re.search(r"\b97[89][\d-]{10,}\b", raw_id):
            m = re.search(r"(97[89][\d-]{10,}|[\d-]{10,})", raw_id)
            if m and not isbn:
                isbn = re.sub(r"[^0-9X]", "", m.group(1).upper())
        elif "asin" in scheme or re.fullmatch(r"B0[0-9A-Z]{8}", raw_id.upper()):
            asin = raw_id.upper()

    series_name, series_order = _extract_series_metadata(book)
    cover_bytes, cover_ext = _extract_cover(book)
    toc_map = _extract_toc_map(book.toc)

    # Walk spine in reading order
    chapters: list[ParsedChapter] = []
    raw_idx = 0
    seen_ids: set[str] = set()

    for spine_entry in book.spine:
        item_id = spine_entry[0] if isinstance(spine_entry, tuple) else spine_entry
        if item_id in seen_ids:
            continue
        seen_ids.add(item_id)
        item = book.get_item_with_id(item_id)
        if item is None or item.get_type() != ebooklib.ITEM_DOCUMENT:
            continue

        href = _clean_href(item.get_name())
        text, heading = _html_to_text_and_heading(item.get_content())
        word_count = len(text.split())

        toc_title, part_title = toc_map.get(href, ("", None))
        ch_title = toc_title or heading or f"Section {raw_idx + 1}"

        raw_idx += 1
        chapters.append(
            ParsedChapter(
                raw_index=raw_idx,
                title=ch_title,
                part_title=part_title,
                source_ref=href,
                text=text,
                word_count=word_count,
            )
        )

    apply_chapter_filters(chapters)

    return ParsedBook(
        title=title,
        author=author,
        series_name=series_name,
        series_order=series_order,
        language=language,
        description=description,
        isbn=isbn,
        asin=asin,
        source_format="epub",
        cover_bytes=cover_bytes,
        cover_ext=cover_ext,
        chapters=chapters,
    )
