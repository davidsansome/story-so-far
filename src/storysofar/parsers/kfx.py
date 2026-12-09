"""Pure-Python DRM-free KFX / KFX-ZIP parser (zero external tools required).

Implements:
- Amazon Ion 1.0 binary decoder (BVM \\xe0\\x01\\x00\\xea)
- KFX container (`CONT`) & entity (`ENTY`) reader
- `.kfx-zip` multi-container archive reader with shared document symbol table
- DRM detection (`DRMION` header / non-zero `drm_scheme`)
- Assembly of metadata, cover image, TOC (`book_navigation`), reading orders,
  sections, storylines, and content text fragments into `ParsedBook`.
"""
from __future__ import annotations

import io
import re
import struct
import zipfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Optional

from storysofar.models import ParsedBook, ParsedChapter
from storysofar.parsers.filters import apply_chapter_filters


class KFXError(Exception):
    """Base error for KFX parsing failures."""


class KFXDRMError(KFXError):
    """Raised when a KFX file is DRM-encrypted."""


# ---------------------------------------------------------------------------
# Amazon Ion system symbols (1..9) + KFX YJ shared symbol table IDs
# ---------------------------------------------------------------------------

ION_SYSTEM_SYMBOLS: dict[int, str] = {
    1: "$ion",
    2: "$ion_1_0",
    3: "$ion_symbol_table",
    4: "name",
    5: "version",
    6: "imports",
    7: "symbols",
    8: "max_id",
    9: "$ion_shared_symbol_table",
}

# Exact Amazon KFX YJ shared symbol IDs for structure, metadata, navigation, and text
YJ_SYMBOLS: dict[int, str] = {
    141: "page_templates",
    143: "offset",
    145: "content",
    146: "content_list",
    155: "id",
    159: "type",
    164: "external_resource",
    165: "location",
    169: "reading_orders",
    170: "sections",
    174: "section_name",
    176: "story_name",
    178: "reading_order_name",
    180: "name",
    212: "toc",
    215: "landmarks",
    235: "nav_type",
    241: "representation",
    244: "label",
    246: "target_position",
    247: "entries",
    258: "metadata",
    259: "storyline",
    260: "section",
    269: "fragment",
    270: "container",
    271: "text",
    307: "value",
    389: "book_navigation",
    392: "nav_containers",
    393: "nav_unit",
    403: "index",
    409: "container_id",
    410: "compression_type",
    411: "drm_scheme",
    412: "chunk_size",
    413: "index_table_offset",
    414: "index_table_length",
    415: "doc_symbol_offset",
    416: "doc_symbol_length",
    417: "bcRawMedia",
    419: "container_entity_map",
    490: "book_metadata",
    491: "categorised_metadata",
    492: "key",
    495: "category",
    538: "document_data",
}


@dataclass(frozen=True)
class IonSymbol:
    sid: int
    name: str

    def __str__(self) -> str:
        return self.name


@dataclass(frozen=True)
class IonAnnotated:
    annotations: tuple[str, ...]
    value: Any


# ---------------------------------------------------------------------------
# Pure-Python Amazon Ion 1.0 Binary Reader
# ---------------------------------------------------------------------------

ION_BVM = b"\xe0\x01\x00\xea"


