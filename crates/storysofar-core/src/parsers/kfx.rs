//! Pure-Rust DRM-free KFX / KFX-ZIP parser (zero external tools required).
//!
//! Implements:
//! - Amazon Ion 1.0 binary decoder (BVM `\xe0\x01\x00\xea`)
//! - KFX container (`CONT`) & entity (`ENTY`) reader
//! - `.kfx-zip` multi-container archive reader with shared document symbol table
//! - DRM detection (`DRMION` header / non-zero `drm_scheme`)
//! - Assembly of metadata, cover image, TOC (`book_navigation`), reading orders,
//!   sections, storylines, and content text fragments into `ParsedBook`.

use crate::models::{ParsedBook, ParsedChapter};
use crate::parsers::filters::apply_chapter_filters;
use crate::parsers::ParseError;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::OnceLock;
use zip::ZipArchive;

pub const ION_BVM: &[u8; 4] = b"\xe0\x01\x00\xea";

fn ion_system_symbols() -> HashMap<u64, String> {
    HashMap::from([
        (1, "$ion".into()),
        (2, "$ion_1_0".into()),
        (3, "$ion_symbol_table".into()),
        (4, "name".into()),
        (5, "version".into()),
        (6, "imports".into()),
        (7, "symbols".into()),
        (8, "max_id".into()),
        (9, "$ion_shared_symbol_table".into()),
    ])
}

/// Exact Amazon KFX YJ shared symbol IDs for structure, metadata, navigation, and text.
fn yj_symbols() -> HashMap<u64, String> {
    HashMap::from([
        (141, "page_templates".into()),
        (143, "offset".into()),
        (145, "content".into()),
        (146, "content_list".into()),
        (155, "id".into()),
        (159, "type".into()),
        (164, "external_resource".into()),
        (165, "location".into()),
        (169, "reading_orders".into()),
        (170, "sections".into()),
        (174, "section_name".into()),
        (176, "story_name".into()),
        (178, "reading_order_name".into()),
        (180, "name".into()),
        (212, "toc".into()),
        (215, "landmarks".into()),
        (235, "nav_type".into()),
        (241, "representation".into()),
        (244, "label".into()),
        (246, "target_position".into()),
        (247, "entries".into()),
        (258, "metadata".into()),
        (259, "storyline".into()),
        (260, "section".into()),
        (269, "fragment".into()),
        (270, "container".into()),
        (271, "text".into()),
        (307, "value".into()),
        (389, "book_navigation".into()),
        (392, "nav_containers".into()),
        (393, "nav_unit".into()),
        (403, "index".into()),
        (409, "container_id".into()),
        (410, "compression_type".into()),
        (411, "drm_scheme".into()),
        (412, "chunk_size".into()),
        (413, "index_table_offset".into()),
        (414, "index_table_length".into()),
        (415, "doc_symbol_offset".into()),
        (416, "doc_symbol_length".into()),
        (417, "bcRawMedia".into()),
        (419, "container_entity_map".into()),
        (490, "book_metadata".into()),
        (491, "categorised_metadata".into()),
        (492, "key".into()),
        (495, "category".into()),
        (538, "document_data".into()),
    ])
}

#[derive(Debug, Clone)]
enum IonValue {
    Null,
    Nop,
    Bool(bool),
    Int(i64),
    Float(f64),
    Symbol(String),
    String(String),
    Bytes(Vec<u8>),
    List(Vec<IonValue>),
    Struct(HashMap<String, IonValue>),
    Annotated(Vec<String>, Box<IonValue>),
}

impl IonValue {
    fn unwrap_annotated(&self) -> (&[String], &IonValue) {
        match self {
            IonValue::Annotated(annots, inner) => (annots.as_slice(), inner.as_ref()),
            other => (&[], other),
        }
    }

    fn as_struct(&self) -> Option<&HashMap<String, IonValue>> {
        match self {
            IonValue::Struct(map) => Some(map),
            _ => None,
        }
    }

    fn as_list(&self) -> Option<&[IonValue]> {
        match self {
            IonValue::List(items) => Some(items),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            IonValue::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_int(&self) -> Option<i64> {
        match self {
            IonValue::Int(n) => Some(*n),
            _ => None,
        }
    }

    fn sym_str(&self) -> String {
        match self {
            IonValue::Symbol(name) => name.clone(),
            IonValue::String(s) => s.clone(),
            IonValue::Int(n) => n.to_string(),
            IonValue::Null | IonValue::Nop => String::new(),
            IonValue::Bool(b) => b.to_string(),
            IonValue::Float(f) => f.to_string(),
            IonValue::Annotated(_, inner) => inner.sym_str(),
            _ => String::new(),
        }
    }
}

fn get_field<'a>(map: &'a HashMap<String, IonValue>, k1: &str, k2: &str) -> Option<&'a IonValue> {
    map.get(k1).or_else(|| map.get(k2))
}

struct IonBinaryReader<'a> {
    data: &'a [u8],
    pos: usize,
    symbols: HashMap<u64, String>,
    next_local_id: u64,
}

impl<'a> IonBinaryReader<'a> {
    fn new(data: &'a [u8], shared: Option<&HashMap<u64, String>>) -> Self {
        let mut symbols = ion_system_symbols();
        symbols.extend(yj_symbols());
        if let Some(s) = shared {
            symbols.extend(s.iter().map(|(k, v)| (*k, v.clone())));
        }
        let next_local_id = symbols.keys().copied().max().unwrap_or(9) + 1;
        Self {
            data,
            pos: 0,
            symbols,
            next_local_id,
        }
    }

