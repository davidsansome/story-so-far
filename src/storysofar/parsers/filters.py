from __future__ import annotations

import re
from typing import Optional

from storysofar.models import ParsedChapter


# Titles that almost always indicate non-story front/back matter or spoiler-prone appendices
_SKIP_TITLE_PATTERNS = [
    r"^cover(\s+page)?$",
    r"^title(\s+page)?$",
    r"^half[\s-]?title$",
    r"^copyright(\s+(page|notice))?$",
    r"^colophon$",
    r"^dedication$",
    r"^epigraph$",
    r"^(table\s+of\s+)?contents$",
    r"^toc$",
    r"^acknowledg(e)?ments?$",
    r"^about\s+the\s+author(s)?$",
    r"^about\s+the\s+publisher$",
    r"^about\s+the\s+book$",
    r"^begin\s+reading$",
    r"^gateway\s+introduction$",
    r"^enter\s+the\s+sf\s+gateway\b",
    r"^thanks\s+and\s+notes$",
    r"^also\s+by\b",
    r"^books\s+by\b",
    r"^other\s+books\b",
    r"^praise(\s+for\b.*)?$",
    r"^acclaim\s+for\b",
    r"^out\s+now$",
    r"^the\s+following\s+is\s+an\s+excerpt\b",
    r"^bibliography$",
    r"^index$",
    r"^glossary$",
    r"^appendix(\s+.*)?$",
    r"^appendices$",
    r"^endnotes$",
    r"^footnotes$",
    r"^notes$",
    r"^credits$",
    r"^permissions$",
    r"^excerpt\b",
    r"^preview\b",
    r"^sneak\s+peek\b",
    r"^newsletter\b",
    r"^discover\s+more\b",
    r"^teaser\b",
    r"^front\s*matter$",
    r"^back\s*matter$",
    r"^nav(igation)?$",
]

_SKIP_TITLE_RE = re.compile("|".join(_SKIP_TITLE_PATTERNS), re.IGNORECASE)

# Boilerplate body indicators for untitled or short front-matter pages
_COPYRIGHT_BODY_RE = re.compile(
    r"(all rights reserved|isbn[\s:-]*\d|library of congress|first edition|published by|copyright\s*©|\b©\s*\d{4})",
    re.IGNORECASE,
)


def classify_skip_reason(title: str, text: str, word_count: int) -> Optional[str]:
    """Return a skip reason if a section looks like front/back matter, else None."""
    clean_title = re.sub(r"\s+", " ", (title or "")).strip()

    if word_count < 25:
        return "Too short (<25 words)"

    if clean_title and _SKIP_TITLE_RE.match(clean_title):
        return f"Front/back matter title ({clean_title})"

    if word_count < 350 and _COPYRIGHT_BODY_RE.search(text[:1500]):
        # Avoid skipping an actual chapter that happens to quote a date
        if not re.match(r"^(chapter|prologue|epilogue|interlude|part|\d+)\b", clean_title, re.IGNORECASE):
            return "Copyright / publisher boilerplate"

    return None


def apply_chapter_filters(chapters: list[ParsedChapter]) -> list[ParsedChapter]:
    """Flag front/back matter chapters and assign 1-based story_index to story chapters."""
    story_idx = 0
    for ch in chapters:
        if not ch.is_skipped:
            reason = classify_skip_reason(ch.title, ch.text, ch.word_count)
            if reason:
                ch.is_skipped = True
                ch.skip_reason = reason
        if ch.is_skipped:
            ch.story_index = None
        else:
            story_idx += 1
            ch.story_index = story_idx
    return chapters
