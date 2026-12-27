//! Files that people attach to a request (ATT-2, ATT-3).
//!
//! They come from anywhere, so nothing here trusts them: what a file is follows from its content, no
//! pixel is decoded, and everything has a limit. There is no `unsafe`, and nothing is started or
//! opened.
//!
//! - [`kind`] says what a file is.
//! - [`picture`] measures a picture and takes out what is hidden in it, such as where a photo was taken.
//! - [`pdf::read`] counts the pages of a PDF and takes out its text.

#![warn(missing_docs)]
#![forbid(unsafe_code)]

pub mod pdf;
mod picture;

pub use picture::{picture, Picture};

/// A type of file that can be attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// PNG.
    Png,
    /// JPEG.
    Jpeg,
    /// GIF.
    Gif,
    /// WebP.
    Webp,
    /// PDF.
    Pdf,
}

impl Kind {
    /// Its media type.
    pub fn media_type(self) -> &'static str {
        match self {
            Kind::Png => "image/png",
            Kind::Jpeg => "image/jpeg",
            Kind::Gif => "image/gif",
            Kind::Webp => "image/webp",
            Kind::Pdf => "application/pdf",
        }
    }
}

/// What a file is, by its content. `None`: nothing that can be attached.
pub fn kind(b: &[u8]) -> Option<Kind> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Kind::Png)
    } else if b.starts_with(b"\xff\xd8\xff") {
        Some(Kind::Jpeg)
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some(Kind::Gif)
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some(Kind::Webp)
    } else if b.starts_with(b"%PDF-") {
        Some(Kind::Pdf)
    } else {
        None
    }
}

/// What a file is that cannot be attached, in words for the user.
pub fn other(b: &[u8]) -> &'static str {
    let start = String::from_utf8_lossy(&b[..b.len().min(1024)]).trim_start_matches('\u{feff}').trim_start().to_lowercase();
    if b.is_empty() {
        "empty"
    } else if start.contains("<svg") {
        "an SVG file, which can hold scripts and is not taken as a picture"
    } else if start.starts_with("<!doctype html") || start.contains("<html") {
        "a web page"
    } else if b.len() >= 12 && &b[4..8] == b"ftyp" && [&b"heic"[..], b"heix", b"mif1", b"msf1", b"avif"].contains(&&b[8..12]) {
        "a HEIC or AVIF picture; save it as JPEG or PNG first"
    } else if b.starts_with(b"II*\0") || b.starts_with(b"MM\0*") {
        "a TIFF picture; save it as PNG first"
    } else if b.starts_with(b"BM") {
        "a BMP picture; save it as PNG first"
    } else {
        "neither a PNG, JPEG, GIF or WebP picture nor a PDF"
    }
}