    fn resolve_symbol(&self, sid: u64) -> String {
        self.symbols
            .get(&sid)
            .cloned()
            .unwrap_or_else(|| format!("${sid}"))
    }

    fn read_byte(&mut self) -> Result<u8, ParseError> {
        if self.pos >= self.data.len() {
            return Err(ParseError::Kfx(
                "Unexpected EOF while reading Ion stream".into(),
            ));
        }
        let b = self.data[self.pos];
        self.pos += 1;
        Ok(b)
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], ParseError> {
        if self.pos + n > self.data.len() {
            return Err(ParseError::Kfx(
                "Unexpected EOF while reading Ion bytes".into(),
            ));
        }
        let out = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }

    fn read_varuint(&mut self) -> Result<u64, ParseError> {
        let mut val: u64 = 0;
        loop {
            let b = self.read_byte()?;
            val = (val << 7) | u64::from(b & 0x7F);
            if b & 0x80 != 0 {
                return Ok(val);
            }
        }
    }

    fn read_varint(&mut self) -> Result<i64, ParseError> {
        let b = self.read_byte()?;
        let neg = (b & 0x40) != 0;
        let mut val: i64 = i64::from(b & 0x3F);
        if (b & 0x80) == 0 {
            loop {
                let b = self.read_byte()?;
                val = (val << 7) | i64::from(b & 0x7F);
                if (b & 0x80) != 0 {
                    break;
                }
            }
        }
        Ok(if neg { -val } else { val })
    }

    fn read_uint(&mut self, n: usize) -> Result<u64, ParseError> {
        if n == 0 {
            return Ok(0);
        }
        let raw = self.read_bytes(n)?;
        let mut val: u64 = 0;
        for &b in raw {
            val = (val << 8) | u64::from(b);
        }
        Ok(val)
    }

    fn read_length(&mut self, low_nibble: u8) -> Result<Option<usize>, ParseError> {
        if low_nibble == 0xF {
            return Ok(None);
        }
        if low_nibble == 0xE {
            return Ok(Some(self.read_varuint()? as usize));
        }
        Ok(Some(usize::from(low_nibble)))
    }

    fn read_all(&mut self) -> Result<Vec<IonValue>, ParseError> {
        let mut values = Vec::new();
        while self.pos < self.data.len() {
            if self.pos + 4 <= self.data.len() && &self.data[self.pos..self.pos + 4] == ION_BVM {
                self.pos += 4;
                continue;
            }
            let val = self.read_value()?;
            if matches!(val, IonValue::Nop) {
                continue;
            }
            if let IonValue::Annotated(ref annots, ref inner) = val {
                if annots.iter().any(|a| a == "$ion_symbol_table") {
                    self.apply_local_symbol_table(inner);
                    continue;
                }
            }
            values.push(val);
        }
        Ok(values)
    }

    fn apply_local_symbol_table(&mut self, table: &IonValue) {
        let Some(map) = table.as_struct() else {
            return;
        };
        if let Some(imports) = map.get("imports").and_then(|v| v.as_list()) {
            let mut max_import_id: u64 = 9;
            for imp in imports {
                if let Some(imp_map) = imp.as_struct() {
                    if let Some(m) = imp_map.get("max_id").and_then(|v| v.as_int()) {
                        if m > 0 {
                            max_import_id += m as u64;
                        }
                    }
                }
            }
            self.next_local_id = self.next_local_id.max(max_import_id + 1);
        }
        if let Some(syms) = map.get("symbols").and_then(|v| v.as_list()) {
            for s in syms {
                if let Some(name) = s.as_str() {
                    self.symbols.insert(self.next_local_id, name.to_string());
                }
                self.next_local_id += 1;
            }
        }
    }

