from __future__ import annotations

import struct
import zipfile
from pathlib import Path

from ebooklib import epub
import pytest

from storysofar.parsers import KFXDRMError, parse_ebook
from storysofar.parsers.kfx import ION_BVM


# ---------------------------------------------------------------------------
# Helpers to synthesize a valid EPUB and a valid binary Ion KFX / KFX-ZIP
# ---------------------------------------------------------------------------

def make_sample_epub(path: Path) -> Path:
    book = epub.EpubBook()
    book.set_identifier("id-test-001")
    book.set_title("Starlight Drift")
    book.set_language("en")
    book.add_author("Ada Lovelace")
    book.add_metadata(None, "meta", "", {"name": "calibre:series", "content": "Orbital Chronicles"})
    book.add_metadata(None, "meta", "", {"name": "calibre:series_index", "content": "1"})

    # Cover image (1x1 PNG)
    png_bytes = (
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01"
        b"\x08\x02\x00\x00\x00\x90wS\xde\x00\x00\x00\x0cIDATx\x9cc\xf8\x0f\x00"
        b"\x00\x01\x01\x00\x05\x18\xd8N\x00\x00\x00\x00IEND\xaeB`\x82"
    )
    book.set_cover("cover.png", png_bytes)

    c_copy = epub.EpubHtml(title="Copyright", file_name="copyright.xhtml", lang="en")
    c_copy.content = (
        "<html><body><h1>Copyright</h1>"
        "<p>Copyright © 2026 Stellar Press. All rights reserved. ISBN 978-0-00-000000-0.</p>"
        "</body></html>"
    )

    c1 = epub.EpubHtml(title="The Signal", file_name="ch1.xhtml", lang="en")
    c1.content = (
        "<html><body><h1>Chapter 1: The Signal</h1>"
        + "<p>Captain Elena Vance stood on the bridge of the starship Meridian listening to a strange pulse from Europa Station. "
        "A hooded stranger boarded at the last airlock before departure and vanished into the lower decks.</p>" * 4
        + "</body></html>"
    )

    c2 = epub.EpubHtml(title="Europa Orbit", file_name="ch2.xhtml", lang="en")
    c2.content = (
        "<html><body><h1>Chapter 2: Europa Orbit</h1>"
        + "<p>The Meridian reached Europa Station under heavy patrol by the Helion Syndicate. "
        "Elena discovered the stranger was carrying an encrypted core from the vanished colony on Ganymede.</p>" * 4
        + "</body></html>"
    )

    c_about = epub.EpubHtml(title="About the Author", file_name="about.xhtml", lang="en")
    c_about.content = (
        "<html><body><h1>About the Author</h1>"
        + "<p>Ada Lovelace writes science fiction from Melbourne and loves tea and orbital mechanics.</p>" * 3
        + "</body></html>"
    )

    for c in (c_copy, c1, c2, c_about):
        book.add_item(c)

    book.toc = (
        epub.Link("copyright.xhtml", "Copyright", "copy"),
        (
            epub.Section("Part I: Departure"),
            (
                epub.Link("ch1.xhtml", "The Signal", "ch1"),
                epub.Link("ch2.xhtml", "Europa Orbit", "ch2"),
            ),
        ),
        epub.Link("about.xhtml", "About the Author", "about"),
    )
    book.add_item(epub.EpubNcx())
    book.add_item(epub.EpubNav())
    book.spine = [c_copy, c1, c2, c_about]
    epub.write_epub(str(path), book)
    return path


# Minimal Amazon Ion 1.0 binary encoder for synthetic KFX tests
def _enc_varuint(n: int) -> bytes:
    parts = [n & 0x7F]
    n >>= 7
    while n:
        parts.append(n & 0x7F)
        n >>= 7
    parts.reverse()
    parts[-1] |= 0x80
    return bytes(parts)


def _enc_tlv(tid: int, payload: bytes) -> bytes:
    ln = len(payload)
    if ln < 14:
        return bytes([(tid << 4) | ln]) + payload
    return bytes([(tid << 4) | 0xE]) + _enc_varuint(ln) + payload