class IonBinaryReader:
    """Minimal, spec-compliant Amazon Ion 1.0 binary decoder."""

    def __init__(self, data: bytes, symbols: Optional[dict[int, str]] = None) -> None:
        self.data = data
        self.pos = 0
        self.length = len(data)
        self.symbols: dict[int, str] = dict(ION_SYSTEM_SYMBOLS)
        self.symbols.update(YJ_SYMBOLS)
        if symbols:
            self.symbols.update(symbols)
        self._next_local_id = max(self.symbols.keys(), default=9) + 1

    def resolve_symbol(self, sid: int) -> str:
        return self.symbols.get(sid, f"${sid}")

    def _read_byte(self) -> int:
        if self.pos >= self.length:
            raise KFXError("Unexpected EOF while reading Ion stream")
        b = self.data[self.pos]
        self.pos += 1
        return b

    def _read_bytes(self, n: int) -> bytes:
        if self.pos + n > self.length:
            raise KFXError("Unexpected EOF while reading Ion bytes")
        out = self.data[self.pos : self.pos + n]
        self.pos += n
        return out

    def _read_varuint(self) -> int:
        val = 0
        while True:
            b = self._read_byte()
            val = (val << 7) | (b & 0x7F)
            if b & 0x80:
                return val

    def _read_varint(self) -> int:
        b = self._read_byte()
        neg = bool(b & 0x40)
        val = b & 0x3F
        if not (b & 0x80):
            while True:
                b = self._read_byte()
                val = (val << 7) | (b & 0x7F)
                if b & 0x80:
                    break
        return -val if neg else val

    def _read_uint(self, n: int) -> int:
        if n == 0:
            return 0
        return int.from_bytes(self._read_bytes(n), "big", signed=False)

    def _read_length(self, low_nibble: int) -> Optional[int]:
        if low_nibble == 0xF:
            return None  # null value
        if low_nibble == 0xE:
            return self._read_varuint()
        return low_nibble

    def read_all(self) -> list[Any]:
        values: list[Any] = []
        while self.pos < self.length:
            if self.data[self.pos : self.pos + 4] == ION_BVM:
                self.pos += 4
                continue
            val = self._read_value()
            if val is _NOP_SENTINEL:
                continue
            if isinstance(val, IonAnnotated) and "$ion_symbol_table" in val.annotations:
                self._apply_local_symbol_table(val.value)
                continue
            values.append(val)
        return values

    def _apply_local_symbol_table(self, table: Any) -> None:
        if not isinstance(table, dict):
            return
        imports = table.get("imports")
        if isinstance(imports, list):
            max_import_id = 9
            for imp in imports:
                if isinstance(imp, dict):
                    m = imp.get("max_id")
                    if isinstance(m, int):
                        max_import_id += m
            self._next_local_id = max(self._next_local_id, max_import_id + 1)

        syms = table.get("symbols")
        if isinstance(syms, list):
            for s in syms:
                if isinstance(s, str):
                    self.symbols[self._next_local_id] = s
                self._next_local_id += 1

    def _read_value(self) -> Any:
        tb = self._read_byte()
        tid = (tb >> 4) & 0x0F
        ln = tb & 0x0F

        if tid == 0:  # null or NOP pad
            if ln == 0xF:
                return None
            pad_len = self._read_varuint() if ln == 0xE else ln
            self.pos += pad_len
            return _NOP_SENTINEL

        if tid == 1:  # bool
            if ln == 0xF:
                return None
            return ln == 1

        if tid == 2:  # positive int
            length = self._read_length(ln)
            return None if length is None else self._read_uint(length)

        if tid == 3:  # negative int
            length = self._read_length(ln)
            return None if length is None else -self._read_uint(length)

        if tid == 4:  # float
            length = self._read_length(ln)
            if length is None:
                return None
            if length == 0:
                return 0.0
            raw = self._read_bytes(length)
            if length == 4:
                return struct.unpack(">f", raw)[0]
            if length == 8:
                return struct.unpack(">d", raw)[0]
            return 0.0

        if tid == 5:  # decimal
            length = self._read_length(ln)
            if length is None:
                return None
            if length == 0:
                return 0.0
            end = self.pos + length
            exp = self._read_varint()
            rem = end - self.pos
            coeff = 0
            if rem > 0:
                raw = self._read_bytes(rem)
                neg = bool(raw[0] & 0x80)
                first = raw[0] & 0x7F
                coeff = first
                for b in raw[1:]:
                    coeff = (coeff << 8) | b
                if neg:
                    coeff = -coeff
            return coeff * (10.0 ** exp)

        if tid == 6:  # timestamp
            length = self._read_length(ln)
            if length is None:
                return None
            return self._read_bytes(length)

        if tid == 7:  # symbol
            length = self._read_length(ln)
            if length is None:
                return None
            sid = self._read_uint(length)
            return IonSymbol(sid=sid, name=self.resolve_symbol(sid))

        if tid == 8:  # string
            length = self._read_length(ln)
            if length is None:
                return None
            return self._read_bytes(length).decode("utf-8", errors="replace")

        if tid in (9, 10):  # clob / blob
            length = self._read_length(ln)
            if length is None:
                return None
            return self._read_bytes(length)

        if tid in (11, 12):  # list / sexp
            length = self._read_length(ln)
            if length is None:
                return None
            end = self.pos + length
            items: list[Any] = []
            while self.pos < end:
                v = self._read_value()
                if v is not _NOP_SENTINEL:
                    items.append(v)
            return items

        if tid == 13:  # struct
            if ln == 0xF:
                return None
            if ln == 1:
                length = self._read_varuint()
            else:
                length = self._read_length(ln)
                if length is None:
                    return None
            end = self.pos + length
            obj: dict[str, Any] = {}
            while self.pos < end:
                fid = self._read_varuint()
                val = self._read_value()
                if val is _NOP_SENTINEL:
                    continue
                fname = self.resolve_symbol(fid)
                if fname in obj:
                    existing = obj[fname]
                    if isinstance(existing, list):
                        existing.append(val)
                    else:
                        obj[fname] = [existing, val]
                else:
                    obj[fname] = val
            return obj

        if tid == 14:  # annotation wrapper
            length = self._read_length(ln)
            if length is None:
                return None
            end = self.pos + length
            annot_len = self._read_varuint()
            annot_end = self.pos + annot_len
            annots: list[str] = []
            while self.pos < annot_end:
                sid = self._read_varuint()
                annots.append(self.resolve_symbol(sid))
            val = self._read_value()
            self.pos = max(self.pos, end)
            return IonAnnotated(annotations=tuple(annots), value=val)

        raise KFXError(f"Unsupported Ion type id: {tid}")