    fn read_value(&mut self) -> Result<IonValue, ParseError> {
        let tb = self.read_byte()?;
        let tid = (tb >> 4) & 0x0F;
        let ln = tb & 0x0F;

        match tid {
            0 => {
                if ln == 0xF {
                    return Ok(IonValue::Null);
                }
                let pad_len = if ln == 0xE {
                    self.read_varuint()? as usize
                } else {
                    usize::from(ln)
                };
                self.pos = (self.pos + pad_len).min(self.data.len());
                Ok(IonValue::Nop)
            }
            1 => {
                if ln == 0xF {
                    Ok(IonValue::Null)
                } else {
                    Ok(IonValue::Bool(ln == 1))
                }
            }
            2 => {
                let Some(length) = self.read_length(ln)? else {
                    return Ok(IonValue::Null);
                };
                Ok(IonValue::Int(self.read_uint(length)? as i64))
            }
            3 => {
                let Some(length) = self.read_length(ln)? else {
                    return Ok(IonValue::Null);
                };
                Ok(IonValue::Int(-(self.read_uint(length)? as i64)))
            }
            4 => {
                let Some(length) = self.read_length(ln)? else {
                    return Ok(IonValue::Null);
                };
                if length == 0 {
                    return Ok(IonValue::Float(0.0));
                }
                let raw = self.read_bytes(length)?;
                if length == 4 {
                    Ok(IonValue::Float(f64::from(f32::from_be_bytes(
                        raw.try_into().unwrap(),
                    ))))
                } else if length == 8 {
                    Ok(IonValue::Float(f64::from_be_bytes(raw.try_into().unwrap())))
                } else {
                    Ok(IonValue::Float(0.0))
                }
            }
            5 => {
                let Some(length) = self.read_length(ln)? else {
                    return Ok(IonValue::Null);
                };
                if length == 0 {
                    return Ok(IonValue::Float(0.0));
                }
                let end = self.pos + length;
                let exp = self.read_varint()?;
                let rem = end.saturating_sub(self.pos);
                let mut coeff: i64 = 0;
                if rem > 0 {
                    let raw = self.read_bytes(rem)?;
                    let neg = (raw[0] & 0x80) != 0;
                    coeff = i64::from(raw[0] & 0x7F);
                    for &b in &raw[1..] {
                        coeff = (coeff << 8) | i64::from(b);
                    }
                    if neg {
                        coeff = -coeff;
                    }
                }
                Ok(IonValue::Float((coeff as f64) * 10.0f64.powi(exp as i32)))
            }
            6 => {
                let Some(length) = self.read_length(ln)? else {
                    return Ok(IonValue::Null);
                };
                let raw = self.read_bytes(length)?.to_vec();
                Ok(IonValue::Bytes(raw))
            }
            7 => {
                let Some(length) = self.read_length(ln)? else {
                    return Ok(IonValue::Null);
                };
                let sid = self.read_uint(length)?;
                let name = self.resolve_symbol(sid);
                Ok(IonValue::Symbol(name))
            }
            8 => {
                let Some(length) = self.read_length(ln)? else {
                    return Ok(IonValue::Null);
                };
                let raw = self.read_bytes(length)?;
                Ok(IonValue::String(String::from_utf8_lossy(raw).into_owned()))
            }
            9 | 10 => {
                let Some(length) = self.read_length(ln)? else {
                    return Ok(IonValue::Null);
                };
                Ok(IonValue::Bytes(self.read_bytes(length)?.to_vec()))
            }
            11 | 12 => {
                let Some(length) = self.read_length(ln)? else {
                    return Ok(IonValue::Null);
                };
                let end = (self.pos + length).min(self.data.len());
                let mut items = Vec::new();
                while self.pos < end {
                    let v = self.read_value()?;
                    if !matches!(v, IonValue::Nop) {
                        items.push(v);
                    }
                }
                Ok(IonValue::List(items))
            }
            13 => {
                if ln == 0xF {
                    return Ok(IonValue::Null);
                }
                let length = if ln == 1 {
                    self.read_varuint()? as usize
                } else {
                    match self.read_length(ln)? {
                        Some(l) => l,
                        None => return Ok(IonValue::Null),
                    }
                };
                let end = (self.pos + length).min(self.data.len());
                let mut obj: HashMap<String, IonValue> = HashMap::new();
                while self.pos < end {
                    let fid = self.read_varuint()?;
                    let val = self.read_value()?;
                    if matches!(val, IonValue::Nop) {
                        continue;
                    }
                    let fname = self.resolve_symbol(fid);
                    if let Some(existing) = obj.get_mut(&fname) {
                        if let IonValue::List(ref mut list) = existing {
                            list.push(val);
                        } else {
                            let prev = std::mem::replace(existing, IonValue::Null);
                            *existing = IonValue::List(vec![prev, val]);
                        }
                    } else {
                        obj.insert(fname, val);
                    }
                }
                Ok(IonValue::Struct(obj))
            }
            14 => {
                let Some(length) = self.read_length(ln)? else {
                    return Ok(IonValue::Null);
                };
                let end = (self.pos + length).min(self.data.len());
                let annot_len = self.read_varuint()? as usize;
                let annot_end = (self.pos + annot_len).min(end);
                let mut annots = Vec::new();
                while self.pos < annot_end {
                    let sid = self.read_varuint()?;
                    annots.push(self.resolve_symbol(sid));
                }
                let val = self.read_value()?;
                if self.pos < end {
                    self.pos = end;
                }
                Ok(IonValue::Annotated(annots, Box::new(val)))
            }
            _ => Err(ParseError::Kfx(format!("Unsupported Ion type id: {tid}"))),
        }
    }
}

fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}
fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}
fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

fn is_drmion(raw: &[u8]) -> bool {
    raw.starts_with(b"DRMION") || raw.starts_with(b"\xeaDRMION")
}

fn extract_doc_symbols(raw: &[u8]) -> HashMap<u64, String> {
    if !raw.starts_with(b"CONT") || raw.len() < 18 {
        return HashMap::new();
    }
    let version = read_u16_le(raw, 4);
    if version != 1 && version != 2 {
        return HashMap::new();
    }
    let info_offset = read_u32_le(raw, 10) as usize;
    let info_len = read_u32_le(raw, 14) as usize;
    if info_offset + info_len > raw.len() {
        return HashMap::new();
    }
    let mut reader = IonBinaryReader::new(&raw[info_offset..info_offset + info_len], None);
    let Ok(info_vals) = reader.read_all() else {
        return HashMap::new();
    };
    let Some(first) = info_vals.first() else {
        return HashMap::new();
    };
    let (_, info) = first.unwrap_annotated();
    let Some(info_map) = info.as_struct() else {
        return HashMap::new();
    };
    let doc_sym_off = get_field(info_map, "doc_symbol_offset", "$415")
        .and_then(|v| v.as_int())
        .unwrap_or(0) as usize;
    let doc_sym_len = get_field(info_map, "doc_symbol_length", "$416")
        .and_then(|v| v.as_int())
        .unwrap_or(0) as usize;
    if doc_sym_len > 0 && doc_sym_off + doc_sym_len <= raw.len() {
        let mut sym_reader =
            IonBinaryReader::new(&raw[doc_sym_off..doc_sym_off + doc_sym_len], None);
        let _ = sym_reader.read_all();
        return sym_reader.symbols;
    }
    HashMap::new()
}

