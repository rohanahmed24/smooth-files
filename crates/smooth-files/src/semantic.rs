//! File-type semantics shared by Details rows and Grid tiles.
use smooth_compose::Painter;
use smooth_core::color::Color;
use smooth_core::files::browse::Entry;
use smooth_core::i18n::tr;
use smooth_core::Rect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconKind {
    Folder,
    Image,
    Code,
    Document,
    Archive,
    Audio,
    Video,
    Log,
    Other,
}

pub fn extension(entry: &Entry) -> String {
    if entry.folder {
        return String::new();
    }
    entry.path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

pub fn icon_kind(entry: &Entry) -> IconKind {
    if entry.folder {
        return IconKind::Folder;
    }
    match extension(entry).as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "svg" => IconKind::Image,
        "json" | "js" | "ts" | "jsx" | "tsx" | "rs" | "ps1" | "py" | "html" | "htm" | "css" | "toml" | "yaml" | "yml" => IconKind::Code,
        "pdf" | "md" | "markdown" | "txt" | "docx" | "xlsx" | "pptx" | "rtf" => IconKind::Document,
        "zip" | "7z" | "tar" | "gz" | "tgz" | "rar" => IconKind::Archive,
        "mp3" | "flac" | "wav" | "ogg" | "m4a" | "aac" | "opus" => IconKind::Audio,
        "mp4" | "mkv" | "mov" | "webm" | "avi" | "wmv" => IconKind::Video,
        "log" => IconKind::Log,
        _ => IconKind::Other,
    }
}

pub fn type_label(entry: &Entry) -> String {
    if entry.folder {
        return tr("Folder").into();
    }
    let ext = extension(entry);
    let pair = |a: &str, b: &str| format!("{a} {b}");
    match ext.as_str() {
        "png" => pair("PNG", tr("Image")),
        "jpg" | "jpeg" => pair("JPEG", tr("Image")),
        "webp" => pair("WebP", tr("Image")),
        "gif" => pair("GIF", tr("Image")),
        "bmp" => pair("BMP", tr("Image")),
        "ico" => pair("ICO", tr("Image")),
        "svg" => pair("SVG", tr("Image")),
        "json" => pair("JSON", tr("File")),
        "js" | "jsx" => "JavaScript".into(),
        "ts" | "tsx" => "TypeScript".into(),
        "rs" => pair("Rust", tr("File")),
        "ps1" => "PowerShell".into(),
        "py" => pair("Python", tr("File")),
        "html" | "htm" => pair("HTML", tr("Document")),
        "css" => pair("CSS", tr("File")),
        "toml" => pair("TOML", tr("File")),
        "yaml" | "yml" => pair("YAML", tr("File")),
        "pdf" => pair("PDF", tr("Document")),
        "md" | "markdown" => "Markdown".into(),
        "txt" => tr("Text file").into(),
        "docx" => pair("Word", tr("Document")),
        "xlsx" => pair("Excel", tr("Document")),
        "pptx" => pair("PowerPoint", tr("Document")),
        "zip" => pair("ZIP", tr("Archive")),
        "7z" => pair("7-Zip", tr("Archive")),
        "tar" => pair("TAR", tr("Archive")),
        "gz" | "tgz" => pair("GZIP", tr("Archive")),
        "rar" => pair("RAR", tr("Archive")),
        "mp3" | "flac" | "wav" | "ogg" | "m4a" | "aac" | "opus" => pair(tr("Audio"), tr("File")),
        "mp4" | "mkv" | "mov" | "webm" | "avi" | "wmv" => pair(tr("Video"), tr("File")),
        "log" => pair(tr("Log"), tr("File")),
        _ if !ext.is_empty() => pair(&ext.to_uppercase(), tr("File")),
        _ => tr("File").into(),
    }
}

fn sub(r: Rect, x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x: r.x + x * r.w, y: r.y + y * r.h, w: w * r.w, h: h * r.h }
}

