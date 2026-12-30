//! Pure Quick-Look classification, safe bounded text decoding, and scroll/stepping state.
//! Zero Win32 calls and zero filesystem I/O.

use std::path::Path;

/// Maximum bytes read/decoded for text previews (256 KiB).
pub const MAX_TEXT_BYTES: usize = 256 * 1024;
/// Maximum raw image file size read into memory for WIC stream decode (64 MiB).
pub const MAX_IMAGE_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum decoded image dimension (longest edge) for Quick-Look viewport rendering.
pub const MAX_IMAGE_DIM: u32 = 1600;
/// Maximum direct children scanned when summarizing a folder.
pub const MAX_FOLDER_SCAN_ITEMS: usize = 50_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewKind {
    Image,
    Text,
    Folder,
    BinarySummary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

impl TextEncoding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedText {
    pub lines: Vec<String>,
    pub encoding: TextEncoding,
    pub truncated: bool,
    pub bytes_shown: usize,
    pub total_bytes: u64,
}

/// Classify a filesystem item by folder flag and extension/well-known filename.
pub fn classify(path: &Path, is_folder: bool) -> PreviewKind {
    if is_folder {
        return PreviewKind::Folder;
    }
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let lower = ext.to_ascii_lowercase();
        if matches!(lower.as_str(), "png" | "jpg" | "jpeg" | "bmp" | "ico" | "gif" | "webp") {
            return PreviewKind::Image;
        }
        if matches!(
            lower.as_str(),
            "txt"
                | "md"
                | "markdown"
                | "rst"
                | "log"
                | "csv"
                | "tsv"
                | "rs"
                | "toml"
                | "json"
                | "jsonc"
                | "yaml"
                | "yml"
                | "xml"
                | "ini"
                | "cfg"
                | "conf"
                | "env"
                | "properties"
                | "c"
                | "h"
                | "cpp"
                | "hpp"
                | "cc"
                | "cxx"
                | "cs"
                | "java"
                | "kt"
                | "kts"
                | "go"
                | "py"
                | "rb"
                | "php"
                | "swift"
                | "zig"
                | "lua"
                | "pl"
                | "r"
                | "sql"
                | "js"
                | "mjs"
                | "cjs"
                | "jsx"
                | "ts"
                | "mts"
                | "cts"
                | "tsx"
                | "html"
                | "htm"
                | "css"
                | "scss"
                | "less"
                | "svg"
                | "sh"
                | "bash"
                | "zsh"
                | "fish"
                | "ps1"
                | "psm1"
                | "psd1"
                | "bat"
                | "cmd"
                | "dockerfile"
                | "makefile"
                | "gitignore"
                | "gitattributes"
                | "editorconfig"
                | "lock"
        ) {
            return PreviewKind::Text;
        }
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let lower = name.to_ascii_lowercase();
        if matches!(lower.as_str(), "readme" | "license" | "copying" | "notice" | "makefile" | "dockerfile" | ".gitignore" | ".gitattributes" | ".editorconfig" | ".env") {
            return PreviewKind::Text;
        }
    }
    PreviewKind::BinarySummary
}

fn is_disallowed_control(ch: char) -> bool {
    let code = ch as u32;
    (code < 0x20 && !matches!(ch, '\t' | '\n' | '\r' | '\u{000C}')) || code == 0x7F
}

fn looks_like_binary_bytes(bytes: &[u8]) -> bool {
    let window = &bytes[..bytes.len().min(8192)];
    if window.is_empty() {
        return false;
    }
    let mut bad_ctrl = 0usize;
    for &b in window {
        if b == 0 {
            return true;
        }
        if (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0C)) || b == 0x7F {
            bad_ctrl += 1;
        }
    }
    bad_ctrl * 10 > window.len()
}

fn looks_like_binary_text(text: &str) -> bool {
    let mut total = 0usize;
    let mut bad = 0usize;
    for ch in text.chars().take(4096) {
        total += 1;
        if ch == '\0' || is_disallowed_control(ch) {
            bad += 1;
        }
    }
    total > 0 && bad * 20 > total
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> &[u8] {
    if bytes.is_empty() {
        return bytes;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes,
        Err(err) => {
            let valid = err.valid_up_to();
            if err.error_len().is_none() && bytes.len() - valid < 4 {
                &bytes[..valid]
            } else {
                bytes
            }
        }
    }
}

fn split_normalized_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    text.replace("\r\n", "\n").replace('\r', "\n").split('\n').map(|line| line.replace('\t', "    ")).collect()
}