type Fragment = (String, String, IonValue);

fn parse_cont_bytes(
    raw: &[u8],
    shared_symbols: &HashMap<u64, String>,
) -> Result<Vec<Fragment>, ParseError> {
    if is_drmion(raw) {
        return Err(ParseError::KfxDrm(
            "This KFX file is DRM-encrypted (DRMION). Please use a DRM-free KFX or EPUB file."
                .into(),
        ));
    }

    if !raw.starts_with(b"CONT") {
        if raw.starts_with(ION_BVM) {
            let mut reader = IonBinaryReader::new(raw, Some(shared_symbols));
            let mut out = Vec::new();
            for item in reader.read_all()? {
                let (annots, body) = item.unwrap_annotated();
                let ftype = annots
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "fragment".to_string());
                let fid = body
                    .as_struct()
                    .and_then(|m| get_field(m, "id", "name"))
                    .map(|v| v.sym_str())
                    .unwrap_or_default();
                out.push((ftype, fid, body.clone()));
            }
            return Ok(out);
        }
        return Ok(Vec::new());
    }

    if raw.len() < 18 {
        return Err(ParseError::Kfx("KFX CONT header is truncated.".into()));
    }

    let version = read_u16_le(raw, 4);
    if version != 1 && version != 2 {
        return Err(ParseError::Kfx(format!(
            "Unsupported KFX container version: {version}"
        )));
    }
    let header_len = read_u32_le(raw, 6) as usize;
    let info_offset = read_u32_le(raw, 10) as usize;
    let info_len = read_u32_le(raw, 14) as usize;
    if info_offset + info_len > raw.len() {
        return Err(ParseError::Kfx(
            "KFX container_info offset out of bounds.".into(),
        ));
    }

    let mut info_reader = IonBinaryReader::new(&raw[info_offset..info_offset + info_len], None);
    let info_vals = info_reader.read_all()?;
    let Some(first) = info_vals.first() else {
        return Err(ParseError::Kfx("Missing KFX container_info Ion payload.".into()));
    };
    let (_, info) = first.unwrap_annotated();
    let Some(info_map) = info.as_struct() else {
        return Err(ParseError::Kfx("Invalid KFX container_info structure.".into()));
    };

    let drm_scheme = get_field(info_map, "drm_scheme", "$411")
        .and_then(|v| v.as_int())
        .unwrap_or(0);
    if drm_scheme != 0 {
        return Err(ParseError::KfxDrm(
            "This KFX container uses DRM encryption. Please use a DRM-free KFX or EPUB file."
                .into(),
        ));
    }

    let mut local_symbols = shared_symbols.clone();
    local_symbols.extend(extract_doc_symbols(raw));

    let idx_off = get_field(info_map, "index_table_offset", "$413")
        .and_then(|v| v.as_int())
        .unwrap_or(0) as usize;
    let idx_len = get_field(info_map, "index_table_length", "$414")
        .and_then(|v| v.as_int())
        .unwrap_or(0) as usize;

    let mut fragments = Vec::new();
    if idx_len == 0 || idx_off + idx_len > raw.len() {
        return Ok(fragments);
    }

    let resolver = IonBinaryReader::new(&[], Some(&local_symbols));
    let entry_size = 24usize;
    let count = idx_len / entry_size;

    for i in 0..count {
        let base = idx_off + i * entry_size;
        let e_id_sid = u64::from(read_u32_le(raw, base));
        let e_type_sid = u64::from(read_u32_le(raw, base + 4));
        let e_offset = read_u64_le(raw, base + 8) as usize;
        let e_length = read_u64_le(raw, base + 16) as usize;

        let abs_off = header_len.saturating_add(e_offset);
        if abs_off + e_length > raw.len() {
            continue;
        }
        let chunk = &raw[abs_off..abs_off + e_length];

        let frag_type = resolver.resolve_symbol(e_type_sid);
        let frag_id = resolver.resolve_symbol(e_id_sid);

        let payload_bytes = if chunk.starts_with(b"ENTY") {
            if chunk.len() < 10 {
                continue;
            }
            let enty_hdr_len = read_u32_le(chunk, 6) as usize;
            if enty_hdr_len > chunk.len() {
                continue;
            }
            &chunk[enty_hdr_len..]
        } else {
            chunk
        };

        if frag_type == "bcRawMedia" || frag_type == "$417" {
            fragments.push((frag_type, frag_id, IonValue::Bytes(payload_bytes.to_vec())));
            continue;
        }

        if payload_bytes.starts_with(ION_BVM) {
            let mut r = IonBinaryReader::new(payload_bytes, Some(&local_symbols));
            if let Ok(vals) = r.read_all() {
                for v in vals {
                    let (annots, body) = v.unwrap_annotated();
                    let effective_type = annots
                        .first()
                        .cloned()
                        .unwrap_or_else(|| frag_type.clone());
                    fragments.push((effective_type, frag_id.clone(), body.clone()));
                }
            }
        }
    }

    Ok(fragments)
}