/// Calm two-tone vector glyph. `tint` is the category colour and `ink` the neutral detail colour.
pub fn paint_icon(p: &mut Painter, kind: IconKind, r: Rect, tint: Color, ink: Color) {
    let soft = tint.alpha(0.18);
    let line = (r.w.min(r.h) * 0.065).max(1.1);
    match kind {
        IconKind::Folder => {
            p.fill(sub(r, 0.00, 0.30, 1.00, 0.62), 3.0, tint);
            p.fill(sub(r, 0.04, 0.20, 0.46, 0.18), 2.0, soft);
            p.fill(sub(r, 0.08, 0.38, 0.84, 0.08), 2.0, ink.alpha(0.35));
        }
        IconKind::Image => {
            p.fill(sub(r, 0.04, 0.08, 0.92, 0.84), 3.5, soft);
            p.stroke(sub(r, 0.04, 0.08, 0.92, 0.84), 3.5, line, tint);
            p.circle(r.x + r.w * 0.30, r.y + r.h * 0.31, r.w * 0.075, tint);
            p.polyline(
                &[
                    (r.x + r.w * 0.12, r.y + r.h * 0.82),
                    (r.x + r.w * 0.40, r.y + r.h * 0.53),
                    (r.x + r.w * 0.56, r.y + r.h * 0.68),
                    (r.x + r.w * 0.68, r.y + r.h * 0.56),
                    (r.x + r.w * 0.88, r.y + r.h * 0.82),
                ],
                line,
                tint,
            );
        }
        IconKind::Code => {
            p.fill(sub(r, 0.03, 0.08, 0.94, 0.84), 3.5, soft);
            p.stroke(sub(r, 0.03, 0.08, 0.94, 0.84), 3.5, line, tint);
            p.polyline(&[(r.x + r.w * 0.38, r.y + r.h * 0.32), (r.x + r.w * 0.20, r.y + r.h * 0.50), (r.x + r.w * 0.38, r.y + r.h * 0.68)], line, tint);
            p.polyline(&[(r.x + r.w * 0.62, r.y + r.h * 0.32), (r.x + r.w * 0.80, r.y + r.h * 0.50), (r.x + r.w * 0.62, r.y + r.h * 0.68)], line, tint);
            p.polyline(&[(r.x + r.w * 0.55, r.y + r.h * 0.28), (r.x + r.w * 0.45, r.y + r.h * 0.72)], line, tint);
        }
        IconKind::Document => {
            p.fill(sub(r, 0.16, 0.06, 0.68, 0.88), 2.0, soft);
            p.stroke(sub(r, 0.16, 0.06, 0.68, 0.88), 2.0, line, tint);
            p.polyline(&[(r.x + r.w * 0.62, r.y + r.h * 0.06), (r.x + r.w * 0.82, r.y + r.h * 0.26), (r.x + r.w * 0.62, r.y + r.h * 0.26), (r.x + r.w * 0.62, r.y + r.h * 0.06)], line, tint);
            for y in [0.43, 0.57, 0.71] {
                p.polyline(&[(r.x + r.w * 0.28, r.y + r.h * y), (r.x + r.w * 0.72, r.y + r.h * y)], line, ink.alpha(0.7));
            }
        }
        IconKind::Archive => {
            p.fill(sub(r, 0.10, 0.22, 0.80, 0.68), 3.0, soft);
            p.stroke(sub(r, 0.10, 0.22, 0.80, 0.68), 3.0, line, tint);
            p.fill(sub(r, 0.06, 0.12, 0.88, 0.18), 2.0, tint);
            p.fill(sub(r, 0.42, 0.36, 0.16, 0.30), 1.5, tint);
        }
        IconKind::Audio => {
            p.fill(sub(r, 0.05, 0.08, 0.90, 0.84), 5.0, soft);
            p.stroke(sub(r, 0.05, 0.08, 0.90, 0.84), 5.0, line, tint);
            p.polyline(&[(r.x + r.w * 0.24, r.y + r.h * 0.58), (r.x + r.w * 0.24, r.y + r.h * 0.30), (r.x + r.w * 0.56, r.y + r.h * 0.23), (r.x + r.w * 0.56, r.y + r.h * 0.50)], line, tint);
            p.circle(r.x + r.w * 0.20, r.y + r.h * 0.62, r.w * 0.095, tint);
            p.circle(r.x + r.w * 0.52, r.y + r.h * 0.56, r.w * 0.095, tint);
        }
        IconKind::Video => {
            p.fill(sub(r, 0.04, 0.14, 0.92, 0.72), 5.0, soft);
            p.stroke(sub(r, 0.04, 0.14, 0.92, 0.72), 5.0, line, tint);
            p.polyline(&[(r.x + r.w * 0.40, r.y + r.h * 0.34), (r.x + r.w * 0.68, r.y + r.h * 0.50), (r.x + r.w * 0.40, r.y + r.h * 0.66), (r.x + r.w * 0.40, r.y + r.h * 0.34)], line, tint);
        }
        IconKind::Log => {
            p.fill(sub(r, 0.10, 0.08, 0.80, 0.84), 3.0, soft);
            p.stroke(sub(r, 0.10, 0.08, 0.80, 0.84), 3.0, line, tint);
            for y in [0.32, 0.46, 0.60, 0.74] {
                p.polyline(&[(r.x + r.w * 0.24, r.y + r.h * y), (r.x + r.w * (if y == 0.60 { 0.60 } else { 0.76 }), r.y + r.h * y)], line, if y == 0.74 { ink.alpha(0.7) } else { tint });
            }
        }
        IconKind::Other => {
            p.fill(sub(r, 0.16, 0.06, 0.68, 0.88), 2.0, soft);
            p.stroke(sub(r, 0.16, 0.06, 0.68, 0.88), 2.0, line, ink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry(name: &str, folder: bool) -> Entry {
        Entry { name: name.into(), path: std::path::PathBuf::from("C:/fixture").join(name), folder, hidden: false, size: None, modified: None }
    }
    #[test]
    fn type_labels_are_human_friendly_and_extension_case_insensitive() {
        assert_eq!(type_label(&entry("docs", true)), "Folder");
        assert_eq!(type_label(&entry("photo.PNG", false)), "PNG Image");
        assert_eq!(type_label(&entry("data.JSON", false)), "JSON File");
        assert_eq!(type_label(&entry("app.js", false)), "JavaScript");
        assert_eq!(type_label(&entry("run.ps1", false)), "PowerShell");
        assert_eq!(type_label(&entry("debug.log", false)), "Log File");
        assert_eq!(type_label(&entry("bundle.zip", false)), "ZIP Archive");
        assert_eq!(type_label(&entry("README.md", false)), "Markdown");
        assert_eq!(type_label(&entry("report.pdf", false)), "PDF Document");
        assert_eq!(type_label(&entry("weird.XYZ", false)), "XYZ File");
        assert_eq!(type_label(&entry("Makefile", false)), "File");
    }
    #[test]
    fn icon_kinds_cover_every_requested_family() {
        let kind = |n: &str| icon_kind(&entry(n, false));
        assert_eq!(icon_kind(&entry("dir", true)), IconKind::Folder);
        for n in ["a.png", "a.jpg", "a.jpeg", "a.webp", "a.gif", "a.bmp", "a.ico", "a.svg"] {
            assert_eq!(kind(n), IconKind::Image, "{n}");
        }
        for n in ["a.json", "a.js", "a.ts", "a.rs", "a.ps1", "a.py", "a.html", "a.css", "a.toml", "a.yaml", "a.yml"] {
            assert_eq!(kind(n), IconKind::Code, "{n}");
        }
        for n in ["a.pdf", "a.md", "a.txt", "a.docx", "a.xlsx", "a.pptx"] {
            assert_eq!(kind(n), IconKind::Document, "{n}");
        }
        for n in ["a.zip", "a.7z", "a.tar", "a.gz", "a.rar"] {
            assert_eq!(kind(n), IconKind::Archive, "{n}");
        }
        assert_eq!(kind("a.mp3"), IconKind::Audio);
        assert_eq!(kind("a.mp4"), IconKind::Video);
        assert_eq!(kind("a.log"), IconKind::Log);
        assert_eq!(kind("a.bin"), IconKind::Other);
    }
}