/// Safely decode up to `MAX_TEXT_BYTES` of UTF-8 / UTF-16 LE / UTF-16 BE text.
/// Returns `None` if the bytes appear to be a binary blob so binaries are never rendered as text.
pub fn decode_text_preview(raw: &[u8], total_bytes: u64) -> Option<DecodedText> {
    let bounded_len = raw.len().min(MAX_TEXT_BYTES);
    let truncated = total_bytes > bounded_len as u64 || raw.len() > MAX_TEXT_BYTES;
    let slice = &raw[..bounded_len];

    if slice.starts_with(&[0xFF, 0xFE]) {
        let body = &slice[2..];
        let even_len = body.len() & !1;
        let units: Vec<u16> = body[..even_len].as_chunks::<2>().0.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
        let mut decoded = String::with_capacity(units.len());
        let mut invalid = 0usize;
        for ch in char::decode_utf16(units.iter().copied()) {
            match ch {
                Ok(c) => decoded.push(c),
                Err(_) => {
                    invalid += 1;
                    decoded.push('\u{FFFD}');
                }
            }
        }
        if invalid * 20 > units.len().max(1) || looks_like_binary_text(&decoded) {
            return None;
        }
        return Some(DecodedText { lines: split_normalized_lines(&decoded), encoding: TextEncoding::Utf16Le, truncated, bytes_shown: 2 + even_len, total_bytes: total_bytes.max(bounded_len as u64) });
    }

    if slice.starts_with(&[0xFE, 0xFF]) {
        let body = &slice[2..];
        let even_len = body.len() & !1;
        let units: Vec<u16> = body[..even_len].as_chunks::<2>().0.iter().map(|&pair| u16::from_be_bytes(pair)).collect();
        let mut decoded = String::with_capacity(units.len());
        let mut invalid = 0usize;
        for ch in char::decode_utf16(units.iter().copied()) {
            match ch {
                Ok(c) => decoded.push(c),
                Err(_) => {
                    invalid += 1;
                    decoded.push('\u{FFFD}');
                }
            }
        }
        if invalid * 20 > units.len().max(1) || looks_like_binary_text(&decoded) {
            return None;
        }
        return Some(DecodedText { lines: split_normalized_lines(&decoded), encoding: TextEncoding::Utf16Be, truncated, bytes_shown: 2 + even_len, total_bytes: total_bytes.max(bounded_len as u64) });
    }

    let (encoding, body, bom_len) = if slice.starts_with(&[0xEF, 0xBB, 0xBF]) { (TextEncoding::Utf8Bom, &slice[3..], 3usize) } else { (TextEncoding::Utf8, slice, 0usize) };

    if looks_like_binary_bytes(body) {
        return None;
    }

    let clean = if truncated { trim_incomplete_utf8_tail(body) } else { body };
    let text = std::str::from_utf8(clean).ok()?;
    if looks_like_binary_text(text) {
        return None;
    }

    Some(DecodedText { lines: split_normalized_lines(text), encoding, truncated, bytes_shown: bom_len + clean.len(), total_bytes: total_bytes.max(bounded_len as u64) })
}

/// Pure scroll viewport state for Quick-Look text previews.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QuickLookScroll {
    pub top: usize,
    pub total_lines: usize,
    pub visible_lines: usize,
}

impl QuickLookScroll {
    pub fn reset(&mut self, total_lines: usize) {
        self.top = 0;
        self.total_lines = total_lines;
    }

    pub fn set_visible_lines(&mut self, visible_lines: usize) {
        self.visible_lines = visible_lines;
        self.clamp();
    }

    pub fn max_top(&self) -> usize {
        self.total_lines.saturating_sub(self.visible_lines.max(1))
    }

    pub fn clamp(&mut self) {
        self.top = self.top.min(self.max_top());
    }

    pub fn scroll_by(&mut self, delta: i32) {
        if delta >= 0 {
            self.top = self.top.saturating_add(delta as usize).min(self.max_top());
        } else {
            self.top = self.top.saturating_sub(delta.unsigned_abs() as usize);
        }
    }

    pub fn page(&mut self, down: bool) {
        let step = self.visible_lines.saturating_sub(2).max(1) as i32;
        self.scroll_by(if down { step } else { -step });
    }

    pub fn home(&mut self) {
        self.top = 0;
    }

    pub fn end(&mut self) {
        self.top = self.max_top();
    }
}