fn collapse_ws(s: &str) -> String {
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    let re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());
    re.replace_all(s, " ").trim().to_string()
}

fn extract_ordered_blocks(
    node: &IonValue,
    content_map: &HashMap<String, Vec<String>>,
    out: &mut Vec<(Option<String>, String)>,
    active_id: Option<&str>,
) {
    match node {
        IonValue::Null | IonValue::Nop => {}
        IonValue::Annotated(_, inner) => extract_ordered_blocks(inner, content_map, out, active_id),
        IonValue::String(s) => {
            let cleaned = collapse_ws(s);
            if !cleaned.is_empty() {
                out.push((active_id.map(str::to_string), cleaned));
            }
        }
        IonValue::List(items) => {
            for item in items {
                extract_ordered_blocks(item, content_map, out, active_id);
            }
        }
        IonValue::Struct(map) => {
            let cur_id_owned = get_field(map, "id", "$155")
                .map(|v| v.sym_str())
                .filter(|s| !s.is_empty());
            let cur_id = cur_id_owned.as_deref().or(active_id);

            if let Some(cval) = get_field(map, "content", "$145") {
                if let Some(s) = cval.as_str() {
                    let cleaned = collapse_ws(s);
                    if !cleaned.is_empty() {
                        out.push((cur_id.map(str::to_string), cleaned));
                    }
                } else if let Some(cmap) = cval.as_struct() {
                    let cname = get_field(cmap, "name", "$180")
                        .map(|v| v.sym_str())
                        .unwrap_or_default();
                    let cidx = get_field(cmap, "index", "$403").and_then(|v| v.as_int());
                    if let (Some(list), Some(idx)) = (content_map.get(&cname), cidx) {
                        if idx >= 0 && (idx as usize) < list.len() {
                            let cleaned = collapse_ws(&list[idx as usize]);
                            if !cleaned.is_empty() {
                                out.push((cur_id.map(str::to_string), cleaned));
                            }
                        }
                    }
                }
            }

            if let Some(txt) = get_field(map, "text", "$271").and_then(|v| v.as_str()) {
                let cleaned = collapse_ws(txt);
                if !cleaned.is_empty() {
                    out.push((cur_id.map(str::to_string), cleaned));
                }
            }

            for key in ["content_list", "$146", "children"] {
                if let Some(child) = map.get(key) {
                    extract_ordered_blocks(child, content_map, out, cur_id);
                }
            }
        }
        _ => {}
    }
}

fn extract_toc_entries(
    nav_units: &[IonValue],
    part_title: Option<&str>,
    out: &mut HashMap<String, (String, Option<String>)>,
) {
    for unit in nav_units {
        let (_, u) = unit.unwrap_annotated();
        let Some(umap) = u.as_struct() else {
            continue;
        };

        let mut label = String::new();
        if let Some(rep) = get_field(umap, "representation", "$241") {
            if let Some(rmap) = rep.as_struct() {
                if let Some(l) = get_field(rmap, "label", "$244") {
                    label = l.sym_str().trim().to_string();
                }
            } else if let Some(s) = rep.as_str() {
                label = s.trim().to_string();
            }
        }
        if label.is_empty() {
            if let Some(s) = umap.get("label").and_then(|v| v.as_str()) {
                label = s.trim().to_string();
            }
        }

        if let Some(target) = get_field(umap, "target_position", "$246").and_then(|v| v.as_struct())
        {
            if let Some(tid_val) = get_field(target, "id", "$155") {
                let tid = tid_val.sym_str();
                if !tid.is_empty() && !label.is_empty() && !out.contains_key(&tid) {
                    out.insert(tid, (label.clone(), part_title.map(str::to_string)));
                }
            }
        }

        if let Some(children) = get_field(umap, "entries", "$247").and_then(|v| v.as_list()) {
            if !children.is_empty() {
                let next_part = if !label.is_empty() {
                    Some(label.as_str())
                } else {
                    part_title
                };
                let mut child_map = HashMap::new();
                extract_toc_entries(children, next_part, &mut child_map);
                for (k, v) in child_map {
                    // Specific child entries take precedence over a parent Part sharing the same ID
                    out.insert(k, v);
                }
            }
        }
    }
}

struct KfxMeta {
    title: String,
    author: String,
    language: Option<String>,
    description: Option<String>,
    series_name: Option<String>,
    series_order: Option<f64>,
    cover_id: Option<String>,
    asin: Option<String>,
    isbn: Option<String>,
}