_NOP_SENTINEL = object()


# ---------------------------------------------------------------------------
# KFX Container (`CONT`) Reader
# ---------------------------------------------------------------------------

def _unwrap_annotated(val: Any) -> tuple[tuple[str, ...], Any]:
    if isinstance(val, IonAnnotated):
        return val.annotations, val.value
    return (), val


def _sym_str(val: Any) -> str:
    if isinstance(val, IonSymbol):
        return val.name
    return str(val) if val is not None else ""


def _extract_doc_symbols(raw: bytes) -> dict[int, str]:
    """Extract document-local symbol table from a CONT container if present."""
    if not raw.startswith(b"CONT") or len(raw) < 18:
        return {}
    _magic, version, _header_len, info_offset, info_len = struct.unpack_from("<4sHIII", raw, 0)
    if version not in (1, 2):
        return {}
    info_vals = IonBinaryReader(raw[info_offset : info_offset + info_len]).read_all()
    if not info_vals:
        return {}
    _, info = _unwrap_annotated(info_vals[0])
    if not isinstance(info, dict):
        return {}
    doc_sym_off = int(info.get("doc_symbol_offset") or info.get("$415") or 0)
    doc_sym_len = int(info.get("doc_symbol_length") or info.get("$416") or 0)
    if doc_sym_len > 0 and doc_sym_off + doc_sym_len <= len(raw):
        sym_reader = IonBinaryReader(raw[doc_sym_off : doc_sym_off + doc_sym_len])
        sym_reader.read_all()
        return dict(sym_reader.symbols)
    return {}


