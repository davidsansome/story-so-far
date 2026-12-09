use crate::models::{ParsedBook, ParsedChapter};
use crate::parsers::filters::apply_chapter_filters;
use anyhow::{Context, Result};
use epub::doc::{EpubDoc, NavPoint};
use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

fn clean_href(href: &str) -> String {
    let no_frag = href.split('#').next().unwrap_or(href);
    let normalized = no_frag.replace('\\', "/");
    normalized
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

fn extract_toc_map(
    points: &[NavPoint],
    current_part: Option<&str>,
    out: &mut HashMap<String, (String, Option<String>)>,
) {
    for pt in points {
        let label = pt.label.trim().to_string();
        let href = clean_href(&pt.content.to_string_lossy());
        if !pt.children.is_empty() {
            let part_name = if !label.is_empty() {
                Some(label.as_str())
            } else {
                current_part
            };
            if !href.is_empty() && !out.contains_key(&href) {
                out.insert(href.clone(), (label.clone(), current_part.map(str::to_string)));
            }
            // Specific child chapter entries take precedence over a parent Part sharing the same href
            let mut child_map = HashMap::new();
            extract_toc_map(&pt.children, part_name, &mut child_map);
            for (k, v) in child_map {
                out.insert(k, v);
            }
        } else if !href.is_empty() && !out.contains_key(&href) {
            out.insert(href, (label, current_part.map(str::to_string)));
        }
    }
}

fn collect_visible_text(el: ElementRef<'_>, buf: &mut String) {
    for child in el.children() {
        match child.value() {
            Node::Text(t) => {
                buf.push_str(&t.text);
            }
            Node::Element(e) => {
                let name = e.name().to_ascii_lowercase();
                if matches!(name.as_str(), "script" | "style" | "svg" | "nav") {
                    continue;
                }
                if let Some(child_el) = ElementRef::wrap(child) {
                    if name == "aside" {
                        let mut aside_buf = String::new();
                        collect_visible_text(child_el, &mut aside_buf);
                        let trimmed = collapse_ws(&aside_buf);
                        if !trimmed.is_empty() {
                            buf.push_str(" [Note: ");
                            buf.push_str(&trimmed);
                            buf.push_str("] ");
                        }
                    } else {
                        collect_visible_text(child_el, buf);
                        if matches!(name.as_str(), "br") {
                            buf.push(' ');
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn collapse_ws(s: &str) -> String {
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    let re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());
    re.replace_all(s, " ").trim().to_string()
}

fn html_to_text_and_heading(html_str: &str) -> (String, Option<String>) {
    let doc = Html::parse_document(html_str);

    let mut heading: Option<String> = None;
    for tag in ["h1", "h2", "h3"] {
        if let Ok(sel) = Selector::parse(tag) {
            if let Some(el) = doc.select(&sel).next() {
                let mut buf = String::new();
                collect_visible_text(el, &mut buf);
                let candidate = collapse_ws(&buf);
                if !candidate.is_empty() && candidate.len() <= 160 {
                    heading = Some(candidate);
                    break;
                }
            }
        }
    }

    let block_sel = Selector::parse("p, h1, h2, h3, h4, blockquote, li").unwrap();
    let mut paragraphs = Vec::new();
    for blk in doc.select(&block_sel) {
        // Skip blocks nested inside script/style/svg/nav or another selected block
        let skip = blk.ancestors().any(|anc| {
            anc.value()
                .as_element()
                .map(|e| {
                    matches!(
                        e.name().to_ascii_lowercase().as_str(),
                        "script" | "style" | "svg" | "nav" | "p" | "blockquote" | "li"
                    )
                })
                .unwrap_or(false)
        });
        if skip {
            continue;
        }
        let mut buf = String::new();
        collect_visible_text(blk, &mut buf);
        let txt = collapse_ws(&buf);
        if !txt.is_empty() {
            paragraphs.push(txt);
        }
    }

    let text = if !paragraphs.is_empty() {
        paragraphs.join("\n\n")
    } else {
        let mut buf = String::new();
        collect_visible_text(doc.root_element(), &mut buf);
        collapse_ws(&buf)
    };

    (text, heading)
}

pub fn parse_epub(file_path: &Path) -> Result<ParsedBook> {
    let mut doc = EpubDoc::new(file_path)
        .with_context(|| format!("Failed to open EPUB file {:?}", file_path))?;

    let fallback_title = file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled")
        .to_string();

    let title = doc
        .mdata("title")
        .map(|m| m.value.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_title);

    let creators: Vec<String> = doc
        .metadata
        .iter()
        .filter(|m| m.property == "creator" || m.property == "dc:creator")
        .map(|m| m.value.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let author = if creators.is_empty() {
        "Unknown Author".to_string()
    } else {
        creators.join(", ")
    };

    let language = doc
        .mdata("language")
        .map(|m| m.value.trim().to_string())
        .filter(|s| !s.is_empty());

    let description = doc
        .mdata("description")
        .map(|m| m.value.trim().to_string())
        .filter(|s| !s.is_empty());

    // Identifiers (ISBN / ASIN) + Series metadata (calibre:series / belongs-to-collection)
    static ISBN_RE: OnceLock<Regex> = OnceLock::new();
    static ISBN_CLEAN_RE: OnceLock<Regex> = OnceLock::new();
    static ASIN_RE: OnceLock<Regex> = OnceLock::new();
    let isbn_re = ISBN_RE.get_or_init(|| Regex::new(r"(97[89][\d-]{10,}|[\d-]{10,})").unwrap());
    let isbn_clean_re = ISBN_CLEAN_RE.get_or_init(|| Regex::new(r"[^0-9X]").unwrap());
    let asin_re = ASIN_RE.get_or_init(|| Regex::new(r"^B0[0-9A-Z]{8}$").unwrap());

    let mut isbn: Option<String> = None;
    let mut asin: Option<String> = None;
    let mut series_name: Option<String> = None;
    let mut series_order: Option<f64> = None;

    for m in &doc.metadata {
        let prop = m.property.as_str();
        let val = m.value.trim();
        if prop == "identifier" || prop == "dc:identifier" {
            if !val.is_empty() {
                if isbn.is_none() {
                    if let Some(cap) = isbn_re.captures(val) {
                        let cleaned = isbn_clean_re
                            .replace_all(&cap[1].to_uppercase(), "")
                            .to_string();
                        if cleaned.len() >= 10 {
                            isbn = Some(cleaned);
                        }
                    }
                }
                if asin.is_none() && asin_re.is_match(&val.to_uppercase()) {
                    asin = Some(val.to_uppercase());
                }
            }
        } else if prop == "calibre:series" || prop == "belongs-to-collection" {
            if !val.is_empty() {
                series_name = Some(val.to_string());
            }
        } else if prop == "calibre:series_index" || prop == "group-position" {
            if let Ok(n) = val.parse::<f64>() {
                series_order = Some(n);
            }
        }
        // Check EPUB3 refinements for group-position
        if let Some(r) = m.refinement("group-position") {
            if let Ok(n) = r.value.trim().parse::<f64>() {
                series_order = Some(n);
            }
        }
    }

    // Cover image
    let (cover_bytes, cover_ext) = match doc.get_cover() {
        Some((bytes, mime)) => {
            let ext = if mime.contains("png") {
                ".png"
            } else if mime.contains("webp") {
                ".webp"
            } else if mime.contains("gif") {
                ".gif"
            } else {
                ".jpg"
            };
            (Some(bytes), Some(ext.to_string()))
        }
        None => (None, None),
    };

    // Build TOC map
    let mut toc_map: HashMap<String, (String, Option<String>)> = HashMap::new();
    let toc_clone = doc.toc.clone();
    extract_toc_map(&toc_clone, None, &mut toc_map);

    // Walk spine in reading order
    let spine = doc.spine.clone();
    let resources = doc.resources.clone();
    let mut seen_ids = HashSet::new();
    let mut chapters = Vec::new();
    let mut raw_idx: i64 = 0;

    for spine_item in spine {
        let item_id = spine_item.idref;
        if !seen_ids.insert(item_id.clone()) {
            continue;
        }
        let Some(res) = resources.get(&item_id) else {
            continue;
        };
        let mime_lower = res.mime.to_ascii_lowercase();
        if !mime_lower.contains("html") && !mime_lower.contains("xml") {
            continue;
        }

        let Some((html_str, _)) = doc.get_resource_str(&item_id) else {
            continue;
        };

        let href = clean_href(&res.path.to_string_lossy());
        let (text, heading) = html_to_text_and_heading(&html_str);
        let word_count = text.split_whitespace().count() as i64;

        // Match TOC by full normalized path or basename
        let basename = Path::new(&href)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&href)
            .to_string();
        let (toc_title, part_title) = toc_map
            .get(&href)
            .or_else(|| toc_map.get(&basename))
            .cloned()
            .unwrap_or_else(|| (String::new(), None));

        let ch_title = if !toc_title.is_empty() {
            toc_title
        } else if let Some(h) = heading {
            h
        } else {
            format!("Section {}", raw_idx + 1)
        };

        raw_idx += 1;
        chapters.push(ParsedChapter {
            raw_index: raw_idx,
            story_index: None,
            title: ch_title,
            part_title,
            source_ref: Some(href),
            text,
            word_count,
            is_skipped: false,
            skip_reason: None,
        });
    }

    apply_chapter_filters(&mut chapters);

    Ok(ParsedBook {
        title,
        author,
        series_name,
        series_order,
        language,
        description,
        isbn,
        asin,
        source_format: "epub".to_string(),
        cover_bytes,
        cover_ext,
        chapters,
    })
}