def _enc_int(n: int) -> bytes:
    if n == 0:
        return bytes([0x20])
    raw = n.to_bytes((n.bit_length() + 7) // 8, "big")
    return _enc_tlv(2, raw)


def _enc_sym(sid: int) -> bytes:
    raw = sid.to_bytes(max(1, (sid.bit_length() + 7) // 8), "big")
    return _enc_tlv(7, raw)


def _enc_str(s: str) -> bytes:
    return _enc_tlv(8, s.encode("utf-8"))


def _enc_list(items: list[bytes]) -> bytes:
    return _enc_tlv(11, b"".join(items))


def _enc_struct(fields: list[tuple[int, bytes]]) -> bytes:
    body = b"".join(_enc_varuint(fid) + val for fid, val in fields)
    return _enc_tlv(13, body)


def _enc_annot(annot_sids: list[int], val: bytes) -> bytes:
    ab = b"".join(_enc_varuint(s) for s in annot_sids)
    inner = _enc_varuint(len(ab)) + ab + val
    return _enc_tlv(14, inner)


def make_sample_kfx_bytes() -> bytes:
    # Local symbol table starts at ID 609 (after YJ_SYMBOLS max 608)
    # 609 = "sec_1", 610 = "story_1", 611 = "cnt_1"
    # Frag 1: book_metadata ($490)
    meta_frag = ION_BVM + _enc_annot(
        [490],
        _enc_struct(
            [
                (
                    491,
                    _enc_list(
                        [
                            _enc_struct(
                                [
                                    (
                                        258,
                                        _enc_list(
                                            [
                                                _enc_struct([(492, _enc_str("title")), (307, _enc_str("KFX Test Novel"))]),
                                                _enc_struct([(492, _enc_str("author")), (307, _enc_str("Jane Doe"))]),
                                                _enc_struct([(492, _enc_str("series_name")), (307, _enc_str("KFX Saga"))]),
                                            ]
                                        ),
                                    )
                                ]
                            )
                        ]
                    ),
                )
            ]
        ),
    )

    # Frag 2: content ($145)
    ch1_text = (
        "Commander Lin stared out across the rings of Saturn from the observatory deck. "
        "The courier vessel Sparrow had arrived three hours ahead of schedule with an urgent cipher."
    ) * 3
    content_frag = ION_BVM + _enc_annot(
        [145],
        _enc_struct(
            [
                (180, _enc_str("cnt_1")),
                (146, _enc_list([_enc_str("Chapter 1: Saturn Rings"), _enc_str(ch1_text)])),
            ]
        ),
    )

    # Frag 3: storyline ($259)
    story_frag = ION_BVM + _enc_annot(
        [259],
        _enc_struct(
            [
                (176, _enc_str("story_1")),
                (
                    146,
                    _enc_list(
                        [
                            _enc_struct([(145, _enc_struct([(180, _enc_str("cnt_1")), (403, _enc_int(0))]))]),
                            _enc_struct([(145, _enc_str(ch1_text))]),
                        ]
                    ),
                ),
            ]
        ),
    )

    # Frag 4: section ($260)
    section_frag = ION_BVM + _enc_annot(
        [260],
        _enc_struct(
            [
                (174, _enc_str("sec_1")),
                (141, _enc_list([_enc_struct([(176, _enc_str("story_1"))])])),
            ]
        ),
    )

    # Frag 5: document_data ($538)
    doc_frag = ION_BVM + _enc_annot(
        [538],
        _enc_struct([(169, _enc_list([_enc_struct([(170, _enc_list([_enc_str("sec_1")]))])]))]),
    )

    # Frag 6: book_navigation ($389)
    nav_frag = ION_BVM + _enc_annot(
        [389],
        _enc_struct(
            [
                (
                    392,
                    _enc_list(
                        [
                            _enc_struct(
                                [
                                    (235, _enc_sym(212)),
                                    (
                                        247,
                                        _enc_list(
                                            [
                                                _enc_struct(
                                                    [
                                                        (241, _enc_struct([(244, _enc_str("Chapter 1: Saturn Rings"))])),
                                                        (246, _enc_struct([(155, _enc_str("sec_1"))])),
                                                    ]
                                                )
                                            ]
                                        ),
                                    ),
                                ]
                            )
                        ]
                    ),
                )
            ]
        ),
    )

    frags = [
        (490, 490, meta_frag),
        (145, 145, content_frag),
        (259, 259, story_frag),
        (260, 260, section_frag),
        (538, 538, doc_frag),
        (389, 389, nav_frag),
    ]

    # Wrap each fragment in an ENTY envelope
    enty_blobs: list[tuple[int, int, bytes]] = []
    for eid, etype, payload in frags:
        enty = struct.pack("<4sHI", b"ENTY", 1, 10) + payload
        enty_blobs.append((eid, etype, enty))

    # Build index table and entity data
    idx_entries = []
    entity_stream = bytearray()
    for eid, etype, blob in enty_blobs:
        off = len(entity_stream)
        entity_stream.extend(blob)
        idx_entries.append(struct.pack("<IIQQ", eid, etype, off, len(blob)))
    index_table = b"".join(idx_entries)

    # Build container_info
    info_offset = 18
    # Two-pass size calculation for container_info
    def build_info(idx_off: int) -> bytes:
        return ION_BVM + _enc_struct(
            [
                (411, _enc_int(0)),  # drm_scheme = 0
                (413, _enc_int(idx_off)),
                (414, _enc_int(len(index_table))),
            ]
        )

    probe = build_info(9999)
    idx_offset = info_offset + len(probe)
    info_bytes = build_info(idx_offset)
    # Recompute exact index_table offset
    idx_offset = info_offset + len(info_bytes)
    info_bytes = build_info(idx_offset)
    header_len = idx_offset + len(index_table)

    header = struct.pack("<4sHIII", b"CONT", 2, header_len, info_offset, len(info_bytes))
    return header + info_bytes + index_table + bytes(entity_stream)


# ---------------------------------------------------------------------------
# Tests
# ---------------------------------------------------------------------------

def test_parse_epub_metadata_hierarchy_and_filters(tmp_path: Path) -> None:
    epub_path = make_sample_epub(tmp_path / "starlight.epub")
    parsed = parse_ebook(epub_path)

    assert parsed.source_format == "epub"
    assert parsed.title == "Starlight Drift"
    assert parsed.author == "Ada Lovelace"
    assert parsed.series_name == "Orbital Chronicles"
    assert parsed.series_order == 1.0
    assert parsed.cover_bytes is not None

    story_chapters = [c for c in parsed.chapters if not c.is_skipped]
    skipped_chapters = [c for c in parsed.chapters if c.is_skipped]

    assert len(story_chapters) == 2
    assert len(skipped_chapters) == 2
    assert story_chapters[0].title == "The Signal"
    assert story_chapters[0].part_title == "Part I: Departure"
    assert story_chapters[0].source_ref == "ch1.xhtml"
    assert story_chapters[0].story_index == 1
    assert story_chapters[1].story_index == 2


def test_parse_kfx_and_kfx_zip_pure_python(tmp_path: Path) -> None:
    kfx_bytes = make_sample_kfx_bytes()

    # Direct .kfx
    kfx_path = tmp_path / "novel.kfx"
    kfx_path.write_bytes(kfx_bytes)
    parsed = parse_ebook(kfx_path)
    assert parsed.source_format == "kfx"
    assert parsed.title == "KFX Test Novel"
    assert parsed.author == "Jane Doe"
    assert parsed.series_name == "KFX Saga"
    story = [c for c in parsed.chapters if not c.is_skipped]
    assert len(story) == 1
    assert story[0].title == "Chapter 1: Saturn Rings"
    assert "Commander Lin" in story[0].text
    assert story[0].source_ref == "kfx:section:sec_1"

    # Packaged .kfx-zip
    zip_path = tmp_path / "novel.kfx-zip"
    with zipfile.ZipFile(zip_path, "w") as zf:
        zf.writestr("book.kfx", kfx_bytes)
    parsed_zip = parse_ebook(zip_path)
    assert parsed_zip.title == "KFX Test Novel"
    assert len([c for c in parsed_zip.chapters if not c.is_skipped]) == 1


def test_kfx_drm_detection(tmp_path: Path) -> None:
    drm_path = tmp_path / "locked.kfx"
    drm_path.write_bytes(b"DRMION\x00\x01fake-encrypted-payload")
    with pytest.raises(KFXDRMError):
        parse_ebook(drm_path)