def _parse_cont_bytes(
    raw: bytes, shared_symbols: Optional[dict[int, str]] = None
) -> list[tuple[str, str, Any]]:
    """Parse a single KFX `CONT` container into [(frag_type, frag_id, payload), ...]."""
    if raw.startswith(b"DRMION") or raw.startswith(b"\xeaDRMION"):
        raise KFXDRMError(
            "This KFX file is DRM-encrypted (DRMION). Please use a DRM-free KFX or EPUB file."
        )

    if not raw.startswith(b"CONT"):
        if raw.startswith(ION_BVM):
            reader = IonBinaryReader(raw, shared_symbols)
            out: list[tuple[str, str, Any]] = []
            for item in reader.read_all():
                annots, body = _unwrap_annotated(item)
                ftype = annots[0] if annots else "fragment"
                fid = _sym_str(body.get("id") or body.get("name")) if isinstance(body, dict) else ""
                out.append((ftype, fid, body))
            return out
        return []

    if len(raw) < 18:
        raise KFXError("KFX CONT header is truncated.")

    _magic, version, header_len, info_offset, info_len = struct.unpack_from("<4sHIII", raw, 0)
    if version not in (1, 2):
        raise KFXError(f"Unsupported KFX container version: {version}")

    info_bytes = raw[info_offset : info_offset + info_len]
    info_vals = IonBinaryReader(info_bytes).read_all()
    if not info_vals:
        raise KFXError("Missing KFX container_info Ion payload.")
    _, info = _unwrap_annotated(info_vals[0])
    if not isinstance(info, dict):
        raise KFXError("Invalid KFX container_info structure.")

    drm_scheme = info.get("drm_scheme") or info.get("$411") or 0
    if drm_scheme:
        raise KFXDRMError(
            "This KFX container uses DRM encryption. Please use a DRM-free KFX or EPUB file."
        )

    local_symbols: dict[int, str] = dict(shared_symbols or {})
    local_symbols.update(_extract_doc_symbols(raw))

    idx_off = int(info.get("index_table_offset") or info.get("$413") or 0)
    idx_len = int(info.get("index_table_length") or info.get("$414") or 0)

    fragments: list[tuple[str, str, Any]] = []
    if idx_len <= 0 or idx_off + idx_len > len(raw):
        return fragments

    resolver = IonBinaryReader(b"", local_symbols)
    entry_size = 24
    count = idx_len // entry_size
    for i in range(count):
        e_id_sid, e_type_sid, e_offset, e_length = struct.unpack_from(
            "<IIQQ", raw, idx_off + i * entry_size
        )
        abs_off = header_len + e_offset
        if abs_off + e_length > len(raw):
            continue
        chunk = raw[abs_off : abs_off + e_length]

        frag_type = resolver.resolve_symbol(e_type_sid)
        frag_id = resolver.resolve_symbol(e_id_sid)

        if chunk.startswith(b"ENTY"):
            if len(chunk) < 10:
                continue
            _emagic, _ever, enty_hdr_len = struct.unpack_from("<4sHI", chunk, 0)
            payload_bytes = chunk[enty_hdr_len:]
        else:
            payload_bytes = chunk

        if frag_type in ("bcRawMedia", "$417"):
            fragments.append((frag_type, frag_id, payload_bytes))
            continue

        if payload_bytes.startswith(ION_BVM):
            try:
                vals = IonBinaryReader(payload_bytes, local_symbols).read_all()
                for v in vals:
                    annots, body = _unwrap_annotated(v)
                    effective_type = annots[0] if annots else frag_type
                    fragments.append((effective_type, frag_id, body))
            except KFXError:
                continue

    return fragments


# ---------------------------------------------------------------------------
# High-Level KFX Fragment Assembly -> ParsedBook
# ---------------------------------------------------------------------------