fn extract_metadata(fragments: &[Fragment], fallback_title: &str) -> KfxMeta {
    static ISBN_CLEAN_RE: OnceLock<Regex> = OnceLock::new();
    let isbn_clean = ISBN_CLEAN_RE.get_or_init(|| Regex::new(r"[^0-9X]").unwrap());

    let mut meta = KfxMeta {
        title: fallback_title.to_string(),
        author: "Unknown Author".to_string(),
        language: None,
        description: None,
        series_name: None,
        series_order: None,
        cover_id: None,
        asin: None,
        isbn: None,
    };
    let mut authors: Vec<String> = Vec::new();

    for (ftype, _fid, body) in fragments {
        if !matches!(ftype.as_str(), "book_metadata" | "$490" | "metadata" | "$258") {
            continue;
        }
        let Some(bmap) = body.as_struct() else {
            continue;
        };

        if let Some(cats) = get_field(bmap, "categorised_metadata", "$491").and_then(|v| v.as_list())
        {
            for cat in cats {
                let (_, cval) = cat.unwrap_annotated();
                let Some(cmap) = cval.as_struct() else {
                    continue;
                };
                let Some(entries) = get_field(cmap, "metadata", "$258").and_then(|v| v.as_list())
                else {
                    continue;
                };
                for entry in entries {
                    let (_, eval) = entry.unwrap_annotated();
                    let Some(emap) = eval.as_struct() else {
                        continue;
                    };
                    let k = get_field(emap, "key", "$492")
                        .map(|v| v.sym_str().to_lowercase())
                        .unwrap_or_default();
                    let Some(v_raw) = get_field(emap, "value", "$307") else {
                        continue;
                    };
                    let v_str = v_raw.sym_str().trim().to_string();
                    if v_str.is_empty() {
                        continue;
                    }
                    match k.as_str() {
                        "title" => meta.title = v_str,
                        "author" => authors.push(v_str),
                        "language" => meta.language = Some(v_str),
                        "description" => meta.description = Some(v_str),
                        "cover_image" => meta.cover_id = Some(v_str),
                        "asin" | "content_id" if meta.asin.is_none() => {
                            meta.asin = Some(v_str.to_uppercase());
                        }
                        "isbn" if meta.isbn.is_none() => {
                            let cleaned = isbn_clean
                                .replace_all(&v_str.to_uppercase(), "")
                                .to_string();
                            if !cleaned.is_empty() {
                                meta.isbn = Some(cleaned);
                            }
                        }
                        "series_name" | "series" => meta.series_name = Some(v_str),
                        "series_position" | "series_index" => {
                            if let Ok(n) = v_str.parse::<f64>() {
                                meta.series_order = Some(n);
                            }
                        }
                        _ => {}
                    }
                }
            }
        } else {
            if let Some(s) = bmap.get("title").and_then(|v| v.as_str()).map(str::trim) {
                if !s.is_empty() {
                    meta.title = s.to_string();
                }
            }
            if let Some(s) = bmap.get("author").and_then(|v| v.as_str()).map(str::trim) {
                if !s.is_empty() {
                    authors.push(s.to_string());
                }
            }
            if let Some(s) = bmap.get("language").and_then(|v| v.as_str()).map(str::trim) {
                if !s.is_empty() {
                    meta.language = Some(s.to_string());
                }
            }
            if let Some(s) = bmap
                .get("description")
                .and_then(|v| v.as_str())
                .map(str::trim)
            {
                if !s.is_empty() {
                    meta.description = Some(s.to_string());
                }
            }
            if let Some(s) = bmap
                .get("series_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
            {
                if !s.is_empty() {
                    meta.series_name = Some(s.to_string());
                }
            }
        }
    }

    if !authors.is_empty() {
        let mut seen = HashSet::new();
        let uniq: Vec<String> = authors
            .into_iter()
            .filter(|a| seen.insert(a.clone()))
            .collect();
        meta.author = uniq.join(", ");
    }

    meta
}

pub fn parse_kfx(file_path: &Path) -> Result<ParsedBook, ParseError> {
    let raw_bytes = std::fs::read(file_path)
        .map_err(|e| ParseError::Kfx(format!("Failed to read KFX file: {e}")))?;

    if is_drmion(&raw_bytes) {
        return Err(ParseError::KfxDrm(
            "This KFX file is DRM-encrypted (DRMION). Please use a DRM-free KFX or EPUB file."
                .into(),
        ));
    }

    let mut member_blobs: Vec<Vec<u8>> = Vec::new();
    if let Ok(mut archive) = ZipArchive::new(Cursor::new(&raw_bytes)) {
        for i in 0..archive.len() {
            let mut file = archive
                .by_index(i)
                .map_err(|e| ParseError::Kfx(format!("Failed reading zip member: {e}")))?;
            if file.is_dir() {
                continue;
            }
            let name = file.name().to_string();
            let mut buf = Vec::new();
            file.read_to_end(&mut buf)
                .map_err(|e| ParseError::Kfx(format!("Failed reading '{name}': {e}")))?;
            if is_drmion(&buf) {
                return Err(ParseError::KfxDrm(format!(
                    "Archive member '{name}' is DRM-encrypted (DRMION). Please use a DRM-free KFX-ZIP or EPUB file."
                )));
            }
            member_blobs.push(buf);
        }
    } else {
        member_blobs.push(raw_bytes);
    }

    // Pass 1: gather document-local symbol tables across all containers
    let mut shared_symbols: HashMap<u64, String> = HashMap::new();
    for blob in &member_blobs {
        shared_symbols.extend(extract_doc_symbols(blob));
    }

    // Pass 2: decode all fragments using the shared document symbol table
    let mut all_fragments: Vec<Fragment> = Vec::new();
    for blob in &member_blobs {
        all_fragments.extend(parse_cont_bytes(blob, &shared_symbols)?);
    }

    if all_fragments.is_empty() {
        return Err(ParseError::Kfx(
            "No readable KFX fragments found in this file. Ensure it is a valid DRM-free .kfx or .kfx-zip."
                .into(),
        ));
    }

    let fallback_title = file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled");
    let meta = extract_metadata(&all_fragments, fallback_title);

    let mut content_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut storylines: HashMap<String, IonValue> = HashMap::new();
    let mut sections: HashMap<String, IonValue> = HashMap::new();
    let mut section_order_fallback: Vec<String> = Vec::new();
    let mut storyline_order_fallback: Vec<String> = Vec::new();
    let mut reading_order_sections: Vec<String> = Vec::new();
    let mut toc_map: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut raw_media: HashMap<String, Vec<u8>> = HashMap::new();
    let mut ext_resources: HashMap<String, String> = HashMap::new();

    for (ftype, fid, body) in &all_fragments {
        match ftype.as_str() {
            "content" | "$145" => {
                if let Some(bmap) = body.as_struct() {
                    let cname = get_field(bmap, "name", "$180")
                        .map(|v| v.sym_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| fid.clone());
                    if let Some(clist) = get_field(bmap, "content_list", "$146").and_then(|v| v.as_list()) {
                        let strings: Vec<String> = clist
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect();
                        content_map.insert(cname, strings);
                    }
                }
            }
            "storyline" | "$259" => {
                if let Some(bmap) = body.as_struct() {
                    let sname = get_field(bmap, "story_name", "$176")
                        .map(|v| v.sym_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| fid.clone());
                    if !storylines.contains_key(&sname) {
                        storyline_order_fallback.push(sname.clone());
                    }
                    storylines.insert(sname, body.clone());
                }
            }
            "section" | "$260" => {
                if let Some(bmap) = body.as_struct() {
                    let sec_name = get_field(bmap, "section_name", "$174")
                        .map(|v| v.sym_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| fid.clone());
                    if !sections.contains_key(&sec_name) {
                        section_order_fallback.push(sec_name.clone());
                    }
                    sections.insert(sec_name, body.clone());
                }
            }
            "document_data" | "$538" => {
                if let Some(bmap) = body.as_struct() {
                    if let Some(ros) = get_field(bmap, "reading_orders", "$169").and_then(|v| v.as_list()) {
                        for ro in ros {
                            let (_, ro_val) = ro.unwrap_annotated();
                            if let Some(ro_map) = ro_val.as_struct() {
                                if let Some(secs) = get_field(ro_map, "sections", "$170").and_then(|v| v.as_list()) {
                                    for s in secs {
                                        let name = s.sym_str();
                                        if !name.is_empty() {
                                            reading_order_sections.push(name);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "book_navigation" | "$389" => {
                let roots: Vec<&IonValue> = match body {
                    IonValue::List(items) => items.iter().collect(),
                    other => vec![other],
                };
                for root in roots {
                    let (_, rval) = root.unwrap_annotated();
                    if let Some(rmap) = rval.as_struct() {
                        if let Some(ncs) = get_field(rmap, "nav_containers", "$392").and_then(|v| v.as_list()) {
                            for nc in ncs {
                                let (_, nc_val) = nc.unwrap_annotated();
                                if let Some(nc_map) = nc_val.as_struct() {
                                    let nav_type = get_field(nc_map, "nav_type", "$235")
                                        .map(|v| v.sym_str())
                                        .unwrap_or_default();
                                    if matches!(nav_type.as_str(), "toc" | "$212" | "") {
                                        if let Some(entries) =
                                            get_field(nc_map, "entries", "$247").and_then(|v| v.as_list())
                                        {
                                            extract_toc_entries(entries, None, &mut toc_map);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "bcRawMedia" | "$417" => {
                if let IonValue::Bytes(bytes) = body {
                    raw_media.insert(fid.clone(), bytes.clone());
                }
            }
            "external_resource" | "$164" => {
                if let Some(bmap) = body.as_struct() {
                    if let Some(loc) = get_field(bmap, "location", "$165").map(|v| v.sym_str()) {
                        if !loc.is_empty() {
                            ext_resources.insert(fid.clone(), loc);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Cover extraction
    let mut cover_bytes: Option<Vec<u8>> = None;
    let mut cover_ext: Option<String> = None;
    if let Some(ref cid) = meta.cover_id {
        let media_key = ext_resources.get(cid).unwrap_or(cid);
        if let Some(bytes) = raw_media.get(media_key) {
            cover_ext = Some(if bytes.starts_with(b"\x89PNG") {
                ".png".into()
            } else {
                ".jpg".into()
            });
            cover_bytes = Some(bytes.clone());
        }
    }
    if cover_bytes.is_none() && !raw_media.is_empty() {
        if let Some(best) = raw_media
            .values()
            .filter(|b| b.starts_with(b"\xff\xd8\xff") || b.starts_with(b"\x89PNG"))
            .max_by_key(|b| b.len())
        {
            cover_ext = Some(if best.starts_with(b"\x89PNG") {
                ".png".into()
            } else {
                ".jpg".into()
            });
            cover_bytes = Some(best.clone());
        }
    }

    let mut chapters: Vec<ParsedChapter> = Vec::new();
    let mut raw_idx: i64 = 0;

    let emit_chapters_from_blocks =
        |blocks: &[(Option<String>, String)],
         base_source_ref: &str,
         section_default_toc: (String, Option<String>),
         toc_map: &HashMap<String, (String, Option<String>)>,
         chapters: &mut Vec<ParsedChapter>,
         raw_idx: &mut i64| {
            if blocks.is_empty() {
                return;
            }
            let mut segments: Vec<(String, Option<String>, Vec<String>, String)> = Vec::new();
            let (mut cur_title, mut cur_part) = section_default_toc;
            let mut cur_ref = base_source_ref.to_string();
            let mut cur_paras: Vec<String> = Vec::new();
            let mut seen_toc_splits: HashSet<String> = HashSet::new();

            for (pid_opt, para) in blocks {
                if let Some(pid) = pid_opt {
                    if let Some((toc_t, toc_p)) = toc_map.get(pid) {
                        if seen_toc_splits.insert(pid.clone()) {
                            if !cur_paras.is_empty() {
                                segments.push((
                                    cur_title,
                                    cur_part,
                                    std::mem::take(&mut cur_paras),
                                    cur_ref,
                                ));
                            }
                            cur_title = toc_t.clone();
                            cur_part = toc_p.clone();
                            cur_ref = format!("{base_source_ref}#{pid}");
                        }
                    }
                }
                cur_paras.push(para.clone());
            }

            if !cur_paras.is_empty() {
                segments.push((cur_title, cur_part, cur_paras, cur_ref));
            }

            for (seg_title, seg_part, seg_paras, seg_ref) in segments {
                let text = seg_paras.join("\n\n").trim().to_string();
                if text.is_empty() {
                    continue;
                }
                let first_line = seg_paras
                    .first()
                    .filter(|l| l.len() <= 120)
                    .cloned()
                    .unwrap_or_default();
                let ch_title = if !seg_title.is_empty() {
                    seg_title
                } else if !first_line.is_empty() {
                    first_line
                } else {
                    format!("Section {}", *raw_idx + 1)
                };
                *raw_idx += 1;
                let word_count = text.split_whitespace().count() as i64;
                chapters.push(ParsedChapter {
                    raw_index: *raw_idx,
                    story_index: None,
                    title: ch_title,
                    part_title: seg_part,
                    source_ref: Some(seg_ref),
                    text,
                    word_count,
                    is_skipped: false,
                    skip_reason: None,
                });
            }
        };

    let ordered_section_ids = if !reading_order_sections.is_empty() {
        reading_order_sections
    } else {
        section_order_fallback
    };

    if !ordered_section_ids.is_empty() {
        for sec_id in &ordered_section_ids {
            let Some(sec) = sections.get(sec_id) else {
                continue;
            };
            let mut blocks = Vec::new();
            let mut sec_default_toc = toc_map
                .get(sec_id)
                .cloned()
                .unwrap_or_else(|| (String::new(), None));
            let mut seen_stories = HashSet::new();

            if let Some(sec_map) = sec.as_struct() {
                if let Some(pts) =
                    get_field(sec_map, "page_templates", "$141").and_then(|v| v.as_list())
                {
                    for pt in pts {
                        let (_, pt_val) = pt.unwrap_annotated();
                        if let Some(pt_map) = pt_val.as_struct() {
                            if sec_default_toc.0.is_empty() {
                                if let Some(pt_id) = get_field(pt_map, "id", "$155").map(|v| v.sym_str()) {
                                    if let Some(toc_entry) = toc_map.get(&pt_id) {
                                        sec_default_toc = toc_entry.clone();
                                    }
                                }
                            }
                            let story_name = get_field(pt_map, "story_name", "$176")
                                .map(|v| v.sym_str())
                                .unwrap_or_default();
                            if !story_name.is_empty() && seen_stories.insert(story_name.clone()) {
                                if let Some(story_val) = storylines.get(&story_name) {
                                    extract_ordered_blocks(story_val, &content_map, &mut blocks, None);
                                }
                            }
                        }
                    }
                }
            }
            if blocks.is_empty() {
                extract_ordered_blocks(sec, &content_map, &mut blocks, None);
            }
            emit_chapters_from_blocks(
                &blocks,
                &format!("kfx:section:{sec_id}"),
                sec_default_toc,
                &toc_map,
                &mut chapters,
                &mut raw_idx,
            );
        }
    } else if !storyline_order_fallback.is_empty() {
        for sname in &storyline_order_fallback {
            if let Some(sbody) = storylines.get(sname) {
                let mut blocks = Vec::new();
                extract_ordered_blocks(sbody, &content_map, &mut blocks, None);
                emit_chapters_from_blocks(
                    &blocks,
                    &format!("kfx:storyline:{sname}"),
                    toc_map
                        .get(sname)
                        .cloned()
                        .unwrap_or_else(|| (String::new(), None)),
                    &toc_map,
                    &mut chapters,
                    &mut raw_idx,
                );
            }
        }
    } else if !content_map.is_empty() {
        for (cname, clist) in &content_map {
            let text = clist
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            if text.is_empty() {
                continue;
            }
            raw_idx += 1;
            let word_count = text.split_whitespace().count() as i64;
            chapters.push(ParsedChapter {
                raw_index: raw_idx,
                story_index: None,
                title: format!("Section {raw_idx}"),
                part_title: None,
                source_ref: Some(format!("kfx:content:{cname}")),
                text,
                word_count,
                is_skipped: false,
                skip_reason: None,
            });
        }
    }

    if chapters.is_empty() {
        return Err(ParseError::Kfx(
            "Could not extract any readable chapter text from this KFX file.".into(),
        ));
    }

    apply_chapter_filters(&mut chapters);

    Ok(ParsedBook {
        title: meta.title,
        author: meta.author,
        series_name: meta.series_name,
        series_order: meta.series_order,
        language: meta.language,
        description: meta.description,
        isbn: meta.isbn,
        asin: meta.asin,
        source_format: "kfx".to_string(),
        cover_bytes,
        cover_ext,
        chapters,
    })
}
