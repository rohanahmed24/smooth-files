//! Calm Fluent Glass Quick-Look preview overlay.
//! Pure state, deterministic shared layout/hit-testing, explicit D2D bitmap disposal, and painting.

use crate::ui::g;
use smooth_compose::painter::Bitmap;
use smooth_compose::{Align, Painter, TextStyle};
use smooth_core::color::{rgb, Color, Palette};
use smooth_core::date::Date;
use smooth_core::i18n::{plural, tr};
use smooth_core::quicklook::{DecodedText, QuickLookScroll, TextEncoding};
use smooth_core::{rect, Rect};
use smooth_platform::quicklook::{FolderSummary, QuickLookPayload, QuickLookResult};
use smooth_platform::util::to_local;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// New localization keys introduced for Milestone M4 Quick-Look.
/// Reused existing keys (`Open`, `Close`, `Size`, `Type`, `Modified`, `Path`,
/// `Folder`, `File`, `Loading…`, `item|items`) are not duplicated.
#[cfg(test)]
pub const NEW_QUICKLOOK_LOCALE_KEYS: &[&str] = &["Quick Look", "Loading preview…", "Binary file", "Preview not available", "Items", "Showing first {} of {}", "Empty file", "Image", "Text file"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickLookAction {
    None,
    Consumed,
    Changed,
    Close,
    Open(PathBuf),
    Step(i32),
}

#[derive(Clone)]
pub enum QuickLookContent {
    Loading,
    Image { bitmap: Rc<Bitmap>, orig_width: u32, orig_height: u32, file_size: u64 },
    Text(DecodedText),
    Folder(FolderSummary),
    BinarySummary { file_size: u64 },
    Error(String),
}

#[derive(Clone)]
pub struct QuickLookOverlay {
    pub path: PathBuf,
    pub name: String,
    pub is_folder: bool,
    pub file_size: Option<u64>,
    pub modified: Option<i64>,
    pub content: QuickLookContent,
    pub scroll: QuickLookScroll,
    pub position: Option<(usize, usize)>,
    pub utc_times: bool,
}

impl QuickLookOverlay {
    pub fn loading(path: PathBuf, name: String, is_folder: bool, file_size: Option<u64>, modified: Option<i64>, position: Option<(usize, usize)>) -> Self {
        Self { path, name, is_folder, file_size, modified, content: QuickLookContent::Loading, scroll: QuickLookScroll::default(), position, utc_times: false }
    }

    /// Dispose any held D2D GPU bitmap immediately to prevent VRAM/handle leaks across switches and close.
    pub fn dispose_bitmap(&mut self) {
        if let QuickLookContent::Image { bitmap, .. } = &self.content {
            bitmap.release_gpu();
        }
    }

    /// Switch to a new loading item, releasing the previous GPU bitmap first.
    pub fn switch_to(&mut self, path: PathBuf, name: String, is_folder: bool, file_size: Option<u64>, modified: Option<i64>, position: Option<(usize, usize)>) {
        self.dispose_bitmap();
        self.path = path;
        self.name = name;
        self.is_folder = is_folder;
        self.file_size = file_size;
        self.modified = modified;
        self.content = QuickLookContent::Loading;
        self.scroll.reset(0);
        self.position = position;
    }

    /// Apply a completed off-UI-thread preview result if it matches the currently shown item.
    pub fn apply_result(&mut self, result: QuickLookResult) -> bool {
        if result.path != self.path {
            return false;
        }
        self.dispose_bitmap();
        self.name = result.name;
        self.is_folder = result.is_folder;
        self.file_size = result.file_size.or(self.file_size);
        self.modified = result.modified.or(self.modified);
        match result.payload {
            QuickLookPayload::Image(img) => {
                let bitmap = Bitmap::new(img.pixels.w, img.pixels.h, img.pixels.bgra);
                self.content = QuickLookContent::Image { bitmap, orig_width: img.orig_width, orig_height: img.orig_height, file_size: img.file_size };
                self.scroll.reset(0);
            }
            QuickLookPayload::Text(decoded) => {
                let total = decoded.lines.len();
                self.content = QuickLookContent::Text(decoded);
                self.scroll.reset(total);
            }
            QuickLookPayload::Folder(summary) => {
                self.content = QuickLookContent::Folder(summary);
                self.scroll.reset(0);
            }
            QuickLookPayload::BinarySummary { file_size } => {
                self.content = QuickLookContent::BinarySummary { file_size };
                self.scroll.reset(0);
            }
            QuickLookPayload::Error(msg) => {
                self.content = QuickLookContent::Error(msg);
                self.scroll.reset(0);
            }
        }
        true
    }

    pub fn is_text(&self) -> bool {
        matches!(self.content, QuickLookContent::Text(_))
    }

    pub fn wheel(&mut self, delta: i32, w: f32, h: f32) -> bool {
        if !self.is_text() {
            return false;
        }
        let l = QuickLookLayout::new(w, h);
        let vis = l.text_visible_lines(self.is_truncated_text());
        self.scroll.set_visible_lines(vis);
        let before = self.scroll.top;
        let lines = (delta / 120).abs().max(1) * 3;
        self.scroll.scroll_by(if delta > 0 { -lines } else { lines });
        self.scroll.top != before
    }

    fn is_truncated_text(&self) -> bool {
        matches!(&self.content, QuickLookContent::Text(t) if t.truncated)
    }

    pub fn key(&mut self, vk: u16, w: f32, h: f32) -> QuickLookAction {
        match vk {
            // Space or Escape closes Quick-Look cleanly.
            0x20 | 0x1B => QuickLookAction::Close,
            // Enter opens the previewed item.
            0x0D => QuickLookAction::Open(self.path.clone()),
            // Arrow keys step seamlessly to adjacent items in the visible listing.
            0x25 | 0x26 => QuickLookAction::Step(-1),
            0x27 | 0x28 => QuickLookAction::Step(1),
            // PageUp / PageDown / Home / End scroll text previews cleanly.
            0x21 if self.is_text() => {
                let l = QuickLookLayout::new(w, h);
                self.scroll.set_visible_lines(l.text_visible_lines(self.is_truncated_text()));
                self.scroll.page(false);
                QuickLookAction::Changed
            }
            0x22 if self.is_text() => {
                let l = QuickLookLayout::new(w, h);
                self.scroll.set_visible_lines(l.text_visible_lines(self.is_truncated_text()));
                self.scroll.page(true);
                QuickLookAction::Changed
            }
            0x24 if self.is_text() => {
                self.scroll.home();
                QuickLookAction::Changed
            }
            0x23 if self.is_text() => {
                let l = QuickLookLayout::new(w, h);
                self.scroll.set_visible_lines(l.text_visible_lines(self.is_truncated_text()));
                self.scroll.end();
                QuickLookAction::Changed
            }
            _ => QuickLookAction::None,
        }
    }

    pub fn click(&mut self, x: f32, y: f32, w: f32, h: f32) -> QuickLookAction {
        let l = QuickLookLayout::new(w, h);
        if !l.modal.contains(x, y) || l.close.contains(x, y) {
            return QuickLookAction::Close;
        }
        if l.open_btn.contains(x, y) {
            return QuickLookAction::Open(self.path.clone());
        }
        QuickLookAction::Consumed
    }

    pub fn subtitle(&self) -> String {
        match &self.content {
            QuickLookContent::Loading => tr("Loading preview…").to_string(),
            QuickLookContent::Image { orig_width, orig_height, file_size, .. } => {
                let ext = extension_badge(&self.path).unwrap_or_else(|| tr("Image").to_string());
                format!("{orig_width} × {orig_height} · {} · {ext}", human_size(*file_size))
            }
            QuickLookContent::Text(t) => {
                format!("{} · {}", t.encoding.label(), human_size(t.total_bytes))
            }
            QuickLookContent::Folder(summary) => {
                let count = plural(summary.items as u64, "item", "items");
                if summary.capped {
                    format!("{count}+ · {}", tr("Folder"))
                } else {
                    format!("{count} · {}", tr("Folder"))
                }
            }
            QuickLookContent::BinarySummary { file_size } => {
                let kind = extension_badge(&self.path).unwrap_or_else(|| tr("Binary file").to_string());
                format!("{kind} · {}", human_size(*file_size))
            }
            QuickLookContent::Error(_) => tr("Preview not available").to_string(),
        }
    }

    /// Deterministic image Quick-Look fixture (procedural Fluent horizon artwork, zero disk I/O).
    pub fn preview_image() -> Self {
        let (w, h) = (480u32, 300u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            let fy = y as f32 / (h - 1) as f32;
            for x in 0..w {
                let fx = x as f32 / (w - 1) as f32;
                let wave1 = 0.56 + 0.08 * (fx * 5.2).sin() + 0.03 * (fx * 11.0).cos();
                let wave2 = 0.72 + 0.06 * (fx * 4.0 + 1.2).sin();
                let (r, g_c, b) = if fy < wave1 {
                    let t = (fy / wave1).clamp(0.0, 1.0);
                    let glow = (1.0 - ((fx - 0.72).powi(2) + (fy - 0.28).powi(2)).sqrt() * 2.2).clamp(0.0, 1.0);
                    ((26.0 + 48.0 * t + 145.0 * glow).min(255.0) as u8, (44.0 + 82.0 * t + 135.0 * glow).min(255.0) as u8, (88.0 + 118.0 * t + 95.0 * glow).min(255.0) as u8)
                } else if fy < wave2 {
                    let t = ((fy - wave1) / (wave2 - wave1)).clamp(0.0, 1.0);
                    ((24.0 + 26.0 * (1.0 - t)) as u8, (64.0 + 52.0 * (1.0 - t)) as u8, (124.0 + 68.0 * (1.0 - t)) as u8)
                } else {
                    let t = ((fy - wave2) / (1.0 - wave2)).clamp(0.0, 1.0);
                    ((16.0 + 10.0 * (1.0 - t)) as u8, (28.0 + 22.0 * (1.0 - t)) as u8, (54.0 + 38.0 * (1.0 - t)) as u8)
                };
                let idx = ((y * w + x) * 4) as usize;
                bgra[idx] = b;
                bgra[idx + 1] = g_c;
                bgra[idx + 2] = r;
                bgra[idx + 3] = 255;
            }
        }
        let bitmap = Bitmap::new(w, h, bgra);
        Self {
            path: PathBuf::from(r"C:\Projects\smooth\fluent-horizon-wallpaper.png"),
            name: "fluent-horizon-wallpaper.png".into(),
            is_folder: false,
            file_size: Some(2_486_272),
            modified: Some(1_767_398_400),
            content: QuickLookContent::Image { bitmap, orig_width: 1920, orig_height: 1200, file_size: 2_486_272 },
            scroll: QuickLookScroll::default(),
            position: Some((3, 9)),
            utc_times: true,
        }
    }

    /// Deterministic text Quick-Look fixture with Bengali + code lines and truncation banner.
    pub fn preview_text() -> Self {
        let lines = vec![
            "# Smooth Files — প্রকল্প নোট (v0.3)".into(),
            "".into(),
            "স্পেসবার চাপলেই ফাইল না খুলেই দ্রুত প্রিভিউ দেখা যায়।".into(),
            "কোনো ফাইল লক হয় না — প্রিভিউ খোলা অবস্থাতেও ফাইল এডিট বা সরানো যায়।".into(),
            "".into(),
            "## স্থাপত্যের মূল নীতি".into(),
            "- শূন্য অতিরিক্ত ক্রেট: শুধু Rust std + windows crate".into(),
            "- WIC স্ট্রিম ডিকোডার দিয়ে ছবি স্কেলিং, হ্যান্ডেল সঙ্গে সঙ্গে বন্ধ".into(),
            "- বড় টেক্সট ফাইলের প্রথম 256 KB নিরাপদ UTF-8/UTF-16 প্রিভিউ".into(),
            "".into(),
            "```rust".into(),
            "pub fn classify(path: &Path, is_folder: bool) -> PreviewKind {".into(),
            "    if is_folder { return PreviewKind::Folder; }".into(),
            "    // Image, Text, or calm BinarySummary fallback".into(),
            "}".into(),
            "```".into(),
            "".into(),
            "কীবোর্ড শর্টকাট: Space / Esc বন্ধ, ↑↓←→ পরের বা আগের আইটেম, Enter খোলো।".into(),
        ];
        let total_lines = lines.len();
        let mut scroll = QuickLookScroll::default();
        scroll.reset(total_lines);
        Self {
            path: PathBuf::from(r"C:\Projects\smooth\প্রকল্প-নোট.md"),
            name: "প্রকল্প-নোট.md".into(),
            is_folder: false,
            file_size: Some(524_288),
            modified: Some(1_767_398_400),
            content: QuickLookContent::Text(DecodedText { lines, encoding: TextEncoding::Utf8, truncated: true, bytes_shown: 262_144, total_bytes: 524_288 }),
            scroll,
            position: Some((5, 9)),
            utc_times: true,
        }
    }

    /// Deterministic folder Quick-Look fixture.
    pub fn preview_folder() -> Self {
        Self {
            path: PathBuf::from(r"C:\Users\Ada\প্রকল্প নথি"),
            name: "প্রকল্প নথি".into(),
            is_folder: true,
            file_size: None,
            modified: Some(1_767_398_400),
            content: QuickLookContent::Folder(FolderSummary { items: 18, folders: 4, files: 14, capped: false }),
            scroll: QuickLookScroll::default(),
            position: Some((1, 9)),
            utc_times: true,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct QuickLookLayout {
    pub modal: Rect,
    pub header: Rect,
    pub icon: Rect,
    pub title: Rect,
    pub subtitle: Rect,
    pub open_btn: Rect,
    pub close: Rect,
    pub body: Rect,
    pub footer: Rect,
    pub compact: bool,
}

impl QuickLookLayout {
    pub fn new(w: f32, h: f32) -> Self {
        let mw = 760.0f32.min((w - 40.0).max(340.0));
        let mh = 540.0f32.min((h - 32.0).max(300.0));
        let modal = rect(((w - mw) / 2.0).max(0.0), ((h - mh) / 2.0).max(0.0), mw, mh);
        let compact = mh < 440.0;
        let pad_x = if compact { 16.0 } else { 22.0 };
        let header_h = if compact { 50.0 } else { 62.0 };
        let footer_h = if compact { 28.0 } else { 34.0 };
        let header = rect(modal.x, modal.y, modal.w, header_h);

        let close_sz = 28.0;
        let close = rect(modal.x + modal.w - pad_x - close_sz, modal.y + (header_h - close_sz) / 2.0, close_sz, close_sz);
        let open_w = if compact { 68.0 } else { 82.0 };
        let open_h = 28.0;
        let open_btn = rect(close.x - 10.0 - open_w, modal.y + (header_h - open_h) / 2.0, open_w, open_h);

        let icon = rect(modal.x + pad_x, modal.y + (header_h - 24.0) / 2.0, 24.0, 24.0);
        let text_x = icon.x + icon.w + 10.0;
        let text_w = (open_btn.x - 12.0 - text_x).max(80.0);
        let title = rect(text_x, modal.y + if compact { 6.0 } else { 10.0 }, text_w, 22.0);
        let subtitle = rect(text_x, title.y + 21.0, text_w, 17.0);

        let body_pad = if compact { 12.0 } else { 16.0 };
        let body = rect(modal.x + pad_x, header.y + header.h + body_pad, (modal.w - pad_x * 2.0).max(160.0), (modal.h - header_h - footer_h - body_pad * 2.0).max(120.0));
        let footer = rect(modal.x + pad_x, modal.y + modal.h - footer_h, (modal.w - pad_x * 2.0).max(160.0), footer_h);

        Self { modal, header, icon, title, subtitle, open_btn, close, body, footer, compact }
    }

    pub fn text_line_height(&self) -> f32 {
        if self.compact {
            18.0
        } else {
            20.0
        }
    }

    pub fn text_visible_lines(&self, truncated: bool) -> usize {
        let banner_h = if truncated { 32.0 } else { 0.0 };
        let usable = (self.body.h - 24.0 - banner_h).max(0.0);
        (usable / self.text_line_height()).floor().max(1.0) as usize
    }
}

fn extension_badge(path: &Path) -> Option<String> {
    path.extension().and_then(|e| e.to_str()).filter(|e| !e.is_empty()).map(|e| e.to_ascii_uppercase())
}

fn human_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn modified_text(modified: Option<i64>, utc: bool) -> String {
    let Some(raw) = modified else { return "—".into() };
    let seconds = if utc { raw } else { to_local(raw) };
    let day = Date::of(seconds);
    let minutes = seconds.rem_euclid(86_400) / 60;
    format!("{} {:02}:{:02}", day.key(), minutes / 60, minutes % 60)
}

fn subtle_border(pal: &Palette, high_contrast: bool, dark_alpha: f32, light_alpha: f32) -> Color {
    if high_contrast {
        pal.line
    } else if pal.dark {
        rgb(0xFFFFFF).alpha(dark_alpha)
    } else {
        rgb(0x000000).alpha(light_alpha)
    }
}

fn header_glyph(overlay: &QuickLookOverlay) -> char {
    if overlay.is_folder {
        g::FOLDER_FILLED
    } else if matches!(overlay.content, QuickLookContent::Image { .. }) {
        g::PICTURE
    } else {
        g::FILE
    }
}

pub fn paint_quicklook(p: &mut Painter, overlay: &QuickLookOverlay, w: f32, h: f32, pal: &Palette, high_contrast: bool) {
    let l = QuickLookLayout::new(w, h);

    // Backdrop scrim
    p.fill(
        rect(0.0, 0.0, w, h),
        0.0,
        Color::BLACK.alpha(if high_contrast {
            0.72
        } else if pal.dark {
            0.62
        } else {
            0.36
        }),
    );

    let (surface, border) = if high_contrast {
        (pal.solid, pal.line)
    } else if pal.dark {
        (pal.solid.alpha(0.94), rgb(0xFFFFFF).alpha(0.14))
    } else {
        (pal.solid, rgb(0x000000).alpha(0.11))
    };

    if !high_contrast {
        let (a1, a2) = if pal.dark { (0.34, 0.18) } else { (0.15, 0.07) };
        p.fill(rect(l.modal.x, l.modal.y + 16.0, l.modal.w, l.modal.h), 18.0, Color::BLACK.alpha(a1));
        p.fill(rect(l.modal.x, l.modal.y + 7.0, l.modal.w, l.modal.h), 18.0, Color::BLACK.alpha(a2));
    }
    p.fill(l.modal, 18.0, surface);
    p.stroke(l.modal, 18.0, if high_contrast { 1.5 } else { 1.0 }, border);

    // Header
    let icon_color = if high_contrast {
        pal.text
    } else if overlay.is_folder {
        rgb(0xE8B94B)
    } else {
        pal.accent
    };
    p.icon(header_glyph(overlay), l.icon, 18.0, icon_color);
    p.text(&overlay.name, l.title, TextStyle { size: if l.compact { 14.0 } else { 15.0 }, weight: 600, align: Align::Left, color: pal.text, wrap: false });
    p.text(&overlay.subtitle(), l.subtitle, TextStyle { size: 11.5, weight: 400, align: Align::Left, color: if high_contrast { pal.text } else { pal.dim }, wrap: false });

    // Open button
    p.fill(
        l.open_btn,
        7.0,
        if high_contrast {
            pal.accent
        } else if pal.dark {
            pal.accent.alpha(0.24)
        } else {
            pal.accent.alpha(0.12)
        },
    );
    p.stroke(l.open_btn, 7.0, 1.0, if high_contrast { pal.line } else { pal.accent.alpha(0.65) });
    p.text(
        tr("Open"),
        rect(l.open_btn.x + 6.0, l.open_btn.y, l.open_btn.w - 12.0, l.open_btn.h),
        TextStyle { size: 12.0, weight: 600, align: Align::Center, color: if high_contrast { pal.on_accent } else { pal.text }, wrap: false },
    );

    // Close button
    p.fill(
        l.close,
        7.0,
        if high_contrast {
            pal.card
        } else if pal.dark {
            rgb(0xFFFFFF).alpha(0.07)
        } else {
            rgb(0x000000).alpha(0.05)
        },
    );
    if high_contrast {
        p.stroke(l.close, 7.0, 1.0, pal.line);
    }
    p.text("×", rect(l.close.x, l.close.y - 1.0, l.close.w, l.close.h), TextStyle { size: 15.0, weight: 500, align: Align::Center, color: pal.text, wrap: false });

    // Header hairline
    p.fill(rect(l.modal.x + 1.0, l.header.y + l.header.h - 1.0, l.modal.w - 2.0, 1.0), 0.0, subtle_border(pal, high_contrast, 0.08, 0.07));

    // Recessed preview viewport card
    let body_fill = if high_contrast {
        pal.card
    } else if pal.dark {
        rgb(0x000000).alpha(0.22)
    } else {
        rgb(0x000000).alpha(0.025)
    };
    p.fill(l.body, 12.0, body_fill);
    p.stroke(l.body, 12.0, 1.0, subtle_border(pal, high_contrast, 0.085, 0.08));

    match &overlay.content {
        QuickLookContent::Loading => {
            p.text(tr("Loading preview…"), l.body, TextStyle { size: 13.0, weight: 450, align: Align::Center, color: pal.dim, wrap: false });
        }
        QuickLookContent::Image { bitmap, .. } => {
            let inner = l.body.inset(14.0, 14.0);
            p.image_fit_rounded(bitmap, inner, 8.0, 2.0, 1.0);
        }
        QuickLookContent::Text(decoded) => {
            paint_text_body(p, decoded, overlay.scroll, &l, pal, high_contrast);
        }
        QuickLookContent::Folder(summary) => {
            paint_summary_body(
                p,
                overlay,
                g::FOLDER_FILLED,
                tr("Folder"),
                &[
                    (tr("Type"), tr("Folder").to_string()),
                    (tr("Items"), if summary.capped { format!("{}+", plural(summary.items as u64, "item", "items")) } else { plural(summary.items as u64, "item", "items") }),
                    (tr("Modified"), modified_text(overlay.modified, overlay.utc_times)),
                    (tr("Path"), overlay.path.display().to_string()),
                ],
                &l,
                pal,
                high_contrast,
            );
        }
        QuickLookContent::BinarySummary { file_size } => {
            let kind = extension_badge(&overlay.path).unwrap_or_else(|| tr("Binary file").to_string());
            paint_summary_body(
                p,
                overlay,
                g::FILE,
                tr("Preview not available"),
                &[(tr("Type"), kind), (tr("Size"), human_size(*file_size)), (tr("Modified"), modified_text(overlay.modified, overlay.utc_times)), (tr("Path"), overlay.path.display().to_string())],
                &l,
                pal,
                high_contrast,
            );
        }
        QuickLookContent::Error(err) => {
            let mut msg_box = l.body.inset(24.0, 24.0);
            let title_r = msg_box.cut_top(28.0);
            p.text(tr("Preview not available"), title_r, TextStyle { size: 14.0, weight: 600, align: Align::Center, color: pal.text, wrap: false });
            p.text(err, msg_box, TextStyle { size: 12.0, weight: 400, align: Align::Center, color: pal.dim, wrap: true });
        }
    }

    // Quiet footer bar
    let footer_hint = if overlay.is_text() { "↑↓ / ←→ · PgUp/PgDn · Enter · Space / Esc" } else { "↑↓ / ←→ · Enter · Space / Esc" };
    p.text(
        footer_hint,
        rect(l.footer.x, l.footer.y, (l.footer.w - 80.0).max(80.0), l.footer.h),
        TextStyle { size: 11.0, weight: 400, align: Align::Left, color: if high_contrast { pal.text } else { pal.dim }, wrap: false },
    );
    if let Some((idx, total)) = overlay.position {
        if total > 0 {
            let badge = format!("{} / {}", idx + 1, total);
            p.text(
                &badge,
                rect(l.footer.x + l.footer.w - 80.0, l.footer.y, 80.0, l.footer.h),
                TextStyle { size: 11.0, weight: 500, align: Align::Right, color: if high_contrast { pal.text } else { pal.dim }, wrap: false },
            );
        }
    }
}

fn paint_text_body(p: &mut Painter, decoded: &DecodedText, scroll: QuickLookScroll, l: &QuickLookLayout, pal: &Palette, high_contrast: bool) {
    if decoded.lines.is_empty() {
        p.text(tr("Empty file"), l.body, TextStyle { size: 13.0, weight: 450, align: Align::Center, color: pal.dim, wrap: false });
        return;
    }
    let banner_h = if decoded.truncated { 32.0 } else { 0.0 };
    let text_area = rect(l.body.x + 16.0, l.body.y + 12.0, (l.body.w - 38.0).max(80.0), (l.body.h - 24.0 - banner_h).max(40.0));
    let line_h = l.text_line_height();
    let vis = l.text_visible_lines(decoded.truncated);
    let max_top = decoded.lines.len().saturating_sub(vis);
    let start = scroll.top.min(max_top);

    p.clip(text_area);
    p.verbatim(|| {
        for (i, line) in decoded.lines.iter().skip(start).take(vis).enumerate() {
            let y = text_area.y + i as f32 * line_h;
            p.text(line, rect(text_area.x, y, text_area.w, line_h), TextStyle { size: 12.0, weight: 400, align: Align::Left, color: pal.text, wrap: false });
        }
    });
    p.unclip();

    // Subtle scrollbar when text overflows
    if decoded.lines.len() > vis {
        let track = rect(l.body.x + l.body.w - 10.0, text_area.y, 4.0, text_area.h);
        p.fill(track, 2.0, if high_contrast { pal.track } else { pal.dim.alpha(0.18) });
        let frac = (vis as f32 / decoded.lines.len() as f32).clamp(0.08, 1.0);
        let thumb_h = (track.h * frac).max(20.0);
        let pos = if max_top == 0 { 0.0 } else { start as f32 / max_top as f32 };
        let thumb_y = track.y + (track.h - thumb_h) * pos;
        p.fill(rect(track.x, thumb_y, track.w, thumb_h), 2.0, if high_contrast { pal.accent } else { pal.dim.alpha(0.55) });
    }

    if decoded.truncated {
        let banner = rect(l.body.x + 12.0, l.body.y + l.body.h - 30.0, (l.body.w - 24.0).max(80.0), 24.0);
        p.fill(banner, 6.0, if high_contrast { pal.track } else { pal.accent.alpha(if pal.dark { 0.14 } else { 0.08 }) });
        p.stroke(banner, 6.0, 1.0, if high_contrast { pal.line } else { pal.accent.alpha(0.35) });
        let label = tr("Showing first {} of {}").replacen("{}", &human_size(decoded.bytes_shown as u64), 1).replacen("{}", &human_size(decoded.total_bytes), 1);
        p.text(
            &label,
            rect(banner.x + 10.0, banner.y, (banner.w - 20.0).max(40.0), banner.h),
            TextStyle { size: 11.0, weight: 500, align: Align::Center, color: if high_contrast { pal.text } else { pal.dim }, wrap: false },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_summary_body(p: &mut Painter, overlay: &QuickLookOverlay, glyph: char, caption: &str, rows: &[(&str, String)], l: &QuickLookLayout, pal: &Palette, high_contrast: bool) {
    let card_w = (l.body.w - 48.0).clamp(240.0, 500.0);
    let card_h = (120.0 + rows.len() as f32 * 34.0).min(l.body.h - 24.0);
    let card = l.body.center(card_w, card_h);

    let icon_color = if high_contrast {
        pal.text
    } else if overlay.is_folder {
        rgb(0xE8B94B)
    } else {
        pal.accent
    };
    p.icon(glyph, rect(card.x + (card.w - 44.0) / 2.0, card.y + 8.0, 44.0, 44.0), 36.0, icon_color);
    p.text(&overlay.name, rect(card.x + 12.0, card.y + 56.0, card.w - 24.0, 24.0), TextStyle { size: 15.0, weight: 600, align: Align::Center, color: pal.text, wrap: false });
    p.text(
        caption,
        rect(card.x + 12.0, card.y + 82.0, card.w - 24.0, 18.0),
        TextStyle { size: 12.0, weight: 400, align: Align::Center, color: if high_contrast { pal.text } else { pal.dim }, wrap: false },
    );

    let table_y = card.y + 110.0;
    let table_h = (card.y + card.h - table_y).max(40.0);
    let table = rect(card.x, table_y, card.w, table_h);
    p.fill(
        table,
        10.0,
        if high_contrast {
            pal.solid
        } else if pal.dark {
            rgb(0xFFFFFF).alpha(0.04)
        } else {
            pal.solid
        },
    );
    p.stroke(table, 10.0, 1.0, subtle_border(pal, high_contrast, 0.085, 0.08));

    let row_h = (table_h / rows.len().max(1) as f32).min(36.0);
    for (i, (k, v)) in rows.iter().enumerate() {
        let y = table.y + i as f32 * row_h;
        if i > 0 {
            p.fill(rect(table.x + 14.0, y, table.w - 28.0, 1.0), 0.0, subtle_border(pal, high_contrast, 0.06, 0.06));
        }
        let key_w = 104.0f32.min(table.w * 0.34);
        p.text(k, rect(table.x + 14.0, y, key_w, row_h), TextStyle { size: 11.5, weight: 500, align: Align::Left, color: if high_contrast { pal.text } else { pal.dim }, wrap: false });
        p.text(v, rect(table.x + 14.0 + key_w + 8.0, y, (table.w - 28.0 - key_w - 8.0).max(40.0), row_h), TextStyle { size: 12.0, weight: 500, align: Align::Right, color: pal.text, wrap: false });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rects_overlap(a: Rect, b: Rect) -> bool {
        a.x < b.x + b.w - 0.01 && b.x < a.x + a.w - 0.01 && a.y < b.y + b.h - 0.01 && b.y < a.y + a.h - 0.01
    }

    #[test]
    fn layout_has_zero_overlaps_at_standard_and_narrow_viewports() {
        for (w, h) in [(1000.0, 680.0), (640.0, 420.0)] {
            let l = QuickLookLayout::new(w, h);
            assert!(l.modal.x >= 0.0 && l.modal.y >= 0.0);
            assert!(l.modal.x + l.modal.w <= w + 0.01);
            assert!(l.modal.y + l.modal.h <= h + 0.01);
            assert!(!rects_overlap(l.title, l.open_btn), "title overlaps open at {w}x{h}");
            assert!(!rects_overlap(l.open_btn, l.close), "open overlaps close at {w}x{h}");
            assert!(l.header.y + l.header.h < l.body.y, "header overlaps body at {w}x{h}");
            assert!(l.body.y + l.body.h <= l.footer.y + 0.01, "body overlaps footer at {w}x{h}");
            assert!(l.footer.y + l.footer.h <= l.modal.y + l.modal.h + 0.01);
        }
    }

    #[test]
    fn keyboard_pointer_scroll_and_bitmap_disposal_work() {
        let (w, h) = (1000.0, 680.0);
        let l = QuickLookLayout::new(w, h);
        let mut img = QuickLookOverlay::preview_image();
        assert_eq!(img.key(0x28, w, h), QuickLookAction::Step(1));
        assert_eq!(img.key(0x26, w, h), QuickLookAction::Step(-1));
        assert_eq!(img.key(0x27, w, h), QuickLookAction::Step(1));
        assert_eq!(img.key(0x25, w, h), QuickLookAction::Step(-1));
        assert_eq!(img.key(0x0D, w, h), QuickLookAction::Open(img.path.clone()));
        assert_eq!(img.key(0x20, w, h), QuickLookAction::Close);
        assert_eq!(img.key(0x1B, w, h), QuickLookAction::Close);

        let mid = |r: Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let (ox, oy) = mid(l.open_btn);
        assert_eq!(img.click(ox, oy, w, h), QuickLookAction::Open(img.path.clone()));
        let (cx, cy) = mid(l.close);
        assert_eq!(img.click(cx, cy, w, h), QuickLookAction::Close);
        assert_eq!(img.click(4.0, 4.0, w, h), QuickLookAction::Close);
        let (bx, by) = mid(l.body);
        assert_eq!(img.click(bx, by, w, h), QuickLookAction::Consumed);

        // Switching items disposes the previous image bitmap cleanly.
        img.switch_to(PathBuf::from(r"C:\next.txt"), "next.txt".into(), false, Some(10), None, Some((4, 9)));
        assert!(matches!(img.content, QuickLookContent::Loading));

        // Text scroll via wheel and PgDn/End/Home.
        let mut txt = QuickLookOverlay::preview_text();
        assert!(txt.is_text());
        assert_eq!(txt.scroll.top, 0);
        assert!(txt.wheel(-120, 640.0, 420.0));
        assert!(txt.scroll.top > 0);
        assert_eq!(txt.key(0x24, 640.0, 420.0), QuickLookAction::Changed);
        assert_eq!(txt.scroll.top, 0);
    }

    #[test]
    fn preview_fixtures_are_deterministic() {
        let img = QuickLookOverlay::preview_image();
        let txt = QuickLookOverlay::preview_text();
        let dir = QuickLookOverlay::preview_folder();
        assert!(matches!(img.content, QuickLookContent::Image { orig_width: 1920, orig_height: 1200, .. }));
        assert!(matches!(txt.content, QuickLookContent::Text(ref t) if t.truncated && !t.lines.is_empty()));
        assert!(matches!(dir.content, QuickLookContent::Folder(ref f) if f.items == 18));
    }

    #[test]
    fn all_new_quicklook_keys_exist_in_every_shipped_locale() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../files-core/src/lang");
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("txt") && p.file_name().and_then(|n| n.to_str()) != Some("en.txt"))
            .collect();
        files.sort();
        assert_eq!(files.len(), 39);
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            for key in NEW_QUICKLOOK_LOCALE_KEYS {
                let matches: Vec<&str> = text.lines().filter(|l| !l.starts_with('@')).filter_map(|l| l.split_once(" = ")).filter(|(k, _)| *k == *key).map(|(_, v)| v).collect();
                assert_eq!(matches.len(), 1, "{name}: expected exactly one entry for {key}");
                let value = matches[0].trim();
                assert!(!value.is_empty(), "{name}: empty translation for {key}");
                assert_eq!(value.matches("{}").count(), key.matches("{}").count(), "{name}: placeholder mismatch for {key}");
            }
        }
    }
}
