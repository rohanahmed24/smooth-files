//! Fluent transfer progress card + unified conflict resolution sheet.
//! Pure state, deterministic layout/hit-testing and painting share the same rectangles.

use smooth_compose::{Align, Painter, TextStyle};
use smooth_core::color::{rgb, Color, Palette};
use smooth_core::date::Date;
use smooth_core::i18n::{percent, plural, tr};
use smooth_core::{rect, Rect};
use smooth_platform::fastcopy::{Conflict, ConflictChoice, TransferProgress, TransferReceipt};
use smooth_platform::util::to_local;
use std::collections::VecDeque;

pub const CARD_W: f32 = 352.0;
pub const CARD_H: f32 = 195.0;
pub const PILL_W: f32 = 294.0;
pub const PILL_H: f32 = 42.0;
pub const CARD_MARGIN: f32 = 18.0;
pub const STATUS_H: f32 = 26.0;
pub const AUTO_DISMISS_MS: u64 = 4_000;
pub const SPARK_CAPACITY: usize = 32;
const SAMPLE_INTERVAL_MS: u64 = 100;

/// Keys added for Step 3. Existing shared keys (Cancel, Pause, Resume, Dismiss, Paused,
/// Copied, Size, Modified, "{} left", item|items) are reused without duplication.
#[cfg(test)]
pub const NEW_LOCALE_KEYS: &[&str] = &[
    "Copying",
    "Moving",
    "Moved",
    "Skipped",
    "Scanning files…",
    "Transfer failed",
    "Cancelled",
    "Finishing…",
    "Copying {}",
    "Moving {}",
    "Copied {} in {}",
    "Moved {} in {}",
    "{} skipped",
    "Resolve conflict",
    "An item with this name already exists in the destination.",
    "Source",
    "Destination",
    "Newer",
    "Larger",
    "Replace",
    "Keep Both",
    "Skip",
    "Apply to all remaining conflicts",
    "files/s",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferKind {
    Copy,
    Move,
}

impl TransferKind {
    fn active_key(self) -> &'static str {
        match self {
            Self::Copy => "Copying",
            Self::Move => "Moving",
        }
    }
    fn done_key(self) -> &'static str {
        match self {
            Self::Copy => "Copied",
            Self::Move => "Moved",
        }
    }
    fn summary_key(self) -> &'static str {
        match self {
            Self::Copy => "Copied {} in {}",
            Self::Move => "Moved {} in {}",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferPhase {
    Scanning,
    Running,
    Paused,
    Completed,
    Cancelled,
    Failed,
}

impl TransferPhase {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardAction {
    None,
    Consumed,
    ChangedCollapsed(bool),
    Dismiss,
    Pause,
    Resume,
    Cancel,
}

#[derive(Clone, Debug)]
pub struct TransferCard {
    pub kind: TransferKind,
    pub phase: TransferPhase,
    pub collapsed: bool,
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub speed_bps: f64,
    pub speed_fps: f64,
    pub samples: VecDeque<f32>,
    pub current_name: String,
    pub from: String,
    pub to: String,
    pub started_ms: u64,
    pub completed_ms: Option<u64>,
    pub hovered: bool,
    pub error: Option<String>,
    pub error_count: usize,
    pub copied_count: usize,
    pub moved_count: usize,
    pub skipped_count: usize,
    pub cancelled: bool,
    pub last_sample_ms: u64,
    pub last_sample_files: usize,
    pub last_sample_bytes: u64,
}

impl TransferCard {
    pub fn scanning(kind: TransferKind, from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            kind,
            phase: TransferPhase::Scanning,
            collapsed: false,
            files_done: 0,
            files_total: 0,
            bytes_done: 0,
            bytes_total: 0,
            speed_bps: 0.0,
            speed_fps: 0.0,
            samples: VecDeque::new(),
            current_name: String::new(),
            from: from.into(),
            to: to.into(),
            started_ms: 0,
            completed_ms: None,
            hovered: false,
            error: None,
            error_count: 0,
            copied_count: 0,
            moved_count: 0,
            skipped_count: 0,
            cancelled: false,
            last_sample_ms: 0,
            last_sample_files: 0,
            last_sample_bytes: 0,
        }
    }

    pub fn running(kind: TransferKind, files_total: usize, bytes_total: u64, from: impl Into<String>, to: impl Into<String>) -> Self {
        let mut c = Self::scanning(kind, from, to);
        c.phase = TransferPhase::Running;
        c.files_total = files_total;
        c.bytes_total = bytes_total;
        c
    }

    #[cfg(test)]
    pub fn start_running(&mut self, files_total: usize, bytes_total: u64, now_ms: u64) {
        if self.phase.is_terminal() {
            return;
        }
        if files_total > 0 {
            self.files_total = files_total;
        }
        if bytes_total > 0 {
            self.bytes_total = bytes_total;
        }
        if self.started_ms == 0 {
            self.started_ms = now_ms;
        }
        self.phase = TransferPhase::Running;
        self.last_sample_ms = 0;
        self.last_sample_files = self.files_done;
        self.last_sample_bytes = self.bytes_done;
    }

    pub fn observe(&mut self, progress: &TransferProgress, now_ms: u64) {
        if self.phase.is_terminal() {
            return;
        }
        if self.started_ms == 0 {
            self.started_ms = now_ms;
        }
        if self.phase == TransferPhase::Scanning {
            self.phase = TransferPhase::Running;
        }
        if progress.files_total > 0 {
            self.files_total = progress.files_total.max(self.files_total);
        }
        if progress.bytes_total > 0 {
            self.bytes_total = progress.bytes_total.max(self.bytes_total);
        }
        // Ignore stale / regressive progress; engine reports monotonic counters.
        self.files_done = self.files_done.max(progress.files_done);
        self.bytes_done = self.bytes_done.max(progress.bytes_done);
        if let Some(name) = progress.current_item.file_name() {
            self.current_name = name.to_string_lossy().into_owned();
        } else if !progress.current_item.as_os_str().is_empty() {
            self.current_name = progress.current_item.display().to_string();
        }
        if self.phase == TransferPhase::Paused {
            return;
        }
        let was_baseline = self.last_sample_ms == 0;
        if was_baseline {
            self.last_sample_ms = now_ms.max(1);
            self.last_sample_files = self.files_done;
            self.last_sample_bytes = self.bytes_done;
            if progress.bytes_per_sec.is_finite() && progress.bytes_per_sec > 0.0 {
                self.speed_bps = progress.bytes_per_sec;
                self.push_speed_sample(self.speed_bps / 1_000_000.0, self.speed_fps);
            }
            return;
        }
        let dt_ms = now_ms.saturating_sub(self.last_sample_ms);
        if dt_ms < SAMPLE_INTERVAL_MS {
            return;
        }
        let dt = (dt_ms as f64 / 1000.0).max(0.001);
        let db = self.bytes_done.saturating_sub(self.last_sample_bytes);
        let df = self.files_done.saturating_sub(self.last_sample_files);
        let bps = db as f64 / dt;
        self.speed_bps = if bps > 0.0 {
            bps
        } else if progress.bytes_per_sec.is_finite() {
            progress.bytes_per_sec
        } else {
            0.0
        };
        self.speed_fps = df as f64 / dt;
        self.last_sample_ms = now_ms.max(1);
        self.last_sample_files = self.files_done;
        self.last_sample_bytes = self.bytes_done;
        self.push_speed_sample(self.speed_bps / 1_000_000.0, self.speed_fps);
    }

    fn push_speed_sample(&mut self, mb_per_s: f64, files_per_s: f64) {
        let sample = if self.bytes_total > 0 || self.bytes_done > 0 { mb_per_s } else { files_per_s };
        if sample.is_finite() && sample >= 0.0 {
            if self.samples.len() == SPARK_CAPACITY {
                self.samples.pop_front();
            }
            self.samples.push_back(sample as f32);
        }
    }

    pub fn pause(&mut self) -> bool {
        if self.phase == TransferPhase::Running {
            self.phase = TransferPhase::Paused;
            true
        } else {
            false
        }
    }

    pub fn resume(&mut self) -> bool {
        if self.phase == TransferPhase::Paused {
            self.phase = TransferPhase::Running;
            // Do not count the paused interval as transfer time.
            self.last_sample_ms = 0;
            self.last_sample_files = self.files_done;
            self.last_sample_bytes = self.bytes_done;
            true
        } else {
            false
        }
    }

    pub fn finish_ok(&mut self, receipt: &TransferReceipt, now_ms: u64) {
        self.copied_count = receipt.created.len();
        self.moved_count = receipt.moved.len();
        self.skipped_count = receipt.skipped.len();
        self.error = None;
        self.error_count = 0;
        self.completed_ms = Some(now_ms);
        if receipt.cancelled {
            self.phase = TransferPhase::Cancelled;
            self.cancelled = true;
            return;
        }
        self.phase = TransferPhase::Completed;
        self.cancelled = false;
        let done = if self.kind == TransferKind::Copy { self.copied_count } else { self.moved_count };
        self.files_done = done + self.skipped_count;
        self.files_total = self.files_total.max(self.files_done);
    }

    pub fn finish_cancelled(&mut self, now_ms: u64) {
        self.phase = TransferPhase::Cancelled;
        self.cancelled = true;
        self.error = None;
        self.error_count = 0;
        self.completed_ms = Some(now_ms);
    }

    pub fn finish_err(&mut self, error: impl Into<String>, now_ms: u64) {
        let error = error.into();
        if error.eq_ignore_ascii_case("cancelled") || error.eq_ignore_ascii_case("canceled") {
            self.finish_cancelled(now_ms);
            return;
        }
        self.phase = TransferPhase::Failed;
        self.error = Some(error);
        self.error_count = 1;
        self.collapsed = false;
        self.completed_ms = Some(now_ms);
    }

    pub fn progress_fraction(&self) -> f32 {
        if self.phase.is_terminal() && self.phase == TransferPhase::Completed {
            return 1.0;
        }
        let f = if self.bytes_total > 0 {
            self.bytes_done as f32 / self.bytes_total as f32
        } else if self.files_total > 0 {
            self.files_done as f32 / self.files_total as f32
        } else {
            0.0
        };
        if f.is_finite() {
            f.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    pub fn eta_secs(&self) -> Option<f64> {
        if self.phase.is_terminal() || self.phase == TransferPhase::Paused {
            return None;
        }
        let eta = if self.bytes_total > 0 {
            let left = self.bytes_total.saturating_sub(self.bytes_done) as f64;
            (self.speed_bps > 0.0).then(|| left / self.speed_bps)
        } else if self.files_total > 0 {
            let left = self.files_total.saturating_sub(self.files_done) as f64;
            (self.speed_fps > 0.0).then(|| left / self.speed_fps)
        } else {
            None
        };
        eta.filter(|v| v.is_finite() && *v >= 0.0)
    }

    pub fn speed_text(&self) -> String {
        if self.bytes_total > 0 || self.bytes_done > 0 {
            let mb = self.speed_bps / 1_000_000.0;
            if mb.is_finite() && mb > 0.0 {
                if mb >= 100.0 {
                    format!("{mb:.0} MB/s")
                } else {
                    format!("{mb:.1} MB/s")
                }
            } else {
                "—".into()
            }
        } else if self.speed_fps.is_finite() && self.speed_fps > 0.0 {
            format!("{:.0} {}", self.speed_fps, tr("files/s"))
        } else {
            "—".into()
        }
    }

    pub fn eta_text(&self) -> String {
        match self.eta_secs() {
            Some(s) if s < 1.0 => tr("Finishing…").into(),
            Some(s) if s < 60.0 => tr("{} left").replace("{}", &format!("{}s", s.ceil() as u64)),
            Some(s) => {
                let total = s.ceil() as u64;
                tr("{} left").replace("{}", &format!("{}m {}s", total / 60, total % 60))
            }
            None => "—".into(),
        }
    }

    pub fn sparkline(&self) -> Vec<f32> {
        let max = self.samples.iter().copied().filter(|v| v.is_finite()).fold(0.0f32, f32::max);
        if max <= f32::EPSILON {
            return vec![0.0; self.samples.len()];
        }
        self.samples.iter().map(|v| (v / max).clamp(0.0, 1.0)).collect()
    }

    pub fn elapsed_secs(&self, now_ms: u64) -> f64 {
        let end = self.completed_ms.unwrap_or(now_ms);
        end.saturating_sub(self.started_ms) as f64 / 1000.0
    }

    pub fn item_count(&self) -> usize {
        if self.phase == TransferPhase::Completed {
            match self.kind {
                TransferKind::Copy => self.copied_count,
                TransferKind::Move => self.moved_count,
            }
        } else if self.files_total > 0 {
            self.files_total
        } else {
            self.files_done
        }
    }

    pub fn summary_text(&self, now_ms: u64) -> String {
        let items = plural_grouped(self.item_count() as u64, "item", "items");
        let secs = self.elapsed_secs(now_ms);
        let mut s = tr(self.kind.summary_key()).replacen("{}", &items, 1);
        s = s.replacen("{}", &format!("{secs:.2} s"), 1);
        if self.skipped_count > 0 {
            s.push_str(" · ");
            s.push_str(&tr("{} skipped").replace("{}", &grouped_number(self.skipped_count as u64)));
        }
        s
    }

    pub fn header_text(&self) -> String {
        match self.phase {
            TransferPhase::Completed => tr(self.kind.done_key()).to_string(),
            TransferPhase::Failed => tr("Transfer failed").to_string(),
            TransferPhase::Cancelled => tr("Cancelled").to_string(),
            _ => {
                let total = if self.files_total > 0 { self.files_total } else { self.files_done };
                if total > 0 {
                    let key = match self.kind {
                        TransferKind::Copy => "Copying {}",
                        TransferKind::Move => "Moving {}",
                    };
                    tr(key).replace("{}", &plural_grouped(total as u64, "item", "items"))
                } else {
                    match self.kind {
                        TransferKind::Copy => tr("Copying").to_string(),
                        TransferKind::Move => tr("Moving").to_string(),
                    }
                }
            }
        }
    }

    pub fn detail_line(&self) -> String {
        match self.phase {
            TransferPhase::Scanning => tr("Scanning files…").into(),
            TransferPhase::Paused => {
                if self.current_name.is_empty() {
                    tr("Paused").into()
                } else {
                    self.current_name.clone()
                }
            }
            TransferPhase::Failed => self.error.clone().unwrap_or_else(|| tr("Transfer failed").into()),
            TransferPhase::Completed | TransferPhase::Cancelled => self.current_name.clone(),
            TransferPhase::Running => {
                if self.current_name.is_empty() {
                    tr("Finishing…").into()
                } else {
                    self.current_name.clone()
                }
            }
        }
    }

    pub fn auto_dismiss_due(&self, now_ms: u64) -> bool {
        matches!(self.phase, TransferPhase::Completed | TransferPhase::Cancelled)
            && !self.hovered
            && self.error_count == 0
            && self.completed_ms.is_some_and(|t| now_ms.saturating_sub(t) >= AUTO_DISMISS_MS)
    }
}

/// Compact metadata snapshot captured for the sheet; never read the filesystem while painting.
#[derive(Clone, Debug)]
pub struct ConflictSheet {
    pub conflict: Conflict,
    pub src_modified: Option<i64>,
    pub dst_modified: Option<i64>,
    pub focus: usize,
    pub apply_all: bool,
    pub utc_times: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConflictDecision {
    pub choice: ConflictChoice,
    pub apply_to_all: bool,
    pub cancel: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictOutcome {
    None,
    Changed,
    Decide(ConflictDecision),
}

impl ConflictSheet {
    pub fn new(conflict: Conflict, src_modified: Option<i64>, dst_modified: Option<i64>) -> Self {
        Self { conflict, src_modified, dst_modified, focus: 1, apply_all: false, utc_times: false }
    }

    pub fn preview() -> Self {
        Self {
            conflict: Conflict {
                src: std::path::PathBuf::from(r"C:\Users\Ada\Downloads\brand-guidelines-final-v12.pdf"),
                dst: std::path::PathBuf::from(r"C:\Projects\smooth\brand-guidelines-final-v12.pdf"),
                src_dir: std::path::PathBuf::from(r"C:\Users\Ada\Downloads"),
                dst_dir: std::path::PathBuf::from(r"C:\Projects\smooth"),
                src_size: 12_640_000,
                dst_size: 8_120_000,
            },
            src_modified: Some(1_768_100_000),
            dst_modified: Some(1_767_200_000),
            focus: 1,
            apply_all: false,
            utc_times: true,
        }
    }

    /// Badges for a side: (newer than the other side, larger than the other side).
    pub fn badges_for(&self, is_destination: bool) -> (bool, bool) {
        let (mine, theirs, my_size, their_size) = if is_destination {
            (self.dst_modified, self.src_modified, self.conflict.dst_size, self.conflict.src_size)
        } else {
            (self.src_modified, self.dst_modified, self.conflict.src_size, self.conflict.dst_size)
        };
        let newer = matches!((mine, theirs), (Some(a), Some(b)) if a > b);
        (newer, my_size > their_size)
    }

    pub fn choice_for_focus(&self) -> ConflictChoice {
        match self.focus {
            0 => ConflictChoice::Replace,
            1 => ConflictChoice::KeepBoth,
            2 => ConflictChoice::Skip,
            _ => ConflictChoice::KeepBoth,
        }
    }

    pub fn decision(&self) -> ConflictDecision {
        ConflictDecision { choice: self.choice_for_focus(), apply_to_all: self.apply_all, cancel: false }
    }

    pub fn key(&mut self, vk: u16, shift: bool) -> ConflictOutcome {
        match vk {
            0x09 => {
                self.focus = if shift { (self.focus + 3) % 4 } else { (self.focus + 1) % 4 };
                ConflictOutcome::Changed
            }
            0x25 | 0x26 => {
                self.focus = (self.focus + 3) % 4;
                ConflictOutcome::Changed
            }
            0x27 | 0x28 => {
                self.focus = (self.focus + 1) % 4;
                ConflictOutcome::Changed
            }
            0x20 | 0x0D => {
                if self.focus == 3 {
                    self.apply_all = !self.apply_all;
                    ConflictOutcome::Changed
                } else {
                    ConflictOutcome::Decide(self.decision())
                }
            }
            0x1B => ConflictOutcome::Decide(ConflictDecision { choice: ConflictChoice::Skip, apply_to_all: false, cancel: true }),
            _ => ConflictOutcome::None,
        }
    }

    pub fn click(&mut self, x: f32, y: f32, w: f32, h: f32) -> ConflictOutcome {
        let l = ConflictLayout::new(w, h);
        if l.apply_row.contains(x, y) {
            self.apply_all = !self.apply_all;
            self.focus = 3;
            return ConflictOutcome::Changed;
        }
        let choice = if l.replace.contains(x, y) {
            Some(ConflictChoice::Replace)
        } else if l.keep_both.contains(x, y) {
            Some(ConflictChoice::KeepBoth)
        } else if l.skip.contains(x, y) {
            Some(ConflictChoice::Skip)
        } else {
            None
        };
        match choice {
            Some(choice) => ConflictOutcome::Decide(ConflictDecision { choice, apply_to_all: self.apply_all, cancel: false }),
            None => ConflictOutcome::None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TransferUi {
    pub card: Option<TransferCard>,
    pub sheet: Option<ConflictSheet>,
    pub now_ms: u64,
}

impl TransferUi {
    pub fn begin(&mut self, kind: TransferKind, from: impl Into<String>, to: impl Into<String>, now_ms: u64) {
        self.now_ms = now_ms;
        self.sheet = None;
        let mut card = TransferCard::scanning(kind, from, to);
        card.started_ms = now_ms;
        self.card = Some(card);
    }

    pub fn card_mut(&mut self) -> Option<&mut TransferCard> {
        self.card.as_mut()
    }

    pub fn open_conflict(&mut self, conflict: Conflict, src_modified: Option<i64>, dst_modified: Option<i64>) {
        self.sheet = Some(ConflictSheet::new(conflict, src_modified, dst_modified));
    }

    pub fn close_conflict(&mut self) {
        self.sheet = None;
    }

    /// Advance the shared monotonic clock. Returns true when the card needs repainting
    /// (scanning animation) or was auto-dismissed.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        self.now_ms = now_ms;
        if self.card.as_ref().is_some_and(|c| c.auto_dismiss_due(now_ms)) {
            self.card = None;
            return true;
        }
        self.card.as_ref().is_some_and(|c| c.phase == TransferPhase::Scanning)
    }

    pub fn card_contains(&self, w: f32, h: f32, x: f32, y: f32) -> bool {
        self.card.as_ref().is_some_and(|c| card_bounds(w, h, c).contains(x, y))
    }

    pub fn set_card_hover(&mut self, w: f32, h: f32, point: Option<(f32, f32)>) -> bool {
        let Some(card) = self.card.as_mut() else { return false };
        let hovered = point.is_some_and(|(x, y)| card_bounds(w, h, card).contains(x, y));
        let changed = card.hovered != hovered;
        card.hovered = hovered;
        changed
    }

    pub fn click_card(&mut self, x: f32, y: f32, w: f32, h: f32, _now_ms: u64) -> CardAction {
        let Some(card) = self.card.as_mut() else { return CardAction::None };
        let l = CardLayout::new(w, h, card);
        if !l.bounds.contains(x, y) {
            return CardAction::None;
        }
        if card.collapsed {
            card.collapsed = false;
            return CardAction::ChangedCollapsed(false);
        }
        if l.collapse.contains(x, y) {
            card.collapsed = true;
            return CardAction::ChangedCollapsed(true);
        }
        if card.phase.is_terminal() && l.dismiss.contains(x, y) {
            self.card = None;
            return CardAction::Dismiss;
        }
        if l.pause.contains(x, y) {
            if card.phase == TransferPhase::Paused {
                card.resume();
                return CardAction::Resume;
            }
            if card.phase == TransferPhase::Running {
                card.pause();
                return CardAction::Pause;
            }
        }
        if l.cancel.contains(x, y) && !card.phase.is_terminal() {
            return CardAction::Cancel;
        }
        CardAction::Consumed
    }

    pub fn click_conflict(&mut self, x: f32, y: f32, w: f32, h: f32) -> ConflictOutcome {
        let Some(sheet) = self.sheet.as_mut() else { return ConflictOutcome::None };
        sheet.click(x, y, w, h)
    }

    pub fn key_conflict(&mut self, vk: u16, shift: bool) -> ConflictOutcome {
        let Some(sheet) = self.sheet.as_mut() else { return ConflictOutcome::None };
        sheet.key(vk, shift)
    }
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

/// Group an integer with thousands separators: 2000 -> 2,000.
pub fn grouped_number(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Localized plural with a grouped count, preserving the locale's plural selection.
fn plural_grouped(n: u64, one: &str, many: &str) -> String {
    let text = plural(n, one, many);
    let raw = n.to_string();
    let grouped = grouped_number(n);
    if grouped == raw {
        return text;
    }
    match text.find(&raw) {
        Some(pos) => {
            let mut out = String::with_capacity(text.len() + 2);
            out.push_str(&text[..pos]);
            out.push_str(&grouped);
            out.push_str(&text[pos + raw.len()..]);
            out
        }
        None => text,
    }
}

fn chevron_points(cx: f32, cy: f32, half_w: f32, half_h: f32, up: bool) -> [(f32, f32); 3] {
    if up {
        [(cx - half_w, cy + half_h), (cx, cy - half_h), (cx + half_w, cy + half_h)]
    } else {
        [(cx - half_w, cy - half_h), (cx, cy + half_h), (cx + half_w, cy - half_h)]
    }
}

fn paint_chevron(p: &Painter, a: Rect, up: bool, col: Color) {
    let cx = a.x + a.w / 2.0;
    let cy = a.y + a.h / 2.0;
    let pts = chevron_points(cx, cy, 4.4, 2.5, up);
    p.polyline(&pts, 1.6, col);
}

fn modified_text(modified: Option<i64>, utc: bool) -> String {
    let Some(raw) = modified else { return "—".into() };
    let seconds = if utc { raw } else { to_local(raw) };
    let day = Date::of(seconds);
    let minutes = seconds.rem_euclid(86_400) / 60;
    format!("{} {:02}:{:02}", day.key(), minutes / 60, minutes % 60)
}

fn card_size(card: &TransferCard) -> (f32, f32) {
    if card.collapsed {
        (PILL_W, PILL_H)
    } else if card.phase.is_terminal() {
        (CARD_W, 136.0)
    } else {
        (CARD_W, CARD_H)
    }
}

fn card_bounds(w: f32, h: f32, card: &TransferCard) -> Rect {
    let (cw, ch) = card_size(card);
    let x = (w - cw - CARD_MARGIN).max(8.0);
    let y = (h - STATUS_H - 12.0 - ch).max(8.0);
    rect(x, y, cw, ch)
}

#[derive(Clone, Copy, Debug)]
pub struct CardLayout {
    pub bounds: Rect,
    pub collapse: Rect,
    pub dismiss: Rect,
    pub pause: Rect,
    pub cancel: Rect,
}

impl CardLayout {
    pub fn new(w: f32, h: f32, card: &TransferCard) -> Self {
        let b = card_bounds(w, h, card);
        let collapse = rect(b.x + b.w - 64.0, b.y + 8.0, 26.0, 26.0);
        let dismiss = rect(b.x + b.w - 34.0, b.y + 8.0, 26.0, 26.0);
        let pause = rect(b.x + 18.0, b.y + b.h - 48.0, 88.0, 32.0);
        let cancel = rect(b.x + 114.0, b.y + b.h - 48.0, 74.0, 32.0);
        Self { bounds: b, collapse, dismiss, pause, cancel }
    }
}

fn card_surface(pal: &Palette, high_contrast: bool) -> (Color, Color) {
    if high_contrast {
        (pal.solid, pal.line)
    } else if pal.dark {
        (crate::files_view::glass_surface(pal, true), pal.rim.1.mix(pal.line, 0.5))
    } else {
        (crate::files_view::glass_surface(pal, true), pal.line.mix(pal.dim, 0.28))
    }
}

/// Paint the expanded card or the compact pill in the bottom-right corner, above the status bar.
#[allow(clippy::too_many_arguments)]
pub fn paint_card(p: &mut Painter, card: &TransferCard, w: f32, h: f32, pal: &Palette, high_contrast: bool, now_ms: u64) {
    let l = CardLayout::new(w, h, card);
    let b = l.bounds;
    let (surface, border) = card_surface(pal, high_contrast);
    let accent = match card.phase {
        TransferPhase::Paused => pal.warn,
        TransferPhase::Completed => pal.good,
        TransferPhase::Failed => pal.bad,
        TransferPhase::Cancelled => pal.dim,
        _ => pal.accent,
    };
    if !high_contrast {
        p.fill(rect(b.x + 2.0, b.y + 6.0, b.w, b.h), 16.0, Color::BLACK.alpha(if pal.dark { 0.24 } else { 0.09 }));
        p.fill(rect(b.x + 1.0, b.y + 3.0, b.w - 2.0, b.h), 16.0, Color::BLACK.alpha(if pal.dark { 0.12 } else { 0.045 }));
    }
    let radius = if card.collapsed { 14.0 } else { 16.0 };
    p.fill(b, radius, surface);
    p.stroke(b, radius, 1.0, if high_contrast { border } else { pal.rim.0.mix(border, if pal.dark { 0.35 } else { 0.30 }) });

    let frac = card.progress_fraction();
    let pct = percent((frac * 100.0).round() as u32);
    if card.collapsed {
        let pill_text = match card.phase {
            TransferPhase::Scanning => format!("{} · {}", tr(card.kind.active_key()), tr("Scanning files…")),
            TransferPhase::Running => format!("{} · {} · {}", tr(card.kind.active_key()), pct, card.speed_text()),
            TransferPhase::Paused => format!("{} · {} · {}", tr(card.kind.active_key()), pct, tr("Paused")),
            _ => format!("{} · {}", card.header_text(), pct),
        };
        p.fill(rect(b.x + 14.0, b.y + (b.h - 16.0) / 2.0, 3.0, 16.0), 1.5, accent);
        p.text(&pill_text, rect(b.x + 26.0, b.y, b.w - 62.0, b.h), TextStyle { size: 12.5, weight: 600, align: Align::Left, color: pal.text, wrap: false });
        paint_chevron(p, rect(b.x + b.w - 32.0, b.y, 22.0, b.h), true, pal.dim);
        p.fill(rect(b.x + 14.0, b.y + b.h - 1.5, b.w - 28.0, 1.5), 0.75, pal.track);
        let fw = if card.phase == TransferPhase::Scanning { 0.0 } else { ((b.w - 28.0) * frac).max(0.0) };
        if fw > 0.0 {
            p.fill(rect(b.x + 14.0, b.y + b.h - 1.5, fw, 1.5), 0.75, accent);
        }
        return;
    }

    let x = b.x + 18.0;
    let inner_w = b.w - 36.0;
    let header = card.header_text();
    p.text(
        &header,
        rect(x, b.y + 9.0, inner_w - 62.0, 24.0),
        TextStyle { size: 13.5, weight: 600, align: Align::Left, color: if card.phase == TransferPhase::Failed { pal.bad } else { pal.text }, wrap: false },
    );
    paint_chevron(p, l.collapse, false, pal.dim);
    if card.phase.is_terminal() {
        p.fill(l.dismiss, 7.0, pal.track.alpha(if pal.dark { 0.35 } else { 0.45 }));
        p.text("×", rect(l.dismiss.x, l.dismiss.y - 1.0, l.dismiss.w, l.dismiss.h), TextStyle { size: 14.0, weight: 500, align: Align::Center, color: pal.text, wrap: false });
    }

    if card.phase == TransferPhase::Completed {
        p.text(&card.summary_text(now_ms), rect(x, b.y + 37.0, inner_w, 22.0), TextStyle { size: 12.5, weight: 500, align: Align::Left, color: pal.text, wrap: false });
    } else if card.phase == TransferPhase::Failed {
        let detail = card.detail_line();
        p.text(&detail, rect(x, b.y + 37.0, inner_w, 22.0), TextStyle { size: 12.0, weight: 500, align: Align::Left, color: pal.bad, wrap: false });
    } else {
        let current = card.detail_line();
        p.text(&current, rect(x, b.y + 37.0, inner_w, 22.0), TextStyle { size: 12.5, weight: 500, align: Align::Left, color: pal.text, wrap: false });
    }
    let folder = format!("{} → {}", card.from, card.to);
    p.text(&folder, rect(x, b.y + 61.0, inner_w, 15.0), TextStyle { size: 10.5, weight: 400, align: Align::Left, color: pal.dim, wrap: false });

    let bar = rect(x, b.y + 84.0, inner_w, 3.0);
    p.fill(bar, 1.5, pal.track);
    if card.phase == TransferPhase::Scanning {
        let cycle = ((now_ms as f32) / 1400.0).fract();
        let seg = (inner_w * 0.28).max(24.0);
        let pos = (inner_w + seg) * cycle - seg;
        let cx = bar.x + pos.max(0.0);
        let cw = (bar.x + inner_w).min(cx + seg) - cx;
        if cw > 0.0 {
            p.fill(rect(cx, bar.y, cw, 3.0), 1.5, accent);
        }
    } else if frac > 0.0 {
        p.fill(rect(bar.x, bar.y, inner_w * frac, 3.0), 1.5, accent);
    }

    let telemetry = match card.phase {
        TransferPhase::Scanning => String::new(),
        TransferPhase::Running => format!("{} · {} · {}", pct, card.speed_text(), card.eta_text()),
        TransferPhase::Paused => format!("{} · {}", pct, tr("Paused")),
        TransferPhase::Failed => pct.clone(),
        TransferPhase::Completed | TransferPhase::Cancelled => pct.clone(),
    };
    if !telemetry.is_empty() {
        p.text(&telemetry, rect(x, b.y + 94.0, 210.0, 16.0), TextStyle { size: 10.5, weight: 450, align: Align::Left, color: pal.dim, wrap: false });
    }
    let spark = rect(b.x + b.w - 110.0, b.y + 92.0, 92.0, 28.0);
    let values = card.sparkline();
    if values.len() >= 2 {
        p.chart(spark, &values, 1.5, accent.alpha(0.95), true);
        let last = values.last().copied().unwrap_or(0.0);
        p.fill(rect(spark.x + spark.w - 2.5, spark.y + spark.h - last * spark.h - 2.5, 5.0, 5.0), 2.5, accent);
    } else if card.phase != TransferPhase::Scanning {
        p.fill(rect(spark.x, spark.y + spark.h - 1.0, spark.w, 1.0), 0.5, pal.track);
    }

    if !card.phase.is_terminal() {
        let pause_label = if card.phase == TransferPhase::Paused { tr("Resume") } else { tr("Pause") };
        let pause_enabled = matches!(card.phase, TransferPhase::Running | TransferPhase::Paused);
        p.fill(l.pause, 8.0, if pause_enabled { pal.card } else { pal.card.alpha(0.35) });
        p.stroke(l.pause, 8.0, 1.0, if pause_enabled { pal.line } else { pal.line.alpha(0.35) });
        p.text(
            pause_label,
            rect(l.pause.x + 4.0, l.pause.y, l.pause.w - 8.0, l.pause.h),
            TextStyle { size: 11.5, weight: 500, align: Align::Center, color: if pause_enabled { pal.text } else { pal.dim.alpha(0.5) }, wrap: false },
        );
        p.fill(l.cancel, 8.0, pal.card);
        p.stroke(l.cancel, 8.0, 1.0, pal.line);
        p.text(tr("Cancel"), rect(l.cancel.x + 4.0, l.cancel.y, l.cancel.w - 8.0, l.cancel.h), TextStyle { size: 11.5, weight: 500, align: Align::Center, color: pal.bad, wrap: false });
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ConflictLayout {
    pub modal: Rect,
    pub source: Rect,
    pub destination: Rect,
    pub apply_row: Rect,
    pub checkbox: Rect,
    pub replace: Rect,
    pub keep_both: Rect,
    pub skip: Rect,
}

impl ConflictLayout {
    pub fn new(w: f32, h: f32) -> Self {
        let mw = 840.0f32.min((w - 48.0).max(320.0));
        let mh = 380.0f32.min((h - 24.0).max(260.0));
        let modal = rect(((w - mw) / 2.0).max(0.0), ((h - mh) / 2.0).max(0.0), mw, mh);
        let pad = 24.0;
        let gap = 14.0;
        let card_w = ((mw - pad * 2.0 - gap) / 2.0).max(120.0);
        let header_h = 90.0;
        let apply_h = 26.0;
        let gap_apply = 16.0;
        let btn_h = 40.0;
        let bottom = 24.0;
        let card_h = (mh - header_h - gap_apply - apply_h - gap_apply - btn_h - bottom).max(96.0);
        let source = rect(modal.x + pad, modal.y + header_h, card_w, card_h);
        let destination = rect(source.x + card_w + gap, source.y, card_w, card_h);
        let apply_row = rect(modal.x + pad, modal.y + header_h + card_h + gap_apply, mw - pad * 2.0, apply_h);
        let checkbox = rect(apply_row.x, apply_row.y + 4.0, 18.0, 18.0);
        let button_y = apply_row.y + apply_row.h + gap_apply;
        let button_gap = 12.0;
        let button_w = (mw - pad * 2.0 - button_gap * 2.0) / 3.0;
        let replace = rect(modal.x + pad, button_y, button_w, btn_h);
        let keep_both = rect(replace.x + button_w + button_gap, button_y, button_w, btn_h);
        let skip = rect(keep_both.x + button_w + button_gap, button_y, button_w, btn_h);
        Self { modal, source, destination, apply_row, checkbox, replace, keep_both, skip }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint_conflict_sheet(p: &mut Painter, sheet: &ConflictSheet, w: f32, h: f32, pal: &Palette, high_contrast: bool) {
    let l = ConflictLayout::new(w, h);
    p.fill(
        rect(0.0, 0.0, w, h),
        0.0,
        Color::BLACK.alpha(if high_contrast {
            0.68
        } else if pal.dark {
            0.58
        } else {
            0.42
        }),
    );
    let (surface, border) = card_surface(pal, high_contrast);
    if !high_contrast {
        let (a1, a2) = if pal.dark { (0.30, 0.16) } else { (0.14, 0.07) };
        p.fill(rect(l.modal.x, l.modal.y + 14.0, l.modal.w, l.modal.h), 20.0, Color::BLACK.alpha(a1));
        p.fill(rect(l.modal.x, l.modal.y + 7.0, l.modal.w, l.modal.h), 20.0, Color::BLACK.alpha(a2));
        if !pal.dark {
            // Large modal dialogs need a solid light backing to keep content readable over busy
            // wallpapers; acrylic translucency stays reserved for compact cards and popovers.
            p.fill(l.modal, 20.0, pal.solid);
        }
    }
    p.fill(l.modal, 20.0, surface);
    p.stroke(l.modal, 20.0, 1.0, border);

    let x = l.modal.x + 24.0;
    p.text(tr("Resolve conflict"), rect(x, l.modal.y + 20.0, l.modal.w - 48.0, 30.0), TextStyle { size: 19.0, weight: 600, align: Align::Left, color: pal.text, wrap: false });
    p.text(
        tr("An item with this name already exists in the destination."),
        rect(x, l.modal.y + 54.0, l.modal.w - 48.0, 20.0),
        TextStyle { size: 12.0, weight: 400, align: Align::Left, color: pal.dim, wrap: false },
    );

    let cards = [
        (l.source, tr("Source"), &sheet.conflict.src, sheet.conflict.src_size, sheet.src_modified, false),
        (l.destination, tr("Destination"), &sheet.conflict.dst, sheet.conflict.dst_size, sheet.dst_modified, true),
    ];
    for (r, label, path, size, modified, is_dst) in cards {
        let (newer, larger) = sheet.badges_for(is_dst);
        p.fill(
            r,
            12.0,
            if high_contrast {
                pal.card
            } else if pal.dark {
                rgb(0xFFFFFF).alpha(0.045)
            } else {
                rgb(0x000000).alpha(0.030)
            },
        );
        p.stroke(r, 12.0, 1.0, pal.line);
        p.text(label, rect(r.x + 16.0, r.y + 12.0, r.w - 32.0, 16.0), TextStyle { size: 10.0, weight: 600, align: Align::Left, color: if is_dst { pal.accent } else { pal.dim }, wrap: false });
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
        p.text(&name, rect(r.x + 16.0, r.y + 32.0, r.w - 32.0, 26.0), TextStyle { size: 15.0, weight: 600, align: Align::Left, color: pal.text, wrap: false });
        let row = |y: f32, k: &str, v: String| {
            p.text(k, rect(r.x + 16.0, y, 84.0, 18.0), TextStyle { size: 10.5, weight: 400, align: Align::Left, color: pal.dim, wrap: false });
            p.text(&v, rect(r.x + 100.0, y, r.w - 116.0, 18.0), TextStyle { size: 11.5, weight: 500, align: Align::Right, color: pal.text, wrap: false });
        };
        row(r.y + 68.0, tr("Size"), human_size(size));
        row(r.y + 92.0, tr("Modified"), modified_text(modified, sheet.utc_times));
        let mut bx = r.x + 16.0;
        let badge_y = r.y + r.h - 32.0;
        for (show, label, color) in [(newer, tr("Newer"), pal.accent), (larger, tr("Larger"), pal.good)] {
            if !show {
                continue;
            }
            let bw = p.measure(label, 10.5, 600).max(28.0) + 16.0;
            let pill = rect(bx, badge_y, bw, 22.0);
            p.fill(pill, 11.0, color.alpha(if pal.dark { 0.20 } else { 0.14 }));
            p.stroke(pill, 11.0, 1.0, color.alpha(0.42));
            p.text(label, rect(pill.x, pill.y, pill.w, pill.h), TextStyle { size: 10.5, weight: 600, align: Align::Center, color, wrap: false });
            bx += bw + 8.0;
        }
    }

    // Apply-to-all checkbox row.
    let checked = sheet.apply_all;
    let apply_focused = sheet.focus == 3;
    if apply_focused {
        p.fill(l.apply_row, 6.0, if high_contrast { pal.card } else { pal.accent.alpha(if pal.dark { 0.12 } else { 0.07 }) });
    }
    p.fill(
        l.checkbox,
        5.0,
        if checked {
            pal.accent
        } else if high_contrast {
            pal.card
        } else {
            pal.track
        },
    );
    p.stroke(
        l.checkbox,
        5.0,
        if apply_focused { 1.8 } else { 1.2 },
        if apply_focused || checked {
            pal.accent
        } else if high_contrast {
            pal.line
        } else {
            pal.dim.alpha(0.55)
        },
    );
    if checked {
        p.text("✓", rect(l.checkbox.x, l.checkbox.y - 1.0, l.checkbox.w, l.checkbox.h), TextStyle { size: 11.5, weight: 700, align: Align::Center, color: pal.on_accent, wrap: false });
    }
    p.text(
        tr("Apply to all remaining conflicts"),
        rect(l.apply_row.x + 28.0, l.apply_row.y, l.apply_row.w - 28.0, l.apply_row.h),
        TextStyle { size: 12.5, weight: 450, align: Align::Left, color: pal.text, wrap: false },
    );

    // Three clear actions; focused choice has an accent outline and safe fill.
    let labels =
        [(l.replace, tr("Replace"), ConflictChoice::Replace, pal.bad), (l.keep_both, tr("Keep Both"), ConflictChoice::KeepBoth, pal.accent), (l.skip, tr("Skip"), ConflictChoice::Skip, pal.text)];
    for (r, label, choice, color) in labels {
        let focused = sheet.focus < 3 && sheet.choice_for_focus() == choice;
        let fill = if focused {
            if high_contrast {
                pal.accent
            } else {
                pal.accent.alpha(if pal.dark { 0.19 } else { 0.12 })
            }
        } else if high_contrast {
            pal.card
        } else {
            pal.track
        };
        p.fill(r, 10.0, fill);
        p.stroke(r, 10.0, if focused { 1.6 } else { 1.0 }, if focused { pal.accent } else { pal.line });
        let text_color = if focused && high_contrast { pal.on_accent } else { color };
        p.text(label, rect(r.x + 8.0, r.y, r.w - 16.0, r.h), TextStyle { size: 13.0, weight: if focused { 600 } else { 500 }, align: Align::Center, color: text_color, wrap: false });
    }
}

/// Deterministic running-card preview (64%, 218 MB/s, fixed sparkline).
pub fn preview_card() -> TransferCard {
    let mut card = TransferCard::running(TransferKind::Copy, 2_000, 1_500_000_000, "Downloads", "Projects\\Brand 2026");
    card.files_done = 1_280;
    card.bytes_done = 960_000_000;
    card.current_name = "brand-guidelines-final-v12.pdf".into();
    card.samples = [96.0, 112.0, 104.0, 138.0, 126.0, 162.0, 148.0, 188.0, 172.0, 204.0, 196.0, 228.0, 210.0, 236.0, 218.0, 242.0, 225.0, 252.0, 231.0, 218.0].into_iter().collect();
    card.speed_bps = 218_000_000.0;
    card.started_ms = 1_000;
    card.last_sample_ms = 5_000;
    card
}

pub fn preview_ui_conflict() -> TransferUi {
    TransferUi { card: None, sheet: Some(ConflictSheet::preview()), now_ms: 5_000 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smooth_platform::fastcopy::TransferReceipt;

    fn progress(done: usize, total: usize, bytes: u64, btotal: u64) -> TransferProgress {
        TransferProgress { files_done: done, files_total: total, bytes_done: bytes, bytes_total: btotal, bytes_per_sec: 0.0, current_item: std::path::PathBuf::from(r"C:\src\sample.txt") }
    }

    #[test]
    fn card_states_scanning_running_paused_completed_error() {
        let mut card = TransferCard::scanning(TransferKind::Copy, "Downloads", "Projects");
        assert_eq!(card.phase, TransferPhase::Scanning);
        assert_eq!(card.progress_fraction(), 0.0);
        assert_eq!(card.detail_line(), tr("Scanning files…"));
        card.start_running(2000, 1_000_000, 100);
        assert_eq!(card.phase, TransferPhase::Running);
        card.observe(&progress(500, 2000, 250_000, 1_000_000), 300);
        assert_eq!(card.files_done, 500);
        assert!((card.progress_fraction() - 0.25).abs() < 0.001);
        assert_eq!(card.detail_line(), "sample.txt");
        assert!(card.pause());
        assert_eq!(card.phase, TransferPhase::Paused);
        assert!(!card.pause());
        assert!(card.resume());
        assert_eq!(card.phase, TransferPhase::Running);
        let receipt = TransferReceipt { created: vec![(std::path::PathBuf::from("a"), std::path::PathBuf::from("b")); 12], ..Default::default() };
        card.finish_ok(&receipt, 1300);
        assert_eq!(card.phase, TransferPhase::Completed);
        assert_eq!(card.copied_count, 12);
        assert!(card.summary_text(1300).contains("12"));
        assert!(!card.summary_text(1300).contains("2000"));
        let mut failed = TransferCard::running(TransferKind::Move, 1, 10, "A", "B");
        failed.finish_err("Access denied", 2000);
        assert_eq!(failed.phase, TransferPhase::Failed);
        assert_eq!(failed.error.as_deref(), Some("Access denied"));
        assert!(!failed.auto_dismiss_due(9000));
        assert_eq!(failed.header_text(), tr("Transfer failed"));
    }

    #[test]
    fn completion_auto_dismiss_respects_hover_and_errors() {
        let mut card = TransferCard::running(TransferKind::Copy, 2, 2, "A", "B");
        let receipt = TransferReceipt { created: vec![(std::path::PathBuf::from("a"), std::path::PathBuf::from("b")); 2], ..Default::default() };
        card.finish_ok(&receipt, 1_000);
        assert!(!card.auto_dismiss_due(4_999));
        assert!(card.auto_dismiss_due(5_000));
        card.hovered = true;
        assert!(!card.auto_dismiss_due(6_000));
        card.hovered = false;
        let mut failed = TransferCard::running(TransferKind::Copy, 1, 1, "A", "B");
        failed.finish_err("boom", 1_000);
        assert!(!failed.auto_dismiss_due(60_000));
        let mut cancelled = TransferCard::running(TransferKind::Copy, 1, 1, "A", "B");
        cancelled.finish_err("cancelled", 1_000);
        assert_eq!(cancelled.phase, TransferPhase::Cancelled);
        assert!(cancelled.auto_dismiss_due(5_000));
    }

    #[test]
    fn collapsed_pill_click_expands_and_expanded_click_collapses() {
        let ui_w = 1000.0f32;
        let ui_h = 680.0f32;
        let mut ui = TransferUi { card: Some(preview_card()), ..Default::default() };
        let b = card_bounds(ui_w, ui_h, ui.card.as_ref().unwrap());
        assert!(b.x + b.w <= ui_w - CARD_MARGIN + 0.01);
        assert!(b.y + b.h <= ui_h - STATUS_H + 0.01);
        let body = ui.click_card(b.x + 20.0, b.y + 20.0, ui_w, ui_h, 0);
        assert_eq!(body, CardAction::Consumed);
        assert!(!ui.card.as_ref().unwrap().collapsed);
        let layout = CardLayout::new(ui_w, ui_h, ui.card.as_ref().unwrap());
        let action = ui.click_card(layout.collapse.x + 4.0, layout.collapse.y + 4.0, ui_w, ui_h, 0);
        assert_eq!(action, CardAction::ChangedCollapsed(true));
        assert!(ui.card.as_ref().unwrap().collapsed);
        let pill = card_bounds(ui_w, ui_h, ui.card.as_ref().unwrap());
        assert_eq!((pill.w, pill.h), (PILL_W, PILL_H));
        let action = ui.click_card(pill.x + 10.0, pill.y + 10.0, ui_w, ui_h, 0);
        assert_eq!(action, CardAction::ChangedCollapsed(false));
        assert!(!ui.card.as_ref().unwrap().collapsed);
    }

    #[test]
    fn card_buttons_pause_resume_cancel_and_dismiss() {
        let mut ui = TransferUi { card: Some(preview_card()), ..Default::default() };
        let (w, h) = (1000.0, 680.0);
        let l = CardLayout::new(w, h, ui.card.as_ref().unwrap());
        let action = ui.click_card(l.pause.x + 4.0, l.pause.y + 4.0, w, h, 0);
        assert_eq!(action, CardAction::Pause);
        assert_eq!(ui.card.as_ref().unwrap().phase, TransferPhase::Paused);
        let l = CardLayout::new(w, h, ui.card.as_ref().unwrap());
        let action = ui.click_card(l.pause.x + 4.0, l.pause.y + 4.0, w, h, 0);
        assert_eq!(action, CardAction::Resume);
        assert_eq!(ui.card.as_ref().unwrap().phase, TransferPhase::Running);
        let l = CardLayout::new(w, h, ui.card.as_ref().unwrap());
        let action = ui.click_card(l.cancel.x + 4.0, l.cancel.y + 4.0, w, h, 0);
        assert_eq!(action, CardAction::Cancel);
        let mut done = preview_card();
        done.finish_ok(&TransferReceipt { created: vec![(std::path::PathBuf::from("a"), std::path::PathBuf::from("b")); 2000], ..Default::default() }, 6000);
        ui.card = Some(done);
        let l = CardLayout::new(w, h, ui.card.as_ref().unwrap());
        let action = ui.click_card(l.dismiss.x + 4.0, l.dismiss.y + 4.0, w, h, 6500);
        assert_eq!(action, CardAction::Dismiss);
        assert!(ui.card.is_none());
    }

    #[test]
    fn sparkline_is_bounded_throttled_and_resets_on_resume() {
        let mut card = TransferCard::running(TransferKind::Copy, 10, 1_000_000, "A", "B");
        for i in 0..6 {
            card.observe(&progress((i + 1) as usize, 10, (i as u64 + 1) * 50_000, 1_000_000), (i as u64 + 1) * 25);
        }
        // Throttle: 25 ms steps should not add more samples beyond initial + at 100 ms boundaries.
        assert!(card.samples.len() <= 3, "samples={}", card.samples.len());
        card.samples.clear();
        for i in 0..80 {
            card.observe(&progress((i + 1).min(10), 10, ((i + 1) as u64).min(10) * 100_000, 1_000_000), 1000u64 + (i as u64) * 150);
        }
        assert!(card.samples.len() <= SPARK_CAPACITY);
        assert!(card.sparkline().iter().all(|v| (0.0..=1.0).contains(v)));
        assert!(card.samples.len() >= 2);
        card.pause();
        let before = card.samples.clone();
        card.observe(&progress(10, 10, 1_000_000, 1_000_000), 50_000);
        assert_eq!(card.samples, before, "paused progress must not append samples");
        card.resume();
        assert_eq!(card.last_sample_ms, 0);
        card.observe(&progress(10, 10, 1_000_000, 1_000_000), 60_000);
        assert_eq!(card.last_sample_ms, 60_000);
    }

    #[test]
    fn zero_byte_transfer_uses_files_per_second_and_safe_eta() {
        let mut card = TransferCard::running(TransferKind::Copy, 4, 0, "A", "B");
        card.observe(&progress(1, 4, 0, 0), 100);
        card.observe(&progress(2, 4, 0, 0), 350);
        assert!(card.files_total > 0);
        assert_eq!(card.bytes_total, 0);
        assert!(card.speed_fps > 0.0);
        assert!(card.speed_text().contains("/s"));
        assert!(card.eta_secs().is_some_and(|v| v.is_finite() && v >= 0.0));
        let mut weird = TransferCard::running(TransferKind::Copy, 0, 0, "A", "B");
        weird.speed_bps = f64::NAN;
        weird.observe(&progress(0, 0, 0, 0), 10);
        assert!(weird.progress_fraction().is_finite());
        assert_eq!(weird.eta_secs(), None);
    }

    #[test]
    fn conflict_sheet_keyboard_and_pointer_actions() {
        let mut sheet = ConflictSheet::preview();
        assert_eq!(sheet.focus, 1);
        assert_eq!(sheet.choice_for_focus(), ConflictChoice::KeepBoth);
        // Tab walks Replace -> Keep Both -> Skip -> Apply-all -> Replace.
        assert_eq!(sheet.key(0x09, false), ConflictOutcome::Changed);
        assert_eq!(sheet.focus, 2);
        assert_eq!(sheet.key(0x09, false), ConflictOutcome::Changed);
        assert_eq!(sheet.focus, 3);
        assert_eq!(sheet.key(0x09, true), ConflictOutcome::Changed);
        assert_eq!(sheet.focus, 2);
        assert_eq!(sheet.key(0x09, true), ConflictOutcome::Changed);
        assert_eq!(sheet.focus, 1);
        assert_eq!(sheet.key(0x27, false), ConflictOutcome::Changed);
        assert_eq!(sheet.focus, 2);
        assert_eq!(sheet.key(0x26, false), ConflictOutcome::Changed);
        assert_eq!(sheet.focus, 1);
        assert_eq!(sheet.key(0x27, false), ConflictOutcome::Changed);
        assert_eq!(sheet.key(0x27, false), ConflictOutcome::Changed);
        assert_eq!(sheet.focus, 3);
        assert_eq!(sheet.key(0x20, false), ConflictOutcome::Changed);
        assert!(sheet.apply_all);
        assert_eq!(sheet.focus, 3);
        assert_eq!(sheet.key(0x0D, false), ConflictOutcome::Changed);
        assert!(!sheet.apply_all);
        assert_eq!(sheet.key(0x09, true), ConflictOutcome::Changed);
        assert_eq!(sheet.focus, 2);
        assert_eq!(sheet.key(0x20, false), ConflictOutcome::Decide(ConflictDecision { choice: ConflictChoice::Skip, apply_to_all: false, cancel: false }));
        let mut sheet = ConflictSheet::preview();
        let decision = match sheet.key(0x0D, false) {
            ConflictOutcome::Decide(d) => d,
            other => panic!("expected decision, got {other:?}"),
        };
        assert_eq!(decision.choice, ConflictChoice::KeepBoth);
        assert!(!decision.apply_to_all);
        assert!(!decision.cancel);
        let esc = match sheet.key(0x1B, false) {
            ConflictOutcome::Decide(d) => d,
            other => panic!("expected escape decision, got {other:?}"),
        };
        assert!(esc.cancel);
        // pointer decisions use the shared layout
        let (w, h) = (1000.0, 680.0);
        let l = ConflictLayout::new(w, h);
        let mut sheet = ConflictSheet::preview();
        sheet.apply_all = false;
        let out = sheet.click(l.apply_row.x + 4.0, l.apply_row.y + 4.0, w, h);
        assert_eq!(out, ConflictOutcome::Changed);
        assert!(sheet.apply_all);
        let out = sheet.click(l.replace.x + 10.0, l.replace.y + 10.0, w, h);
        assert_eq!(out, ConflictOutcome::Decide(ConflictDecision { choice: ConflictChoice::Replace, apply_to_all: true, cancel: false }));
        let out = sheet.click(l.skip.x + 10.0, l.skip.y + 10.0, w, h);
        assert_eq!(out, ConflictOutcome::Decide(ConflictDecision { choice: ConflictChoice::Skip, apply_to_all: true, cancel: false }));
        assert!(sheet.click(w - 2.0, h - 2.0, w, h) == ConflictOutcome::None);
    }

    #[test]
    fn conflict_badges_and_layout_has_no_overlap() {
        let sheet = ConflictSheet::preview();
        assert_eq!(sheet.badges_for(false), (true, true));
        assert_eq!(sheet.badges_for(true), (false, false));
        let mut mixed = ConflictSheet::preview();
        mixed.src_modified = Some(100);
        mixed.dst_modified = Some(200);
        mixed.conflict.src_size = 10;
        mixed.conflict.dst_size = 20;
        assert_eq!(mixed.badges_for(false), (false, false));
        assert_eq!(mixed.badges_for(true), (true, true));
        for (w, h) in [(1000.0, 680.0), (640.0, 420.0)] {
            let l = ConflictLayout::new(w, h);
            assert!(l.modal.x >= 0.0 && l.modal.y >= 0.0);
            assert!(l.modal.x + l.modal.w <= w && l.modal.y + l.modal.h <= h);
            assert!(l.source.x + l.source.w < l.destination.x);
            assert!(l.source.y + l.source.h + 0.01 < l.apply_row.y, "cards overlap apply row at {w}x{h}");
            assert!(l.apply_row.y + l.apply_row.h < l.replace.y, "apply row overlaps buttons at {w}x{h}");
            assert!(l.replace.y + l.replace.h <= l.modal.y + l.modal.h);
            assert!(l.skip.x + l.skip.w <= l.modal.x + l.modal.w);
        }
    }

    #[test]
    fn all_new_transfer_keys_exist_in_every_shipped_locale() {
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
            for key in NEW_LOCALE_KEYS {
                let matches: Vec<&str> = text.lines().filter(|l| !l.starts_with('@')).filter_map(|l| l.split_once(" = ")).filter(|(k, _)| *k == *key).map(|(_, v)| v).collect();
                assert_eq!(matches.len(), 1, "{name}: expected exactly one entry for {key}");
                let value = matches[0].trim();
                assert!(!value.is_empty(), "{name}: empty translation for {key}");
                assert_eq!(value.matches("{}").count(), key.matches("{}").count(), "{name}: placeholder mismatch for {key}");
            }
        }
        assert!(smooth_core::i18n::known("Copying {}"));
    }

    #[test]
    fn preview_fixture_is_deterministic() {
        let a = preview_card();
        let b = preview_card();
        assert_eq!(a.files_done, b.files_done);
        assert_eq!(a.samples, b.samples);
        assert_eq!(a.progress_fraction(), 0.64);
        assert_eq!(a.speed_text(), "218 MB/s");
        let ui = preview_ui_conflict();
        assert!(ui.card.is_none() && ui.sheet.is_some());
        assert_eq!(ui.sheet.as_ref().unwrap().focus, 1);
        assert!(ui.sheet.as_ref().unwrap().utc_times);
    }

    #[test]
    fn grouped_counts_and_vector_chevron_direction() {
        assert_eq!(grouped_number(0), "0");
        assert_eq!(grouped_number(999), "999");
        assert_eq!(grouped_number(1_000), "1,000");
        assert_eq!(grouped_number(2_000), "2,000");
        assert_eq!(grouped_number(1_234_567), "1,234,567");
        let plural_text = plural_grouped(2000, "item", "items");
        assert!(plural_text.contains("2,000"), "plural text was {plural_text}");
        assert!(preview_card().header_text().contains("2,000"));
        let down = chevron_points(10.0, 10.0, 4.0, 2.0, false);
        assert!(down[1].1 > down[0].1 && down[1].1 > down[2].1, "expanded chevron must point down");
        let up = chevron_points(10.0, 10.0, 4.0, 2.0, true);
        assert!(up[1].1 < up[0].1 && up[1].1 < up[2].1, "collapsed chevron must point up");
        let card = preview_card();
        let l = CardLayout::new(1000.0, 680.0, &card);
        assert!((l.pause.y - (l.bounds.y + 120.0) - 27.0).abs() < 0.01, "telemetry-to-button gap must be 27 dp");
    }
}