def _extract_ordered_blocks(
    node: Any,
    content_map: dict[str, list[str]],
    out: list[tuple[Optional[str], str]],
    active_id: Optional[str] = None,
) -> None:
    """Recursively collect ordered (position_id, paragraph_text) pairs from a KFX storyline."""
    if node is None:
        return
    if isinstance(node, IonAnnotated):
        _extract_ordered_blocks(node.value, content_map, out, active_id)
        return
    if isinstance(node, str):
        cleaned = re.sub(r"\s+", " ", node).strip()
        if cleaned:
            out.append((active_id, cleaned))
        return
    if isinstance(node, list):
        for item in node:
            _extract_ordered_blocks(item, content_map, out, active_id)
        return
    if isinstance(node, dict):
        nid = node.get("id")
        if nid is None:
            nid = node.get("$155")
        cur_id = str(nid) if nid is not None else active_id

        content_val = node.get("content") or node.get("$145")
        if isinstance(content_val, str):
            cleaned = re.sub(r"\s+", " ", content_val).strip()
            if cleaned:
                out.append((cur_id, cleaned))
        elif isinstance(content_val, dict):
            cname = _sym_str(content_val.get("name") or content_val.get("$180"))
            cidx = content_val.get("index")
            if cidx is None:
                cidx = content_val.get("$403")
            if cname in content_map and isinstance(cidx, int) and 0 <= cidx < len(content_map[cname]):
                cleaned = re.sub(r"\s+", " ", content_map[cname][cidx]).strip()
                if cleaned:
                    out.append((cur_id, cleaned))

        txt = node.get("text") or node.get("$271")
        if isinstance(txt, str):
            cleaned = re.sub(r"\s+", " ", txt).strip()
            if cleaned:
                out.append((cur_id, cleaned))

        for key in ("content_list", "$146", "children"):
            if key in node:
                _extract_ordered_blocks(node[key], content_map, out, cur_id)


def _extract_toc_entries(
    nav_units: Any, part_title: Optional[str] = None
) -> dict[str, tuple[str, Optional[str]]]:
    """Map target position/section ID -> (toc_label, part_title)."""
    mapping: dict[str, tuple[str, Optional[str]]] = {}
    if not isinstance(nav_units, list):
        return mapping

    for unit in nav_units:
        _, u = _unwrap_annotated(unit)
        if not isinstance(u, dict):
            continue

        # Amazon KFX uses representation ($241) -> { label ($244): "Title" }
        rep = u.get("representation") or u.get("$241") or {}
        label = ""
        if isinstance(rep, dict):
            label = str(rep.get("label") or rep.get("$244") or "").strip()
        elif isinstance(rep, str):
            label = rep.strip()
        if not label and isinstance(u.get("label"), str):
            label = u["label"].strip()

        target = u.get("target_position") or u.get("$246")
        if isinstance(target, dict):
            tid_raw = target.get("id")
            if tid_raw is None:
                tid_raw = target.get("$155")
            tid = _sym_str(tid_raw) if tid_raw is not None else ""
            if tid and label and tid not in mapping:
                mapping[tid] = (label, part_title)

        children = u.get("entries") or u.get("$247")
        if isinstance(children, list) and children:
            child_map = _extract_toc_entries(children, part_title=label or part_title)
            for k, v in child_map.items():
                # Specific child entries take precedence over a parent Part sharing the same ID
                mapping[k] = v
    return mapping


