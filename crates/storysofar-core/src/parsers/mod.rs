pub mod epub;
pub mod filters;
pub mod hashing;
pub mod kfx;

use crate::models::ParsedBook;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ParseError {
    #[error("{0}")]
    KfxDrm(String),
    #[error("{0}")]
    Kfx(String),
    #[error("{0}")]
    UnsupportedFormat(String),
    #[error("Failed to parse EPUB: {0}")]
    Epub(#[from] anyhow::Error),
}

pub fn parse_ebook(
    file_path: &Path,
    original_filename: Option<&str>,
) -> Result<ParsedBook, ParseError> {
    let name = original_filename
        .map(str::to_lowercase)
        .unwrap_or_else(|| file_path.to_string_lossy().to_lowercase());

    if name.ends_with(".epub") {
        Ok(epub::parse_epub(file_path)?)
    } else if name.ends_with(".kfx") || name.ends_with(".kfx-zip") {
        kfx::parse_kfx(file_path)
    } else {
        Err(ParseError::UnsupportedFormat(format!(
            "Unsupported ebook format: '{name}'. Supported formats: .epub, .kfx, .kfx-zip."
        )))
    }
}
