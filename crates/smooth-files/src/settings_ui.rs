//! Calm Fluent Glass Settings sheet.
//! Pure state, deterministic shared layout/hit-testing, keyboard navigation and painting.
//! Opens and closes instantaneously (0 ms, no animations).

use smooth_compose::{Align, Painter, TextStyle};
use smooth_core::color::{rgb, Color, Palette};
use smooth_core::config::{AppConfig, Glass, StartupMode, ThemePreference, TransferConcurrency, TransferVerify};
use smooth_core::i18n::tr;
use smooth_core::{rect, Rect};

pub const ROW_COUNT: usize = 7;

/// Row indices for keyboard focus and UIA exposure.
pub const ROW_THEME: usize = 0;
pub const ROW_GLASS: usize = 1;
pub const ROW_STARTUP: usize = 2;
pub const ROW_SHOW_HIDDEN: usize = 3;
pub const ROW_VERIFY: usize = 4;
pub const ROW_CONCURRENCY: usize = 5;
pub const ROW_WIN_E: usize = 6;

/// New localization keys introduced for Milestone M2 Settings sheet and commands.
/// Existing shared keys (`Settings`, `Appearance`, `Theme`, `Dark`, `Light`, `Glass`,
/// `Home`, `Off`, `On`, `Speed`, `Auto`, `Balanced`, `Close`, `Open settings`) are reused directly.
#[cfg(test)]
pub const NEW_SETTINGS_LOCALE_KEYS: &[&str] =
    &["System", "Browsing", "Startup", "Restore session", "Show hidden files", "Transfers", "Verification", "Quick", "Low", "High", "Behavior", "Open with Win+E in background", "Toggle hidden files"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsAction {
    None,
    Consumed,
    Changed,
    Close,
    SetTheme(ThemePreference),
    SetGlass(Glass),
    SetStartup(StartupMode),
    SetShowHidden(bool),
    SetTransferVerify(TransferVerify),
    SetTransferConcurrency(TransferConcurrency),
    SetWinEBackground(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub struct SettingsA11yItem {
    pub label: String,
    pub value: String,
    pub rect: Rect,
    pub focused: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsSheet {
    pub config: AppConfig,
    pub focus: usize,
}

impl SettingsSheet {
    pub fn new(config: AppConfig) -> Self {
        Self { config, focus: 0 }
    }

    /// Deterministic preview fixture for `--preview settings`.
    pub fn preview() -> Self {
        Self {
            config: AppConfig {
                theme: ThemePreference::System,
                glass: Glass::Live,
                startup: StartupMode::RestoreSession,
                show_hidden: false,
                transfer_verify: TransferVerify::Quick,
                transfer_concurrency: TransferConcurrency::Balanced,
                win_e_background: false,
            },
            focus: ROW_THEME,
        }
    }

    fn glass_on(&self) -> bool {
        self.config.glass != Glass::Solid
    }

    fn set_theme(&mut self, value: ThemePreference) -> SettingsAction {
        if self.config.theme == value {
            return SettingsAction::Changed;
        }
        self.config.theme = value;
        SettingsAction::SetTheme(value)
    }

    fn set_glass_on(&mut self, on: bool) -> SettingsAction {
        let next = if on { Glass::Live } else { Glass::Solid };
        if self.glass_on() == on && self.config.glass == next {
            return SettingsAction::Changed;
        }
        self.config.glass = next;
        SettingsAction::SetGlass(next)
    }

    fn set_startup(&mut self, value: StartupMode) -> SettingsAction {
        if self.config.startup == value {
            return SettingsAction::Changed;
        }
        self.config.startup = value.clone();
        SettingsAction::SetStartup(value)
    }

    fn set_show_hidden(&mut self, value: bool) -> SettingsAction {
        if self.config.show_hidden == value {
            return SettingsAction::Changed;
        }
        self.config.show_hidden = value;
        SettingsAction::SetShowHidden(value)
    }

    fn set_verify(&mut self, value: TransferVerify) -> SettingsAction {
        if self.config.transfer_verify == value {
            return SettingsAction::Changed;
        }
        self.config.transfer_verify = value;
        SettingsAction::SetTransferVerify(value)
    }

    fn set_concurrency(&mut self, value: TransferConcurrency) -> SettingsAction {
        if self.config.transfer_concurrency == value {
            return SettingsAction::Changed;
        }
        self.config.transfer_concurrency = value;
        SettingsAction::SetTransferConcurrency(value)
    }

    fn set_win_e(&mut self, value: bool) -> SettingsAction {
        if self.config.win_e_background == value {
            return SettingsAction::Changed;
        }
        self.config.win_e_background = value;
        SettingsAction::SetWinEBackground(value)
    }

    fn step_focused(&mut self, delta: i32, wrap: bool) -> SettingsAction {
        match self.focus {
            ROW_THEME => {
                let items = [ThemePreference::System, ThemePreference::Dark, ThemePreference::Light];
                let idx = items.iter().position(|&v| v == self.config.theme).unwrap_or(0);
                let next = step_index(idx, items.len(), delta, wrap);
                self.set_theme(items[next])
            }
            ROW_GLASS => {
                let next = if wrap { !self.glass_on() } else { delta > 0 };
                self.set_glass_on(next)
            }
            ROW_STARTUP => {
                let idx = match self.config.startup {
                    StartupMode::Home => 1,
                    StartupMode::RestoreSession | StartupMode::Custom(_) => 0,
                };
                let next = step_index(idx, 2, delta, wrap);
                self.set_startup(if next == 0 { StartupMode::RestoreSession } else { StartupMode::Home })
            }
            ROW_SHOW_HIDDEN => {
                let next = if wrap { !self.config.show_hidden } else { delta > 0 };
                self.set_show_hidden(next)
            }
            ROW_VERIFY => {
                let items = [TransferVerify::Off, TransferVerify::Quick];
                let idx = items.iter().position(|&v| v == self.config.transfer_verify).unwrap_or(0);
                let next = step_index(idx, items.len(), delta, wrap);
                self.set_verify(items[next])
            }
            ROW_CONCURRENCY => {
                let items = [TransferConcurrency::Auto, TransferConcurrency::Low, TransferConcurrency::Balanced, TransferConcurrency::High];
                let idx = items.iter().position(|&v| v == self.config.transfer_concurrency).unwrap_or(0);
                let next = step_index(idx, items.len(), delta, wrap);
                self.set_concurrency(items[next])
            }
            ROW_WIN_E => {
                let next = if wrap { !self.config.win_e_background } else { delta > 0 };
                self.set_win_e(next)
            }
            _ => SettingsAction::None,
        }
    }

    pub fn key(&mut self, vk: u16, shift: bool) -> SettingsAction {
        match vk {
            0x1B => SettingsAction::Close,
            0x09 => {
                self.focus = if shift { (self.focus + ROW_COUNT - 1) % ROW_COUNT } else { (self.focus + 1) % ROW_COUNT };
                SettingsAction::Changed
            }
            0x26 => {
                self.focus = (self.focus + ROW_COUNT - 1) % ROW_COUNT;
                SettingsAction::Changed
            }
            0x28 => {
                self.focus = (self.focus + 1) % ROW_COUNT;
                SettingsAction::Changed
            }
            0x24 => {
                self.focus = 0;
                SettingsAction::Changed
            }
            0x23 => {
                self.focus = ROW_COUNT - 1;
                SettingsAction::Changed
            }
            0x25 => self.step_focused(-1, false),
            0x27 => self.step_focused(1, false),
            0x20 | 0x0D => self.step_focused(1, true),
            _ => SettingsAction::None,
        }
    }

    pub fn click(&mut self, x: f32, y: f32, w: f32, h: f32) -> SettingsAction {
        let l = SettingsLayout::new(w, h);
        if !l.modal.contains(x, y) || l.close.contains(x, y) {
            return SettingsAction::Close;
        }
        // Theme segmented control
        for (i, seg) in l.theme_segments.iter().enumerate() {
            if seg.contains(x, y) {
                self.focus = ROW_THEME;
                let choice = [ThemePreference::System, ThemePreference::Dark, ThemePreference::Light][i];
                return self.set_theme(choice);
            }
        }
        // Glass toggle row
        if l.rows[ROW_GLASS].contains(x, y) {
            self.focus = ROW_GLASS;
            return self.set_glass_on(!self.glass_on());
        }
        // Startup segmented control
        for (i, seg) in l.startup_segments.iter().enumerate() {
            if seg.contains(x, y) {
                self.focus = ROW_STARTUP;
                return self.set_startup(if i == 0 { StartupMode::RestoreSession } else { StartupMode::Home });
            }
        }
        // Show hidden files toggle row
        if l.rows[ROW_SHOW_HIDDEN].contains(x, y) {
            self.focus = ROW_SHOW_HIDDEN;
            return self.set_show_hidden(!self.config.show_hidden);
        }
        // Verification segmented control
        for (i, seg) in l.verify_segments.iter().enumerate() {
            if seg.contains(x, y) {
                self.focus = ROW_VERIFY;
                return self.set_verify(if i == 0 { TransferVerify::Off } else { TransferVerify::Quick });
            }
        }
        // Speed / Concurrency segmented control
        for (i, seg) in l.concurrency_segments.iter().enumerate() {
            if seg.contains(x, y) {
                self.focus = ROW_CONCURRENCY;
                let choice = [TransferConcurrency::Auto, TransferConcurrency::Low, TransferConcurrency::Balanced, TransferConcurrency::High][i];
                return self.set_concurrency(choice);
            }
        }
        // Open with Win+E in background toggle row
        if l.rows[ROW_WIN_E].contains(x, y) {
            self.focus = ROW_WIN_E;
            return self.set_win_e(!self.config.win_e_background);
        }
        // Clicking row label focuses that row without closing.
        for (idx, row) in l.rows.iter().enumerate() {
            if row.contains(x, y) {
                self.focus = idx;
                return SettingsAction::Changed;
            }
        }
        SettingsAction::Consumed
    }

    /// Accessibility snapshot for UIA tree exposure.
    pub fn accessibility_items(&self, w: f32, h: f32) -> Vec<SettingsA11yItem> {
        let l = SettingsLayout::new(w, h);
        let theme_val = match self.config.theme {
            ThemePreference::System => tr("System"),
            ThemePreference::Dark => tr("Dark"),
            ThemePreference::Light => tr("Light"),
        };
        let glass_val = if self.glass_on() { tr("On") } else { tr("Off") };
        let startup_val = match &self.config.startup {
            StartupMode::RestoreSession => tr("Restore session").to_string(),
            StartupMode::Home => tr("Home").to_string(),
            StartupMode::Custom(p) => p.display().to_string(),
        };
        let hidden_val = if self.config.show_hidden { tr("On") } else { tr("Off") };
        let verify_val = match self.config.transfer_verify {
            TransferVerify::Off => tr("Off"),
            TransferVerify::Quick => tr("Quick"),
        };
        let speed_val = match self.config.transfer_concurrency {
            TransferConcurrency::Auto => tr("Auto"),
            TransferConcurrency::Low => tr("Low"),
            TransferConcurrency::Balanced => tr("Balanced"),
            TransferConcurrency::High => tr("High"),
        };
        let win_e_val = if self.config.win_e_background { tr("On") } else { tr("Off") };

        vec![
            SettingsA11yItem { label: tr("Theme").to_string(), value: theme_val.to_string(), rect: l.rows[ROW_THEME], focused: self.focus == ROW_THEME },
            SettingsA11yItem { label: tr("Glass").to_string(), value: glass_val.to_string(), rect: l.rows[ROW_GLASS], focused: self.focus == ROW_GLASS },
            SettingsA11yItem { label: tr("Startup").to_string(), value: startup_val, rect: l.rows[ROW_STARTUP], focused: self.focus == ROW_STARTUP },
            SettingsA11yItem { label: tr("Show hidden files").to_string(), value: hidden_val.to_string(), rect: l.rows[ROW_SHOW_HIDDEN], focused: self.focus == ROW_SHOW_HIDDEN },
            SettingsA11yItem { label: tr("Verification").to_string(), value: verify_val.to_string(), rect: l.rows[ROW_VERIFY], focused: self.focus == ROW_VERIFY },
            SettingsA11yItem { label: tr("Speed").to_string(), value: speed_val.to_string(), rect: l.rows[ROW_CONCURRENCY], focused: self.focus == ROW_CONCURRENCY },
            SettingsA11yItem { label: tr("Open with Win+E in background").to_string(), value: win_e_val.to_string(), rect: l.rows[ROW_WIN_E], focused: self.focus == ROW_WIN_E },
        ]
    }
}

fn step_index(current: usize, len: usize, delta: i32, wrap: bool) -> usize {
    if len == 0 {
        return 0;
    }
    if wrap {
        if delta >= 0 {
            (current + (delta as usize)) % len
        } else {
            (current + len - (delta.unsigned_abs() as usize % len)) % len
        }
    } else if delta >= 0 {
        current.saturating_add(delta as usize).min(len - 1)
    } else {
        current.saturating_sub(delta.unsigned_abs() as usize)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SettingsLayout {
    pub modal: Rect,
    pub header: Rect,
    pub close: Rect,
    pub sections: [Rect; 4],
    pub cards: [Rect; 4],
    pub rows: [Rect; ROW_COUNT],
    pub labels: [Rect; ROW_COUNT],
    pub controls: [Rect; ROW_COUNT],
    pub theme_segments: [Rect; 3],
    pub startup_segments: [Rect; 2],
    pub verify_segments: [Rect; 2],
    pub concurrency_segments: [Rect; 4],
}

fn split_segments<const N: usize>(bounds: Rect) -> [Rect; N] {
    let inset = 2.0;
    let inner_x = bounds.x + inset;
    let inner_y = bounds.y + inset;
    let inner_h = (bounds.h - inset * 2.0).max(16.0);
    let gap = 2.0;
    let total_w = (bounds.w - inset * 2.0 - gap * ((N - 1) as f32)).max(N as f32 * 20.0);
    let seg_w = total_w / (N as f32);
    let mut out = [rect(0.0, 0.0, 0.0, 0.0); N];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = rect(inner_x + (i as f32) * (seg_w + gap), inner_y, seg_w, inner_h);
    }
    out
}

impl SettingsLayout {
    pub fn new(w: f32, h: f32) -> Self {
        let mw = 640.0f32.min((w - 32.0).max(320.0));
        let mh = 548.0f32.min((h - 16.0).max(360.0));
        let modal = rect(((w - mw) / 2.0).max(0.0), ((h - mh) / 2.0).max(0.0), mw, mh);

        let compact = mh < 480.0;
        let pad_x = if compact { 18.0 } else { 24.0 };
        let header_h = if compact { 40.0 } else { 54.0 };
        let top_gap = if compact { 6.0 } else { 10.0 };
        let bottom_pad = if compact { 10.0 } else { 18.0 };
        let sec_h = if compact { 16.0 } else { 20.0 };
        let sec_gap = if compact { 6.0 } else { 12.0 };
        let sec_title_gap = if compact { 2.0 } else { 4.0 };

        let avail_for_rows = (mh - header_h - top_gap - bottom_pad - sec_h * 4.0 - sec_title_gap * 4.0 - sec_gap * 3.0).max(ROW_COUNT as f32 * 26.0);
        let row_h = (avail_for_rows / ROW_COUNT as f32).min(46.0);

        let header = rect(modal.x, modal.y, modal.w, header_h);
        let close_sz = if compact { 26.0 } else { 28.0 };
        let close = rect(modal.x + modal.w - pad_x - close_sz, modal.y + (header_h - close_sz) / 2.0, close_sz, close_sz);

        let content_x = modal.x + pad_x;
        let content_w = (modal.w - pad_x * 2.0).max(200.0);

        let section_counts = [2usize, 2, 2, 1];
        let mut sections = [rect(0.0, 0.0, 0.0, 0.0); 4];
        let mut cards = [rect(0.0, 0.0, 0.0, 0.0); 4];
        let mut rows = [rect(0.0, 0.0, 0.0, 0.0); ROW_COUNT];

        let mut y = modal.y + header_h + top_gap;
        let mut row_idx = 0usize;
        for (s, &count) in section_counts.iter().enumerate() {
            sections[s] = rect(content_x + 2.0, y, content_w - 4.0, sec_h);
            y += sec_h + sec_title_gap;
            let card_y = y;
            let card_h = row_h * (count as f32);
            cards[s] = rect(content_x, card_y, content_w, card_h);
            for _ in 0..count {
                rows[row_idx] = rect(content_x, y, content_w, row_h);
                y += row_h;
                row_idx += 1;
            }
            if s + 1 < section_counts.len() {
                y += sec_gap;
            }
        }

        let seg_h = (if compact { 26.0f32 } else { 30.0f32 }).min(row_h - 6.0);
        let toggle_w = 42.0;
        let toggle_h = 22.0;
        let inner_pad = 14.0;
        let label_gap = 12.0;

        let desired_ctrl_w = [
            246.0f32.min(content_w * 0.50), // Theme (3)
            toggle_w,                       // Glass
            296.0f32.min(content_w * 0.56), // Startup (2)
            toggle_w,                       // Show hidden files
            204.0f32.min(content_w * 0.44), // Verification (2)
            336.0f32.min(content_w * 0.62), // Speed (4)
            toggle_w,                       // Win+E
        ];
        let ctrl_h_for = [seg_h, toggle_h, seg_h, toggle_h, seg_h, seg_h, toggle_h];

        let mut labels = [rect(0.0, 0.0, 0.0, 0.0); ROW_COUNT];
        let mut controls = [rect(0.0, 0.0, 0.0, 0.0); ROW_COUNT];
        for i in 0..ROW_COUNT {
            let r = rows[i];
            let cw = desired_ctrl_w[i];
            let ch = ctrl_h_for[i];
            let cx = r.x + r.w - inner_pad - cw;
            let cy = r.y + (r.h - ch) / 2.0;
            controls[i] = rect(cx, cy, cw, ch);
            let lx = r.x + inner_pad;
            let lw = (cx - label_gap - lx).max(60.0);
            labels[i] = rect(lx, r.y, lw, r.h);
        }

        let theme_segments = split_segments::<3>(controls[ROW_THEME]);
        let startup_segments = split_segments::<2>(controls[ROW_STARTUP]);
        let verify_segments = split_segments::<2>(controls[ROW_VERIFY]);
        let concurrency_segments = split_segments::<4>(controls[ROW_CONCURRENCY]);

        Self { modal, header, close, sections, cards, rows, labels, controls, theme_segments, startup_segments, verify_segments, concurrency_segments }
    }
}

fn sheet_surface(pal: &Palette, high_contrast: bool) -> (Color, Color) {
    if high_contrast {
        (pal.solid, pal.line)
    } else if pal.dark {
        (pal.solid.alpha(0.93), rgb(0xFFFFFF).alpha(0.14))
    } else {
        (pal.solid, rgb(0x000000).alpha(0.11))
    }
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

#[allow(clippy::too_many_arguments)]
fn paint_segmented(p: &mut Painter, track: Rect, segments: &[Rect], labels: &[&str], selected: usize, pal: &Palette, high_contrast: bool, compact: bool) {
    p.fill(
        track,
        8.0,
        if high_contrast {
            pal.card
        } else if pal.dark {
            rgb(0x000000).alpha(0.28)
        } else {
            rgb(0x000000).alpha(0.05)
        },
    );
    p.stroke(track, 8.0, 1.0, subtle_border(pal, high_contrast, 0.09, 0.085));

    let font_size = if compact { 11.0 } else { 11.5 };
    for (i, (&seg, &label)) in segments.iter().zip(labels.iter()).enumerate() {
        let active = i == selected;
        if active {
            let fill = if high_contrast {
                pal.accent
            } else if pal.dark {
                pal.accent.alpha(0.26)
            } else {
                pal.solid
            };
            let border = if high_contrast {
                pal.accent
            } else if pal.dark {
                pal.accent.alpha(0.85)
            } else {
                pal.accent.alpha(0.70)
            };
            p.fill(seg, 6.5, fill);
            p.stroke(seg, 6.5, 1.2, border);
        }
        let color = if active {
            if high_contrast {
                pal.on_accent
            } else {
                pal.text
            }
        } else if high_contrast {
            pal.text
        } else {
            pal.dim
        };
        p.text(label, rect(seg.x + 4.0, seg.y, (seg.w - 8.0).max(8.0), seg.h), TextStyle { size: font_size, weight: if active { 600 } else { 450 }, align: Align::Center, color, wrap: false });
    }
}

fn paint_toggle(p: &mut Painter, r: Rect, on: bool, pal: &Palette, high_contrast: bool) {
    let radius = r.h / 2.0;
    if on {
        p.fill(r, radius, pal.accent);
        if high_contrast {
            p.stroke(r, radius, 1.2, pal.line);
        }
        let knob = r.h - 6.0;
        let kx = r.x + r.w - knob - 3.0;
        let ky = r.y + 3.0;
        let knob_color = if high_contrast { pal.on_accent } else { rgb(0xFFFFFF) };
        p.fill(rect(kx, ky, knob, knob), knob / 2.0, knob_color);
    } else {
        p.fill(
            r,
            radius,
            if high_contrast {
                pal.card
            } else if pal.dark {
                rgb(0xFFFFFF).alpha(0.06)
            } else {
                rgb(0x000000).alpha(0.055)
            },
        );
        p.stroke(r, radius, 1.2, if high_contrast { pal.line } else { pal.dim.alpha(0.55) });
        let knob = r.h - 8.0;
        let kx = r.x + 4.0;
        let ky = r.y + 4.0;
        p.fill(rect(kx, ky, knob, knob), knob / 2.0, if high_contrast { pal.text } else { pal.dim });
    }
}

pub fn paint_settings_sheet(p: &mut Painter, sheet: &SettingsSheet, w: f32, h: f32, pal: &Palette, high_contrast: bool) {
    let l = SettingsLayout::new(w, h);
    let compact = l.modal.h < 480.0;

    // Backdrop scrim
    p.fill(
        rect(0.0, 0.0, w, h),
        0.0,
        Color::BLACK.alpha(if high_contrast {
            0.72
        } else if pal.dark {
            0.60
        } else {
            0.34
        }),
    );

    let (surface, border) = sheet_surface(pal, high_contrast);
    if !high_contrast {
        let (a1, a2) = if pal.dark { (0.30, 0.16) } else { (0.14, 0.065) };
        p.fill(rect(l.modal.x, l.modal.y + 14.0, l.modal.w, l.modal.h), 18.0, Color::BLACK.alpha(a1));
        p.fill(rect(l.modal.x, l.modal.y + 6.0, l.modal.w, l.modal.h), 18.0, Color::BLACK.alpha(a2));
    }
    p.fill(l.modal, 18.0, surface);
    p.stroke(l.modal, 18.0, if high_contrast { 1.5 } else { 1.0 }, border);

    // Header
    let pad_x = if compact { 18.0 } else { 24.0 };
    p.text(
        tr("Settings"),
        rect(l.header.x + pad_x, l.header.y, l.header.w - pad_x * 2.0 - l.close.w - 8.0, l.header.h),
        TextStyle { size: if compact { 16.0 } else { 18.0 }, weight: 600, align: Align::Left, color: pal.text, wrap: false },
    );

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

    // Subtle header divider
    p.fill(rect(l.modal.x + 1.0, l.header.y + l.header.h - 1.0, l.modal.w - 2.0, 1.0), 0.0, subtle_border(pal, high_contrast, 0.08, 0.07));

    // Section titles and grouped Fluent cards
    let section_titles = [tr("Appearance"), tr("Browsing"), tr("Transfers"), tr("Behavior")];
    let card_fill = if high_contrast {
        pal.card
    } else if pal.dark {
        rgb(0xFFFFFF).alpha(0.04)
    } else {
        rgb(0x000000).alpha(0.025)
    };
    let card_border = subtle_border(pal, high_contrast, 0.085, 0.08);
    let inner_divider = subtle_border(pal, high_contrast, 0.06, 0.06);
    let section_counts = [2usize, 2, 2, 1];
    let mut row_cursor = 0usize;
    for (s, &title) in section_titles.iter().enumerate() {
        p.text(title, l.sections[s], TextStyle { size: if compact { 10.5 } else { 11.0 }, weight: 600, align: Align::Left, color: if high_contrast { pal.text } else { pal.dim }, wrap: false });
        let card = l.cards[s];
        p.fill(card, 10.0, card_fill);
        p.stroke(card, 10.0, 1.0, card_border);
        let count = section_counts[s];
        if count > 1 {
            for k in 1..count {
                let divider_y = l.rows[row_cursor + k].y;
                p.fill(rect(card.x + 14.0, divider_y, card.w - 28.0, 1.0), 0.0, inner_divider);
            }
        }
        row_cursor += count;
    }

    // Row focus highlight + labels
    let row_labels = [tr("Theme"), tr("Glass"), tr("Startup"), tr("Show hidden files"), tr("Verification"), tr("Speed"), tr("Open with Win+E in background")];
    let label_size = if compact { 12.0 } else { 13.0 };
    for (idx, &label) in row_labels.iter().enumerate() {
        let r = l.rows[idx];
        if sheet.focus == idx {
            let focus_rect = rect(r.x + 2.0, r.y + 2.0, r.w - 4.0, r.h - 4.0);
            p.fill(focus_rect, 8.0, if high_contrast { pal.track } else { pal.accent.alpha(if pal.dark { 0.11 } else { 0.065 }) });
            p.stroke(focus_rect, 8.0, 1.4, pal.accent);
        }
        p.text(label, l.labels[idx], TextStyle { size: label_size, weight: 500, align: Align::Left, color: pal.text, wrap: false });
    }

    // Controls
    let theme_idx = match sheet.config.theme {
        ThemePreference::System => 0,
        ThemePreference::Dark => 1,
        ThemePreference::Light => 2,
    };
    paint_segmented(p, l.controls[ROW_THEME], &l.theme_segments, &[tr("System"), tr("Dark"), tr("Light")], theme_idx, pal, high_contrast, compact);

    paint_toggle(p, l.controls[ROW_GLASS], sheet.glass_on(), pal, high_contrast);

    let startup_idx = match sheet.config.startup {
        StartupMode::Home => 1,
        StartupMode::RestoreSession | StartupMode::Custom(_) => 0,
    };
    paint_segmented(p, l.controls[ROW_STARTUP], &l.startup_segments, &[tr("Restore session"), tr("Home")], startup_idx, pal, high_contrast, compact);

    paint_toggle(p, l.controls[ROW_SHOW_HIDDEN], sheet.config.show_hidden, pal, high_contrast);

    let verify_idx = match sheet.config.transfer_verify {
        TransferVerify::Off => 0,
        TransferVerify::Quick => 1,
    };
    paint_segmented(p, l.controls[ROW_VERIFY], &l.verify_segments, &[tr("Off"), tr("Quick")], verify_idx, pal, high_contrast, compact);

    let speed_idx = match sheet.config.transfer_concurrency {
        TransferConcurrency::Auto => 0,
        TransferConcurrency::Low => 1,
        TransferConcurrency::Balanced => 2,
        TransferConcurrency::High => 3,
    };
    paint_segmented(p, l.controls[ROW_CONCURRENCY], &l.concurrency_segments, &[tr("Auto"), tr("Low"), tr("Balanced"), tr("High")], speed_idx, pal, high_contrast, compact);

    paint_toggle(p, l.controls[ROW_WIN_E], sheet.config.win_e_background, pal, high_contrast);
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
            let l = SettingsLayout::new(w, h);
            assert!(l.modal.x >= 0.0 && l.modal.y >= 0.0);
            assert!(l.modal.x + l.modal.w <= w + 0.01);
            assert!(l.modal.y + l.modal.h <= h + 0.01);
            assert!(l.close.x + l.close.w <= l.modal.x + l.modal.w);
            assert!(l.header.y + l.header.h < l.sections[0].y);

            for s in 0..4 {
                assert!(l.sections[s].y + l.sections[s].h <= l.cards[s].y + 0.01, "section {s} overlaps card at {w}x{h}");
                if s + 1 < 4 {
                    assert!(l.cards[s].y + l.cards[s].h < l.sections[s + 1].y, "card {s} overlaps next section at {w}x{h}");
                }
            }
            assert!(l.cards[3].y + l.cards[3].h <= l.modal.y + l.modal.h - 4.0, "last card clips bottom at {w}x{h}");

            for i in 0..ROW_COUNT {
                assert!(!rects_overlap(l.labels[i], l.controls[i]), "row {i} label overlaps control at {w}x{h}");
                assert!(l.controls[i].x + l.controls[i].w <= l.rows[i].x + l.rows[i].w, "row {i} control clips right at {w}x{h}");
                for j in (i + 1)..ROW_COUNT {
                    assert!(!rects_overlap(l.rows[i], l.rows[j]), "rows {i} and {j} overlap at {w}x{h}");
                }
            }
            for segs in [&l.theme_segments[..], &l.startup_segments[..], &l.verify_segments[..], &l.concurrency_segments[..]] {
                for pair in segs.windows(2) {
                    assert!(pair[0].x + pair[0].w <= pair[1].x + 0.01, "segments overlap at {w}x{h}");
                }
            }
        }
    }

    #[test]
    fn keyboard_navigation_and_state_transitions_work() {
        let mut s = SettingsSheet::new(AppConfig::default());
        assert_eq!(s.focus, ROW_THEME);
        // Right steps Theme System -> Dark -> Light (clamped)
        assert_eq!(s.key(0x27, false), SettingsAction::SetTheme(ThemePreference::Dark));
        assert_eq!(s.config.theme, ThemePreference::Dark);
        assert_eq!(s.key(0x27, false), SettingsAction::SetTheme(ThemePreference::Light));
        assert_eq!(s.key(0x27, false), SettingsAction::Changed);
        // Space wraps Light -> System
        assert_eq!(s.key(0x20, false), SettingsAction::SetTheme(ThemePreference::System));
        // Down -> Glass toggle
        assert_eq!(s.key(0x28, false), SettingsAction::Changed);
        assert_eq!(s.focus, ROW_GLASS);
        assert_eq!(s.key(0x0D, false), SettingsAction::SetGlass(Glass::Solid));
        assert_eq!(s.config.glass, Glass::Solid);
        // Tab walks through remaining rows
        assert_eq!(s.key(0x09, false), SettingsAction::Changed);
        assert_eq!(s.focus, ROW_STARTUP);
        assert_eq!(s.key(0x27, false), SettingsAction::SetStartup(StartupMode::Home));
        assert_eq!(s.key(0x09, false), SettingsAction::Changed);
        assert_eq!(s.focus, ROW_SHOW_HIDDEN);
        assert_eq!(s.key(0x20, false), SettingsAction::SetShowHidden(true));
        assert_eq!(s.key(0x09, false), SettingsAction::Changed);
        assert_eq!(s.focus, ROW_VERIFY);
        assert_eq!(s.key(0x27, false), SettingsAction::SetTransferVerify(TransferVerify::Quick));
        assert_eq!(s.key(0x09, false), SettingsAction::Changed);
        assert_eq!(s.focus, ROW_CONCURRENCY);
        assert_eq!(s.key(0x27, false), SettingsAction::SetTransferConcurrency(TransferConcurrency::Low));
        assert_eq!(s.key(0x27, false), SettingsAction::SetTransferConcurrency(TransferConcurrency::Balanced));
        assert_eq!(s.key(0x27, false), SettingsAction::SetTransferConcurrency(TransferConcurrency::High));
        assert_eq!(s.key(0x09, false), SettingsAction::Changed);
        assert_eq!(s.focus, ROW_WIN_E);
        assert_eq!(s.key(0x20, false), SettingsAction::SetWinEBackground(true));
        assert!(s.config.win_e_background);
        // Shift+Tab walks backward
        assert_eq!(s.key(0x09, true), SettingsAction::Changed);
        assert_eq!(s.focus, ROW_CONCURRENCY);
        // Escape closes instantaneously
        assert_eq!(s.key(0x1B, false), SettingsAction::Close);
    }

    #[test]
    fn pointer_hit_testing_matches_layout_and_toggles_cleanly() {
        let (w, h) = (1000.0, 680.0);
        let l = SettingsLayout::new(w, h);
        let mut s = SettingsSheet::new(AppConfig::default());

        let mid = |r: Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let (x, y) = mid(l.theme_segments[2]);
        assert_eq!(s.click(x, y, w, h), SettingsAction::SetTheme(ThemePreference::Light));
        let (x, y) = mid(l.controls[ROW_GLASS]);
        assert_eq!(s.click(x, y, w, h), SettingsAction::SetGlass(Glass::Solid));
        let (x, y) = mid(l.startup_segments[1]);
        assert_eq!(s.click(x, y, w, h), SettingsAction::SetStartup(StartupMode::Home));
        let (x, y) = mid(l.rows[ROW_SHOW_HIDDEN]);
        assert_eq!(s.click(x, y, w, h), SettingsAction::SetShowHidden(true));
        let (x, y) = mid(l.verify_segments[1]);
        assert_eq!(s.click(x, y, w, h), SettingsAction::SetTransferVerify(TransferVerify::Quick));
        let (x, y) = mid(l.concurrency_segments[3]);
        assert_eq!(s.click(x, y, w, h), SettingsAction::SetTransferConcurrency(TransferConcurrency::High));
        let (x, y) = mid(l.controls[ROW_WIN_E]);
        assert_eq!(s.click(x, y, w, h), SettingsAction::SetWinEBackground(true));
        // Close button closes
        let (x, y) = mid(l.close);
        assert_eq!(s.click(x, y, w, h), SettingsAction::Close);
        // Backdrop outside modal closes
        assert_eq!(s.click(4.0, 4.0, w, h), SettingsAction::Close);
    }

    #[test]
    fn preview_fixture_is_deterministic_and_accessibility_covers_all_rows() {
        let a = SettingsSheet::preview();
        let b = SettingsSheet::preview();
        assert_eq!(a, b);
        let items = a.accessibility_items(1000.0, 680.0);
        assert_eq!(items.len(), ROW_COUNT);
        assert!(items[0].focused);
        assert!(items.iter().skip(1).all(|item| !item.focused));
    }

    #[test]
    fn all_new_settings_keys_exist_in_every_shipped_locale() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../files-core/src/lang");
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("txt") && p.file_name().and_then(|n| n.to_str()) != Some("en.txt"))
            .collect();
        files.sort();
        assert_eq!(files.len(), 39, "expected 39 translated locale files beside the English source catalog");
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            for key in NEW_SETTINGS_LOCALE_KEYS {
                let matches: Vec<&str> = text.lines().filter(|l| !l.starts_with('@')).filter_map(|l| l.split_once(" = ")).filter(|(k, _)| *k == *key).map(|(_, v)| v).collect();
                assert_eq!(matches.len(), 1, "{name}: expected exactly one entry for {key}");
                assert!(!matches[0].trim().is_empty(), "{name}: empty translation for {key}");
            }
        }
    }
}