def _extract_metadata(
    fragments: list[tuple[str, str, Any]], fallback_title: str
) -> dict[str, Any]:
    meta: dict[str, Any] = {
        "title": fallback_title,
        "author": "Unknown Author",
        "language": None,
        "description": None,
        "series_name": None,
        "series_order": None,
        "cover_id": None,
        "asin": None,
        "isbn": None,
    }
    authors: list[str] = []

    for ftype, _fid, body in fragments:
        if ftype not in ("book_metadata", "$490", "metadata", "$258") or not isinstance(body, dict):
            continue
        cats = body.get("categorised_metadata") or body.get("$491")
        if isinstance(cats, list):
            for cat in cats:
                _, cdict = _unwrap_annotated(cat)
                if not isinstance(cdict, dict):
                    continue
                entries = cdict.get("metadata") or cdict.get("$258") or []
                for entry in entries if isinstance(entries, list) else []:
                    _, edict = _unwrap_annotated(entry)
                    if not isinstance(edict, dict):
                        continue
                    k = str(edict.get("key") or edict.get("$492") or "").lower()
                    v = edict.get("value")
                    if v is None:
                        v = edict.get("$307")
                    if not v:
                        continue
                    v_str = str(v).strip()
                    if k == "title" and v_str:
                        meta["title"] = v_str
                    elif k == "author" and v_str:
                        authors.append(v_str)
                    elif k == "language" and v_str:
                        meta["language"] = v_str
                    elif k == "description" and v_str:
                        meta["description"] = v_str
                    elif k == "cover_image" and v_str:
                        meta["cover_id"] = v_str
                    elif k in ("asin", "content_id") and v_str and not meta["asin"]:
                        meta["asin"] = v_str.upper()
                    elif k == "isbn" and v_str and not meta["isbn"]:
                        meta["isbn"] = re.sub(r"[^0-9X]", "", v_str.upper())
                    elif k in ("series_name", "series") and v_str:
                        meta["series_name"] = v_str
                    elif k in ("series_position", "series_index"):
                        try:
                            meta["series_order"] = float(v_str)
                        except ValueError:
                            pass
        else:
            if isinstance(body.get("title"), str) and body["title"].strip():
                meta["title"] = body["title"].strip()
            if isinstance(body.get("author"), str) and body["author"].strip():
                authors.append(body["author"].strip())
            if isinstance(body.get("language"), str):
                meta["language"] = body["language"].strip()
            if isinstance(body.get("description"), str):
                meta["description"] = body["description"].strip()
            if isinstance(body.get("series_name"), str):
                meta["series_name"] = body["series_name"].strip()

    if authors:
        seen: set[str] = set()
        uniq = [a for a in authors if not (a in seen or seen.add(a))]
        meta["author"] = ", ".join(uniq)
    return meta