/// Step to an adjacent visible item index without wrapping. Returns `None` at edges or empty lists.
pub fn step_visible_index(current: usize, total: usize, delta: i32) -> Option<usize> {
    if total == 0 || current >= total || delta == 0 {
        return None;
    }
    let next = if delta > 0 { current.saturating_add(delta as usize).min(total - 1) } else { current.saturating_sub(delta.unsigned_abs() as usize) };
    (next != current).then_some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_covers_images_text_folders_and_binaries() {
        assert_eq!(classify(Path::new(r"C:\a\folder"), true), PreviewKind::Folder);
        assert_eq!(classify(Path::new(r"C:\a\folder.png"), true), PreviewKind::Folder);
        for img in ["a.png", "b.JPG", "c.jpeg", "d.bmp", "e.ico", "f.gif", "g.webp"] {
            assert_eq!(classify(Path::new(img), false), PreviewKind::Image, "{img}");
        }
        for txt in ["notes.txt", "README.md", "main.rs", "Cargo.toml", "config.json", "script.ps1", "Makefile", "README", ".gitignore"] {
            assert_eq!(classify(Path::new(txt), false), PreviewKind::Text, "{txt}");
        }
        for bin in ["app.exe", "lib.dll", "archive.zip", "movie.mp4", "report.pdf", "raw.bin"] {
            assert_eq!(classify(Path::new(bin), false), PreviewKind::BinarySummary, "{bin}");
        }
    }

    #[test]
    fn decodes_utf8_utf8_bom_utf16_le_and_utf16_be_including_bengali() {
        let sample = "হ্যালো Smooth Files\r\nline\t2";

        let utf8 = decode_text_preview(sample.as_bytes(), sample.len() as u64).unwrap();
        assert_eq!(utf8.encoding, TextEncoding::Utf8);
        assert!(!utf8.truncated);
        assert_eq!(utf8.lines, vec!["হ্যালো Smooth Files", "line    2"]);

        let mut bom8 = vec![0xEF, 0xBB, 0xBF];
        bom8.extend_from_slice(sample.as_bytes());
        let d8 = decode_text_preview(&bom8, bom8.len() as u64).unwrap();
        assert_eq!(d8.encoding, TextEncoding::Utf8Bom);
        assert_eq!(d8.lines, vec!["হ্যালো Smooth Files", "line    2"]);

        let mut le = vec![0xFF, 0xFE];
        for u in sample.encode_utf16() {
            le.extend_from_slice(&u.to_le_bytes());
        }
        let dle = decode_text_preview(&le, le.len() as u64).unwrap();
        assert_eq!(dle.encoding, TextEncoding::Utf16Le);
        assert_eq!(dle.lines, vec!["হ্যালো Smooth Files", "line    2"]);

        let mut be = vec![0xFE, 0xFF];
        for u in sample.encode_utf16() {
            be.extend_from_slice(&u.to_be_bytes());
        }
        let dbe = decode_text_preview(&be, be.len() as u64).unwrap();
        assert_eq!(dbe.encoding, TextEncoding::Utf16Be);
        assert_eq!(dbe.lines, vec!["হ্যালো Smooth Files", "line    2"]);
    }

    #[test]
    fn binary_blob_guard_rejects_nul_and_invalid_utf8() {
        assert!(decode_text_preview(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR", 16).is_none());
        assert!(decode_text_preview(b"MZ\x90\x00\x03\x00\x00\x00\x04\x00", 10).is_none());
        assert!(decode_text_preview(&[0xFF, 0xD8, 0xFF, 0xE0, 0x80, 0x81, 0xFE], 7).is_none());
        let empty = decode_text_preview(b"", 0).unwrap();
        assert!(empty.lines.is_empty());
        assert!(!empty.truncated);
    }

    #[test]
    fn truncation_bounds_at_256kib_without_splitting_multibyte_utf8() {
        // 3-byte Bengali character 'ক' repeated past 256 KiB so the boundary splits a codepoint.
        let unit = "ক"; // 3 bytes
        let count = (MAX_TEXT_BYTES / unit.len()) + 20;
        let big = unit.repeat(count);
        let decoded = decode_text_preview(big.as_bytes(), big.len() as u64).expect("cleanly truncated UTF-8");
        assert!(decoded.truncated);
        assert!(decoded.bytes_shown <= MAX_TEXT_BYTES);
        assert!(decoded.bytes_shown >= MAX_TEXT_BYTES - 3);
        assert_eq!(decoded.total_bytes, big.len() as u64);
        assert!(decoded.lines[0].chars().all(|c| c == 'ক'));
    }

    #[test]
    fn scroll_and_stepping_clamp_safely() {
        let mut s = QuickLookScroll::default();
        s.reset(50);
        s.set_visible_lines(12);
        assert_eq!(s.max_top(), 38);
        s.scroll_by(10);
        assert_eq!(s.top, 10);
        s.page(true);
        assert_eq!(s.top, 20);
        s.end();
        assert_eq!(s.top, 38);
        s.scroll_by(100);
        assert_eq!(s.top, 38);
        s.home();
        assert_eq!(s.top, 0);
        s.scroll_by(-5);
        assert_eq!(s.top, 0);

        assert_eq!(step_visible_index(0, 5, -1), None);
        assert_eq!(step_visible_index(0, 5, 1), Some(1));
        assert_eq!(step_visible_index(4, 5, 1), None);
        assert_eq!(step_visible_index(4, 5, -1), Some(3));
        assert_eq!(step_visible_index(0, 0, 1), None);
    }
}
