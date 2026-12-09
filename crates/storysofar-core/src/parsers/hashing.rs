//! KOReader-compatible partial_md5 hashing and title/author normalization.

use md5::{Digest, Md5};
use regex::Regex;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;

/// Compute KOReader's exact `util.partialMD5(file)` checksum (Kosync compatible).
///
/// Reads 1024-byte chunks at offsets `1024 << (2 * i)` for `i in -1..=10`
/// (i.e. 0, 1024, 4096, 16384, ..., 1073741824) while within file bounds.
pub fn koreader_partial_md5(file_path: &Path) -> std::io::Result<String> {
    let mut file = File::open(file_path)?;
    let mut hasher = Md5::new();
    let step: u64 = 1024;
    let mut buf = [0u8; 1024];

    for i in -1i32..11 {
        let offset = if i == -1 { 0 } else { step << (2 * i as u32) };
        file.seek(SeekFrom::Start(offset))?;
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }

    let digest = hasher.finalize();
    Ok(format!("{:x}", digest))
}

/// Normalize a book title by stripping subtitles, parenthetical series tags, and punctuation.
pub fn normalize_title(title: Option<&str>) -> String {
    let Some(raw) = title else {
        return String::new();
    };
    let mut s = raw.trim().to_lowercase();
    if s.is_empty() {
        return s;
    }

    static PAREN_RE: OnceLock<Regex> = OnceLock::new();
    let paren_re = PAREN_RE.get_or_init(|| Regex::new(r"\([^)]*\)").unwrap());
    s = paren_re.replace_all(&s, " ").into_owned();

    if let Some((head, _)) = s.split_once(':') {
        let head = head.trim();
        if head.len() >= 3 {
            s = head.to_string();
        }
    }

    static NON_ALNUM_RE: OnceLock<Regex> = OnceLock::new();
    let non_alnum = NON_ALNUM_RE.get_or_init(|| Regex::new(r"[^a-z0-9]+").unwrap());
    s = non_alnum.replace_all(&s, " ").trim().to_string();

    static ARTICLE_RE: OnceLock<Regex> = OnceLock::new();
    let article_re = ARTICLE_RE.get_or_init(|| Regex::new(r"^(the|a|an)\s+").unwrap());
    article_re.replace(&s, "").into_owned()
}

/// Normalize author names so "Tchaikovsky, Adrian" matches "Adrian Tchaikovsky".
pub fn normalize_author(author: Option<&str>) -> String {
    let Some(raw) = author else {
        return String::new();
    };
    let mut s = raw.trim().to_lowercase();
    if s.is_empty() {
        return s;
    }

    if let Some((last, first)) = s.split_once(',') {
        let last = last.trim();
        let first = first.trim();
        if !last.is_empty() && !first.is_empty() {
            s = format!("{first} {last}");
        }
    }

    static TOKEN_RE: OnceLock<Regex> = OnceLock::new();
    let token_re = TOKEN_RE.get_or_init(|| Regex::new(r"[a-z0-9]+").unwrap());
    let mut tokens: Vec<&str> = token_re.find_iter(&s).map(|m| m.as_str()).collect();
    tokens.sort_unstable();
    tokens.join(" ")
}

pub fn clean_identifier(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    static NON_ALNUM_RE: OnceLock<Regex> = OnceLock::new();
    let re = NON_ALNUM_RE.get_or_init(|| Regex::new(r"[^0-9A-Za-z]+").unwrap());
    let cleaned = re.replace_all(raw, "").to_uppercase();
    if cleaned.len() >= 8 {
        Some(cleaned)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_normalize_title_and_author() {
        assert_eq!(
            normalize_title(Some("The Children of Time: Book 1 (Saga)")),
            "children of time"
        );
        assert_eq!(
            normalize_author(Some("Tchaikovsky, Adrian")),
            normalize_author(Some("Adrian Tchaikovsky"))
        );
        assert_eq!(clean_identifier(Some("978-0-316-12908-4")), Some("9780316129084".into()));
        assert_eq!(clean_identifier(Some("short")), None);
    }

    #[test]
    fn test_koreader_partial_md5_matches_python() {
        let mut tmp = NamedTempFile::new().unwrap();
        let payload = vec![b'A'; 5000];
        tmp.write_all(&payload).unwrap();
        tmp.flush().unwrap();

        let digest = koreader_partial_md5(tmp.path()).unwrap();
        // Offset 0 (1024 B) + offset 1024 (1024 B) + offset 4096 (904 B) = 2952 'A's
        let mut expected = Md5::new();
        expected.update(vec![b'A'; 2952]);
        assert_eq!(digest, format!("{:x}", expected.finalize()));
    }
}
