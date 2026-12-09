use crate::models::ParsedChapter;
use regex::Regex;
use std::sync::OnceLock;

const SKIP_TITLE_PATTERNS: &[&str] = &[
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
];

pub fn classify_skip_reason(title: &str, text: &str, word_count: i64) -> Option<String> {
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    static SKIP_TITLE_RE: OnceLock<Regex> = OnceLock::new();
    static COPYRIGHT_BODY_RE: OnceLock<Regex> = OnceLock::new();
    static CHAPTER_PREFIX_RE: OnceLock<Regex> = OnceLock::new();

    let ws_re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());
    let skip_title_re = SKIP_TITLE_RE.get_or_init(|| {
        Regex::new(&format!("(?i)(?:{})", SKIP_TITLE_PATTERNS.join("|"))).unwrap()
    });
    let copyright_re = COPYRIGHT_BODY_RE.get_or_init(|| {
        Regex::new(r"(?i)(all rights reserved|isbn[\s:-]*\d|library of congress|first edition|published by|copyright\s*©|\b©\s*\d{4})").unwrap()
    });
    let ch_prefix_re = CHAPTER_PREFIX_RE
        .get_or_init(|| Regex::new(r"(?i)^(chapter|prologue|epilogue|interlude|part|\d+)\b").unwrap());

    let clean_title = ws_re.replace_all(title, " ").trim().to_string();

    if word_count < 25 {
        return Some("Too short (<25 words)".to_string());
    }

    if !clean_title.is_empty() && skip_title_re.is_match(&clean_title) {
        return Some(format!("Front/back matter title ({clean_title})"));
    }

    let snippet: String = text.chars().take(1500).collect();
    if word_count < 350 && copyright_re.is_match(&snippet) && !ch_prefix_re.is_match(&clean_title) {
        return Some("Copyright / publisher boilerplate".to_string());
    }

    None
}

pub fn apply_chapter_filters(chapters: &mut [ParsedChapter]) {
    let mut story_idx: i64 = 0;
    for ch in chapters.iter_mut() {
        if !ch.is_skipped {
            if let Some(reason) = classify_skip_reason(&ch.title, &ch.text, ch.word_count) {
                ch.is_skipped = true;
                ch.skip_reason = Some(reason);
            }
        }
        if ch.is_skipped {
            ch.story_index = None;
        } else {
            story_idx += 1;
            ch.story_index = Some(story_idx);
        }
    }
}