def parse_kfx(file_path: Path) -> ParsedBook:
    """Parse a DRM-free `.kfx` or `.kfx-zip` file purely in Python."""
    raw_bytes = file_path.read_bytes()

    if raw_bytes.startswith(b"DRMION") or raw_bytes.startswith(b"\xeaDRMION"):
        raise KFXDRMError(
            "This KFX file is DRM-encrypted (DRMION). Please use a DRM-free KFX or EPUB file."
        )

    member_blobs: list[bytes] = []
    if zipfile.is_zipfile(io.BytesIO(raw_bytes)):
        with zipfile.ZipFile(io.BytesIO(raw_bytes), "r") as zf:
            for info in zf.infolist():
                if info.is_dir():
                    continue
                b = zf.read(info.filename)
                if b.startswith(b"DRMION") or b.startswith(b"\xeaDRMION"):
                    raise KFXDRMError(
                        f"Archive member '{info.filename}' is DRM-encrypted (DRMION). "
                        "Please use a DRM-free KFX-ZIP or EPUB file."
                    )
                member_blobs.append(b)
    else:
        member_blobs.append(raw_bytes)

    # Pass 1: gather document-local symbol tables (e.g. from metadata.kfx) across all containers
    shared_symbols: dict[int, str] = {}
    for blob in member_blobs:
        shared_symbols.update(_extract_doc_symbols(blob))

    # Pass 2: decode all fragments using the shared document symbol table
    all_fragments: list[tuple[str, str, Any]] = []
    for blob in member_blobs:
        all_fragments.extend(_parse_cont_bytes(blob, shared_symbols))

    if not all_fragments:
        raise KFXError(
            "No readable KFX fragments found in this file. Ensure it is a valid DRM-free .kfx or .kfx-zip."
        )

    meta = _extract_metadata(all_fragments, fallback_title=file_path.stem)

    content_map: dict[str, list[str]] = {}
    storylines: dict[str, Any] = {}
    sections: dict[str, Any] = {}
    reading_order_sections: list[str] = []
    toc_map: dict[str, tuple[str, Optional[str]]] = {}
    raw_media: dict[str, bytes] = {}
    ext_resources: dict[str, str] = {}

    for ftype, fid, body in all_fragments:
        if ftype in ("content", "$145") and isinstance(body, dict):
            cname = _sym_str(body.get("name") or body.get("$180") or fid)
            clist = body.get("content_list") or body.get("$146") or []
            if isinstance(clist, list):
                content_map[cname] = [str(s) for s in clist if isinstance(s, str)]
        elif ftype in ("storyline", "$259") and isinstance(body, dict):
            sname = _sym_str(body.get("story_name") or body.get("$176") or fid)
            storylines[sname] = body
        elif ftype in ("section", "$260") and isinstance(body, dict):
            sec_name = _sym_str(body.get("section_name") or body.get("$174") or fid)
            sections[sec_name] = body
        elif ftype in ("document_data", "$538") and isinstance(body, dict):
            ros = body.get("reading_orders") or body.get("$169") or []
            if isinstance(ros, list):
                for ro in ros:
                    _, ro_dict = _unwrap_annotated(ro)
                    if isinstance(ro_dict, dict):
                        secs = ro_dict.get("sections") or ro_dict.get("$170") or []
                        for s in secs if isinstance(secs, list) else []:
                            reading_order_sections.append(_sym_str(s))
        elif ftype in ("book_navigation", "$389"):
            nav_roots = body if isinstance(body, list) else [body]
            for root in nav_roots:
                _, rdict = _unwrap_annotated(root)
                if not isinstance(rdict, dict):
                    continue
                nav_containers = rdict.get("nav_containers") or rdict.get("$392") or []
                for nc in nav_containers if isinstance(nav_containers, list) else []:
                    _, nc_dict = _unwrap_annotated(nc)
                    if not isinstance(nc_dict, dict):
                        continue
                    nav_type = _sym_str(nc_dict.get("nav_type") or nc_dict.get("$235"))
                    if nav_type in ("toc", "$212", ""):
                        entries = nc_dict.get("entries") or nc_dict.get("$247") or []
                        toc_map.update(_extract_toc_entries(entries))
        elif ftype in ("bcRawMedia", "$417") and isinstance(body, bytes):
            raw_media[fid] = body
        elif ftype in ("external_resource", "$164") and isinstance(body, dict):
            loc = _sym_str(body.get("location") or body.get("$165"))
            if loc:
                ext_resources[fid] = loc

    cover_bytes: Optional[bytes] = None
    cover_ext: Optional[str] = None
    if meta["cover_id"]:
        media_key = ext_resources.get(meta["cover_id"], meta["cover_id"])
        if media_key in raw_media:
            cover_bytes = raw_media[media_key]
            cover_ext = ".png" if cover_bytes.startswith(b"\x89PNG") else ".jpg"
    if cover_bytes is None and raw_media:
        # Fallback: pick the largest JPEG or PNG bcRawMedia asset (covers are standard JPEG/PNG)
        candidates = [
            b for b in raw_media.values()
            if b.startswith(b"\xff\xd8\xff") or b.startswith(b"\x89PNG")
        ]
        if candidates:
            cover_bytes = max(candidates, key=len)
            cover_ext = ".png" if cover_bytes.startswith(b"\x89PNG") else ".jpg"

    def _emit_chapters_from_blocks(
        blocks: list[tuple[Optional[str], str]],
        base_source_ref: str,
        section_default_toc: tuple[str, Optional[str]],
    ) -> None:
        nonlocal raw_idx
        if not blocks:
            return
        # Check if multiple distinct TOC entries appear inside this single section
        segments: list[tuple[str, Optional[str], list[str], str]] = []
        cur_title, cur_part = section_default_toc
        cur_ref = base_source_ref
        cur_paras: list[str] = []
        seen_toc_splits: set[str] = set()

        for pid, para in blocks:
            if pid and pid in toc_map and pid not in seen_toc_splits:
                seen_toc_splits.add(pid)
                toc_t, toc_p = toc_map[pid]
                if cur_paras:
                    segments.append((cur_title, cur_part, cur_paras, cur_ref))
                    cur_paras = []
                cur_title, cur_part = toc_t, toc_p
                cur_ref = f"{base_source_ref}#{pid}"
            cur_paras.append(para)

        if cur_paras:
            segments.append((cur_title, cur_part, cur_paras, cur_ref))

        for seg_title, seg_part, seg_paras, seg_ref in segments:
            text = "\n\n".join(seg_paras).strip()
            if not text:
                continue
            first_line = seg_paras[0] if seg_paras and len(seg_paras[0]) <= 120 else ""
            ch_title = seg_title or first_line or f"Section {raw_idx + 1}"
            raw_idx += 1
            chapters.append(
                ParsedChapter(
                    raw_index=raw_idx,
                    title=ch_title,
                    part_title=seg_part,
                    source_ref=seg_ref,
                    text=text,
                    word_count=len(text.split()),
                )
            )

    ordered_section_ids = reading_order_sections or list(sections.keys())
    chapters: list[ParsedChapter] = []
    raw_idx = 0

    if ordered_section_ids:
        for sec_id in ordered_section_ids:
            sec = sections.get(sec_id)
            if not sec:
                continue
            blocks: list[tuple[Optional[str], str]] = []
            sec_default_toc = toc_map.get(sec_id, ("", None))
            page_templates = sec.get("page_templates") or sec.get("$141") or []
            seen_stories: set[str] = set()
            for pt in page_templates if isinstance(page_templates, list) else []:
                _, pt_dict = _unwrap_annotated(pt)
                if not isinstance(pt_dict, dict):
                    continue
                pt_id = pt_dict.get("id")
                if pt_id is None:
                    pt_id = pt_dict.get("$155")
                if pt_id is not None and str(pt_id) in toc_map and not sec_default_toc[0]:
                    sec_default_toc = toc_map[str(pt_id)]
                story_name = _sym_str(pt_dict.get("story_name") or pt_dict.get("$176"))
                if story_name and story_name not in seen_stories and story_name in storylines:
                    seen_stories.add(story_name)
                    _extract_ordered_blocks(storylines[story_name], content_map, blocks)
            if not blocks:
                _extract_ordered_blocks(sec, content_map, blocks)

            _emit_chapters_from_blocks(blocks, f"kfx:section:{sec_id}", sec_default_toc)
    elif storylines:
        for sname, sbody in storylines.items():
            blocks = []
            _extract_ordered_blocks(sbody, content_map, blocks)
            _emit_chapters_from_blocks(blocks, f"kfx:storyline:{sname}", toc_map.get(sname, ("", None)))
    elif content_map:
        for cname, clist in content_map.items():
            text = "\n\n".join(s.strip() for s in clist if s.strip())
            if not text:
                continue
            raw_idx += 1
            chapters.append(
                ParsedChapter(
                    raw_index=raw_idx,
                    title=f"Section {raw_idx}",
                    source_ref=f"kfx:content:{cname}",
                    text=text,
                    word_count=len(text.split()),
                )
            )

    if not chapters:
        raise KFXError("Could not extract any readable chapter text from this KFX file.")

    apply_chapter_filters(chapters)

    return ParsedBook(
        title=meta["title"],
        author=meta["author"],
        series_name=meta["series_name"],
        series_order=meta["series_order"],
        language=meta["language"],
        description=meta["description"],
        isbn=meta["isbn"],
        asin=meta["asin"],
        source_format="kfx",
        cover_bytes=cover_bytes,
        cover_ext=cover_ext,
        chapters=chapters,
    )
