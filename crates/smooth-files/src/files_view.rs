//! Smooth Files view: browser state, shared layout, painting, pointer/keyboard behavior and overlays.
use crate::context_menu::{self, MenuAction, MenuContext, MenuEntry, MenuKind, MenuLayout};
use crate::quicklook_ui::{QuickLookAction, QuickLookLayout, QuickLookOverlay};
use crate::semantic::{self, IconKind};
use crate::settings_ui::{SettingsAction, SettingsSheet};
use crate::transfer_ui::{CardAction, ConflictDecision, ConflictOutcome, TransferUi};
use crate::ui::g;
use smooth_compose::painter::Shared;
use smooth_compose::{Align, Bitmap, Painter, TextStyle};
use smooth_core::bookmarks::{same_path, BookmarkList};
use smooth_core::color::{rgb, Color, Palette};
use smooth_core::config::AppConfig;
use smooth_core::date::Date;
use smooth_core::files::browse::{Activation, Browser, Entry, Sort, SortKey, Tracker};
use smooth_core::files::search::{DeepResult, SearchScope};
use smooth_core::files::{rename_selection, validate_name, FileCommand};
use smooth_core::i18n::{language_code, plural, tr};
use smooth_core::rect;
use smooth_core::workspace::{CommandMatch, CommandRef, CommandRegistry, Workspace, WorkspaceCommand};
use smooth_core::Rect;
use smooth_platform::folder::{Known, ListError, Place, PlaceKind, Row};
use smooth_platform::stats::DriveSpace;
use smooth_platform::util::to_local;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Window tint under the Files surfaces. Glass stays translucent but keeps text contrast.
pub fn glass_surface(pal: &Palette, glass: bool) -> smooth_core::color::Color {
    if glass {
        pal.solid.alpha(if pal.dark { 0.80 } else { 0.86 })
    } else {
        pal.solid
    }
}

/// High Contrast ignores glass tint and theme decoration: use documented system colours, opaque.
pub fn high_contrast_palette() -> Palette {
    let raw = smooth_platform::util::high_contrast_colors();
    let rgb = |v: u32| smooth_core::color::Color { r: (v & 0xff) as f32 / 255.0, g: ((v >> 8) & 0xff) as f32 / 255.0, b: ((v >> 16) & 0xff) as f32 / 255.0, a: 1.0 };
    let (window, text, highlight, highlight_text, face, gray) = (rgb(raw[0]), rgb(raw[1]), rgb(raw[2]), rgb(raw[3]), rgb(raw[4]), rgb(raw[5]));
    Palette {
        dark: window.luminance() < 0.5,
        text,
        dim: text,
        faint: gray,
        card: window,
        track: face,
        well: window,
        raised: face,
        glow: face,
        line: text,
        accent: highlight,
        on_accent: highlight_text,
        tint: (window, window),
        solid: window,
        rim: (text, text),
        edge: Some(text),
        good: text,
        warn: text,
        bad: text,
    }
}

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

pub const HEADER: f32 = 44.0;
pub const TOOLBAR: f32 = 40.0;
pub const COMMAND_BAR_H: f32 = 38.0;
pub const COLUMN: f32 = 28.0;
pub const STATUS: f32 = 28.0;
pub const ROW_H: f32 = 34.0;
pub const DRIVE_ROW_H: f32 = 50.0;
const SEARCH_BAR_H: f32 = 32.0;
const DEEP_ROW_H: f32 = 44.0;
const CRUMB_GAP: f32 = 18.0;
const CRUMB_PILL_X: f32 = 48.0; // shifted right for app icon
const CRUMB_TEXT_X: f32 = CRUMB_PILL_X + 11.0;
const SIZE_RIGHT_PAD: f32 = 18.0;
const CRUMB_ELLIPSIS: &str = "…";
const TAB_START: f32 = 48.0; // app icon + tabs start here
const TAB_H: f32 = 36.0; // taller tabs
const TAB_MIN_W: f32 = 88.0;
const TAB_MAX_W: f32 = 160.0;
const TAB_PLUS_W: f32 = 36.0;
const CAPTION_W: f32 = 138.0;
/// Pointer space reserved as a client tab strip before the caption buttons.
const TAB_ZONE_CAPTION_GAP: f32 = 16.0;
const APP_ICON_SIZE: f32 = 16.0;
const APP_ICON_X: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspacePreview {
    Tabs,
    Split,
    Palette,
    Bookmarks,
    Settings,
    Search,
    QuickLookImage,
    QuickLookText,
    QuickLookFolder,
    TransferCard,
    ConflictSheet,
    DndDropHighlight,
    Archive,
    Grid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ViewMode {
    Details,
    Grid,
}

impl ViewMode {
    #[allow(dead_code)]
    pub fn toggled(self) -> Self {
        match self {
            Self::Details => Self::Grid,
            Self::Grid => Self::Details,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandAction {
    New,
    Cut,
    Copy,
    Paste,
    Rename,
    Delete,
    Sort,
    Split,
    QuickLook,
}

impl CommandAction {
    const ALL: [Self; 9] = [Self::New, Self::Cut, Self::Copy, Self::Paste, Self::Rename, Self::Delete, Self::Sort, Self::Split, Self::QuickLook];

    fn label(self) -> &'static str {
        match self {
            Self::New => "New folder",
            Self::Cut => "Cut",
            Self::Copy => "Copy",
            Self::Paste => "Paste",
            Self::Rename => "Rename",
            Self::Delete => "Delete",
            Self::Sort => "Sort",
            Self::Split => "Split",
            Self::QuickLook => "Quick Look",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Cut => "cut",
            Self::Copy => "copy",
            Self::Paste => "paste",
            Self::Rename => "rename",
            Self::Delete => "delete",
            Self::Sort => "sort",
            Self::Split => "split",
            Self::QuickLook => "quicklook",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusAction {
    Details,
    Grid,
    Split,
    QuickLook,
}

#[derive(Clone, Copy, Debug)]
struct CommandBarHit {
    action: CommandAction,
    rect: Rect,
    enabled: bool,
    compact: bool,
}

#[derive(Clone, Copy, Debug)]
struct StatusControls {
    details: Rect,
    grid: Rect,
    view: Rect,
    split: Rect,
    quicklook: Rect,
}

fn view_mode_shortcut(vk: u16, ctrl: bool, shift: bool, alt: bool) -> Option<ViewMode> {
    if !ctrl || !shift || alt {
        return None;
    }
    match vk {
        0x31 => Some(ViewMode::Details),
        0x32 => Some(ViewMode::Grid),
        _ => None,
    }
}

/// One drop target in logical client coordinates. Zones are ordered by priority.
#[derive(Clone, Debug, PartialEq)]
pub struct DropZone {
    pub rect: (f32, f32, f32, f32),
    pub folder: PathBuf,
}

impl DropZone {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.rect.0 && y >= self.rect.1 && x < self.rect.0 + self.rect.2 && y < self.rect.1 + self.rect.3
    }
}

#[derive(Clone, Debug)]
struct PaletteState {
    query: String,
    focus: usize,
    matches: Vec<CommandMatch>,
}

#[derive(Clone, Copy, Debug)]
struct TabBox {
    index: usize,
    rect: Rect,
    close: Rect,
}

/// True when a pointer is in the interactive tab strip (client area, not caption drag).
pub(crate) fn tab_zone_hit(w: f32, x: f32, y: f32) -> bool {
    (0.0..HEADER).contains(&y) && x >= TAB_START && x < (w - CAPTION_W - TAB_ZONE_CAPTION_GAP).max(TAB_START)
}

#[derive(Clone, Copy, Debug)]
pub struct Pointer {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub right: bool,
    pub ctrl: bool,
    pub shift: bool,
}

/// One accessibility-visible row. `id` is snapshot-local (position+2); the provider also carries the
/// exact path so a stale provider can never activate a different entry after sorting or scrolling.
#[derive(Clone, Debug)]
pub struct UiaRow {
    pub name: String,
    pub path: PathBuf,
    pub selected: bool,
    pub focused: bool,
    pub rect: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    None,
    Changed,
    Navigate(PathBuf),
    OpenPath(PathBuf),
    Explore { path: PathBuf, select: Option<PathBuf> },
    CopyPath(PathBuf),
    CopyPathText(String),
    OpenTerminal(PathBuf),
    Refresh,
    Deferred(FileCommand),
    CopyFiles(Vec<PathBuf>),
    CutFiles(Vec<PathBuf>),
    Paste { destination: PathBuf },
    Rename { source: PathBuf, name: String },
    NewFolder { folder: PathBuf, base: String },
    Delete { paths: Vec<PathBuf>, permanent: bool },
    ConflictsResolve(ConflictDecision),
    TransferPause,
    TransferResume,
    TransferCancel,
    TransferDismiss,
    Undo,
    Redo,
    ShellMenu { paths: Vec<PathBuf>, folder: PathBuf, x: f32, y: f32 },
    OpenSettings,
    ToggleHiddenFiles,
    SettingsChanged(SettingsAction),
    StartDeepSearch { id: u64, root: PathBuf, query: String, show_hidden: bool },
    CancelDeepSearch,
    RevealInFolder { folder: PathBuf, item: PathBuf },
    OpenFolderNewTab { folder: PathBuf, select: Option<PathBuf> },
    QuickLookLoad { id: u64, path: PathBuf, is_folder: bool },
    QuickLookClose,
    ArchiveLoad { id: u64, archive: PathBuf, prefix: Vec<String> },
    ArchiveExtractHere { archives: Vec<PathBuf> },
    ArchiveExtractToFolder { archives: Vec<PathBuf> },
    CompressZip { sources: Vec<PathBuf>, destination: PathBuf },
}

#[derive(Clone, Debug)]
struct Toast {
    text: String,
    start_ms: u64,
}

const TOAST_MS: u64 = 3_200;

const ARCHIVE_BAR_H: f32 = 40.0;

#[derive(Clone, Debug)]
pub struct ArchiveView {
    pub archive: PathBuf,
    pub prefix: Vec<String>,
    pub loading: bool,
    pub error: Option<String>,
    pub request_id: Option<u64>,
    compressed: HashMap<PathBuf, u64>,
}

struct Request {
    id: u64,
    folder: PathBuf,
    reveal: Option<PathBuf>,
}

#[derive(Clone, Debug)]
struct Menu {
    kind: MenuKind,
    entries: Vec<MenuEntry>,
    layout: MenuLayout,
    focus: usize,
    anchor: (f32, f32),
    bookmark_index: Option<usize>,
    search_index: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarEntry {
    Place(usize),
    Bookmark(usize),
}

#[derive(Clone, Copy, Debug)]
struct SidebarRow {
    entry: SidebarEntry,
    y: f32,
    row: Rect,
    is_drive: bool,
}

#[derive(Clone, Debug)]
struct SidebarLayout {
    rows: Vec<SidebarRow>,
    dividers: Vec<f32>,
    bookmarks_header: Option<Rect>,
}

#[derive(Clone, Debug)]
struct InlineEdit {
    path: PathBuf,
    original: String,
    text: Vec<char>,
    start: usize,
    end: usize,
    error: Option<String>,
}

impl InlineEdit {
    fn begin(path: PathBuf, original: String, folder: bool) -> Self {
        let text: Vec<char> = original.chars().collect();
        let len = text.len();
        let (start, end) = rename_selection(&original, folder);
        Self { path, original, text, start: start.min(len), end: end.min(len), error: None }
    }
    fn name(&self) -> String {
        self.text.iter().collect()
    }
    fn selected(&self) -> Option<String> {
        (self.start < self.end).then(|| self.text[self.start..self.end].iter().collect())
    }
    fn replace_selection(&mut self, insert: &str) {
        let (a, b) = (self.start.min(self.end), self.start.max(self.end));
        let fresh: Vec<char> = insert.chars().filter(|c| !c.is_control()).collect();
        self.text.splice(a..b, fresh.iter().copied());
        self.start = a + fresh.len();
        self.end = self.start;
        self.error = None;
    }
    fn delete_selection(&mut self) -> bool {
        if self.start == self.end {
            return false;
        }
        let (a, b) = (self.start.min(self.end), self.start.max(self.end));
        self.text.drain(a..b);
        self.start = a;
        self.end = a;
        self.error = None;
        true
    }
    fn backspace(&mut self) {
        if self.delete_selection() || self.start == 0 {
            return;
        }
        self.start -= 1;
        self.end = self.start;
        self.text.remove(self.start);
        self.error = None;
    }
    fn delete(&mut self) {
        if self.delete_selection() || self.start >= self.text.len() {
            return;
        }
        self.text.remove(self.start);
        self.error = None;
    }
    fn left(&mut self) {
        if self.start != self.end {
            self.start = self.start.min(self.end);
            self.end = self.start;
            return;
        }
        self.start = self.start.saturating_sub(1);
        self.end = self.start;
    }
    fn right(&mut self) {
        if self.start != self.end {
            self.start = self.start.max(self.end);
            self.end = self.start;
            return;
        }
        self.start = (self.start + 1).min(self.text.len());
        self.end = self.start;
    }
}

#[derive(Clone, Debug)]
struct DeleteConfirm {
    paths: Vec<PathBuf>,
    delete_focus: bool,
}

#[derive(Clone, Debug)]
struct Properties {
    name: String,
    path: PathBuf,
    folder: bool,
    size: Option<u64>,
    modified: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
struct CrumbPiece {
    index: Option<usize>,
    x: f32,
    width: f32,
    separator: bool,
    current: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Body {
    Error,
    Loading,
    Empty,
    NoMatches,
    Rows,
}

const MAX_THUMBNAILS: usize = 128;
const MAX_THUMBNAIL_BATCH: usize = 8;

struct ThumbEntry {
    bitmap: Rc<Bitmap>,
    tick: u64,
}

/// Access-order LRU of decoded CPU bitmaps. It never owns a WIC/D2D interface; every eviction,
/// replacement and clear explicitly releases any uploaded GPU bitmap.
struct ThumbCache {
    entries: HashMap<PathBuf, ThumbEntry>,
    limit: usize,
    tick: u64,
}

impl ThumbCache {
    fn new(limit: usize) -> Self {
        Self { entries: HashMap::new(), limit: limit.max(1), tick: 0 }
    }
    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
    fn contains(&self, path: &Path) -> bool {
        self.entries.contains_key(path)
    }
    fn get(&mut self, path: &Path) -> Option<Rc<Bitmap>> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(path)?;
        entry.tick = tick;
        Some(entry.bitmap.clone())
    }
    fn insert(&mut self, path: PathBuf, bitmap: Rc<Bitmap>) {
        if let Some(old) = self.entries.remove(&path) {
            old.bitmap.release_gpu();
        }
        while self.entries.len() >= self.limit {
            let Some(oldest) = self.entries.iter().min_by_key(|(_, e)| e.tick).map(|(p, _)| p.clone()) else { break };
            if let Some(old) = self.entries.remove(&oldest) {
                old.bitmap.release_gpu();
            }
        }
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        self.entries.insert(path, ThumbEntry { bitmap, tick });
    }
    fn clear(&mut self) {
        for (_, entry) in self.entries.drain() {
            entry.bitmap.release_gpu();
        }
    }
}

impl Drop for ThumbCache {
    fn drop(&mut self) {
        self.clear();
    }
}

pub struct FilesView {
    browser: Browser,
    tracker: Tracker,
    session: u64,
    requested: Option<Request>,
    loading: bool,
    error: Option<String>,
    places: Vec<Place>,
    filter_focus: bool,
    location_focus: bool,
    location_text: String,
    location_fresh: bool,
    focus_visible: bool,
    scroll_top: usize,
    menu: Option<Menu>,
    properties: Option<Properties>,
    utc_times: bool,
    snap_cursor: bool,
    high_contrast: bool,
    hover: Option<(f32, f32)>,
    editor: Option<InlineEdit>,
    confirm_delete: Option<DeleteConfirm>,
    cut_paths: HashSet<PathBuf>,
    op_error: Option<String>,
    clipboard_owner: isize,
    viewport: std::cell::Cell<(f32, f32)>,
    clipboard_has_files: bool,
    workspace: Workspace,
    bookmarks: BookmarkList,
    bookmarks_dirty: bool,
    session_dirty: bool,
    registry: CommandRegistry,
    palette: Option<PaletteState>,
    split_entries: Vec<Entry>,
    split_path: PathBuf,
    transfer: TransferUi,
    settings: Option<SettingsSheet>,
    quicklook: Option<QuickLookOverlay>,
    quicklook_id: u64,
    archive: Option<ArchiveView>,
    archive_seq: u64,
    show_hidden: bool,
    search_scope: SearchScope,
    search_id: u64,
    deep_searching: bool,
    deep_capped: bool,
    deep_scanned_dirs: u64,
    deep_results: Vec<DeepResult>,
    deep_selected: Option<usize>,
    deep_scroll: usize,
    swallow_char: bool,
    toast: Option<Toast>,
    drop_highlight: Option<PathBuf>,
    view_mode: ViewMode,
    drive_space: HashMap<char, DriveSpace>,
    grid_scroll: usize,
    thumbs: RefCell<ThumbCache>,
    thumb_pending: RefCell<HashSet<PathBuf>>,
    thumb_failed: RefCell<HashSet<PathBuf>>,
    thumb_generation: u64,
    thumb_folder: PathBuf,
}

fn synthetic_places() -> Vec<Place> {
    let mut out = Vec::new();
    let mut push = |kind, path: &str| out.push(Place { kind, path: PathBuf::from(path) });
    push(PlaceKind::Known(Known::Home), r"C:\Users\Ada");
    push(PlaceKind::Known(Known::Desktop), r"C:\Users\Ada\Desktop");
    push(PlaceKind::Known(Known::Downloads), r"C:\Users\Ada\Downloads");
    push(PlaceKind::Known(Known::Documents), r"C:\Users\Ada\Documents");
    push(PlaceKind::Known(Known::Pictures), r"C:\Users\Ada\Pictures");
    push(PlaceKind::Drive('C'), r"C:\");
    push(PlaceKind::Drive('D'), r"D:\");
    out
}

impl FilesView {
    /// Production constructor. Places load off the UI thread and are installed via `set_places`.
    pub fn new(folder: PathBuf) -> Self {
        Self::with_places(folder, Vec::new())
    }

    pub fn set_places(&mut self, places: Vec<Place>) {
        self.places = places;
    }

    fn with_places(folder: PathBuf, places: Vec<Place>) -> Self {
        let split_path = folder.clone();
        let thumb_folder = folder.clone();
        Self {
            browser: Browser::new(folder.clone()),
            workspace: Workspace::new(folder),
            bookmarks: BookmarkList::new(),
            bookmarks_dirty: false,
            session_dirty: false,
            registry: CommandRegistry::new(),
            palette: None,
            split_entries: Vec::new(),
            split_path,
            tracker: Tracker::default(),
            session: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            requested: None,
            loading: false,
            error: None,
            places,
            filter_focus: false,
            location_focus: false,
            location_text: String::new(),
            location_fresh: false,
            focus_visible: false,
            scroll_top: 0,
            menu: None,
            properties: None,
            utc_times: false,
            snap_cursor: false,
            high_contrast: false,
            hover: None,
            editor: None,
            confirm_delete: None,
            cut_paths: HashSet::new(),
            op_error: None,
            clipboard_owner: 0,
            viewport: std::cell::Cell::new((1000.0, 680.0)),
            clipboard_has_files: false,
            transfer: TransferUi::default(),
            settings: None,
            quicklook: None,
            quicklook_id: 0,
            archive: None,
            archive_seq: 0,
            show_hidden: false,
            search_scope: SearchScope::ThisFolder,
            search_id: 0,
            deep_searching: false,
            deep_capped: false,
            deep_scanned_dirs: 0,
            deep_results: Vec::new(),
            deep_selected: None,
            deep_scroll: 0,
            swallow_char: false,
            toast: None,
            drop_highlight: None,
            view_mode: ViewMode::Details,
            drive_space: HashMap::new(),
            grid_scroll: 0,
            thumbs: RefCell::new(ThumbCache::new(MAX_THUMBNAILS)),
            thumb_pending: RefCell::new(HashSet::new()),
            thumb_failed: RefCell::new(HashSet::new()),
            thumb_generation: 1,
            thumb_folder,
        }
    }

    pub fn set_high_contrast(&mut self, on: bool) {
        self.high_contrast = on;
    }

    pub fn set_clipboard_owner(&mut self, owner: isize) {
        self.clipboard_owner = owner;
    }

    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    pub fn bookmarks(&self) -> &BookmarkList {
        &self.bookmarks
    }

    pub fn is_split(&self) -> bool {
        self.workspace.is_split()
    }

    pub fn split_path(&self) -> &Path {
        &self.split_path
    }

    pub fn take_session_dirty(&mut self) -> bool {
        std::mem::take(&mut self.session_dirty)
    }

    pub fn take_bookmarks_dirty(&mut self) -> bool {
        std::mem::take(&mut self.bookmarks_dirty)
    }

    /// Install a restored workspace session and bookmark list on startup without firing dirty flags.
    pub fn restore_session(&mut self, mut workspace: Workspace, bookmarks: BookmarkList) {
        if workspace.is_split() {
            workspace.set_active_pane(0);
            if let Some(right) = workspace.pane(1) {
                self.split_path = right.active_path().to_path_buf();
            }
        }
        let active_path = workspace.active_path().to_path_buf();
        let active_sort = workspace.active_pane().sort;
        self.browser = Browser::new(active_path.clone());
        self.browser.set_sort(active_sort);
        self.browser.set_show_hidden(self.show_hidden);
        if !workspace.is_split() {
            self.split_path = active_path;
            self.split_entries.clear();
        }
        self.workspace = workspace;
        self.bookmarks = bookmarks;
        self.scroll_top = 0;
        self.session_dirty = false;
        self.bookmarks_dirty = false;
    }

    pub fn set_show_hidden(&mut self, show: bool) {
        self.show_hidden = show;
        self.browser.set_show_hidden(show);
        if let Some(sheet) = self.settings.as_mut() {
            sheet.config.show_hidden = show;
        }
    }

    #[cfg(test)]
    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    pub fn open_settings(&mut self, config: AppConfig) {
        self.settings = Some(SettingsSheet::new(config));
        self.palette = None;
        self.menu = None;
        self.properties = None;
        self.confirm_delete = None;
        self.editor = None;
        self.filter_focus = false;
        self.location_focus = false;
        self.location_text.clear();
    }

    pub fn sync_settings_win_e(&mut self, enabled: bool) {
        if let Some(sheet) = self.settings.as_mut() {
            sheet.config.win_e_background = enabled;
        }
    }

    #[cfg(test)]
    pub fn settings_open(&self) -> bool {
        self.settings.is_some()
    }

    pub fn uia_settings_items(&self, w: f32, h: f32) -> Option<(Rect, Vec<crate::settings_ui::SettingsA11yItem>)> {
        let sheet = self.settings.as_ref()?;
        let l = crate::settings_ui::SettingsLayout::new(w, h);
        Some((l.modal, sheet.accessibility_items(w, h)))
    }

    pub fn uia_quicklook(&self, w: f32, h: f32) -> Option<(String, String, Rect, Rect, Rect)> {
        let ql = self.quicklook.as_ref()?;
        let l = QuickLookLayout::new(w, h);
        Some((ql.name.clone(), ql.subtitle(), l.modal, l.open_btn, l.close))
    }

    #[cfg(test)]
    pub fn quicklook_open(&self) -> bool {
        self.quicklook.is_some()
    }

    /// Explicitly close Quick-Look and dispose any retained D2D GPU bitmap.
    pub fn close_quicklook(&mut self) -> Outcome {
        if let Some(mut ql) = self.quicklook.take() {
            ql.dispose_bitmap();
            self.focus_visible = true;
            Outcome::QuickLookClose
        } else {
            Outcome::None
        }
    }

    pub fn on_quicklook_ready(&mut self, window: u64, id: u64, result: smooth_platform::quicklook::QuickLookResult) -> bool {
        if !self.accepts(window) || id != self.quicklook_id {
            return false;
        }
        let Some(ql) = self.quicklook.as_mut() else {
            return false;
        };
        ql.apply_result(result)
    }

    fn open_quicklook_for_current(&mut self) -> Outcome {
        if self.archive.is_some() {
            return Outcome::None;
        }
        let item = if self.is_deep_results_view() {
            let total = self.deep_results.len();
            self.deep_selected.and_then(|pos| self.deep_results.get(pos).map(|hit| (hit.path.clone(), hit.name.clone(), hit.folder, hit.size, hit.modified, Some((pos, total)))))
        } else {
            let visible = self.browser.visible_indices();
            let total = visible.len();
            let pos = self.browser.cursor_position().or_else(|| visible.iter().position(|&idx| self.browser.is_selected(idx)));
            pos.and_then(|p| {
                let &idx = visible.get(p)?;
                let e = self.browser.entries().get(idx)?;
                Some((e.path.clone(), e.name.clone(), e.folder, e.size, e.modified, Some((p, total))))
            })
        };
        let Some((path, name, is_folder, size, modified, position)) = item else {
            return Outcome::None;
        };
        if let Some(mut prev) = self.quicklook.take() {
            prev.dispose_bitmap();
        }
        self.menu = None;
        self.properties = None;
        self.palette = None;
        self.confirm_delete = None;
        self.editor = None;
        self.filter_focus = false;
        self.location_focus = false;
        self.location_text.clear();
        self.quicklook_id = self.quicklook_id.wrapping_add(1).max(1);
        let id = self.quicklook_id;
        self.quicklook = Some(QuickLookOverlay::loading(path.clone(), name, is_folder, size, modified, position));
        Outcome::QuickLookLoad { id, path, is_folder }
    }

    fn step_quicklook(&mut self, delta: i32, rows: usize) -> Outcome {
        if self.is_deep_results_view() {
            let total = self.deep_results.len();
            let current = self.deep_selected.unwrap_or(0);
            let Some(next) = smooth_core::quicklook::step_visible_index(current, total, delta) else {
                return Outcome::None;
            };
            self.deep_selected = Some(next);
            let deep_rows = self.active_rows_for(self.viewport.get().1).max(1);
            self.reveal_deep_selection(deep_rows);
            let hit = self.deep_results[next].clone();
            self.quicklook_id = self.quicklook_id.wrapping_add(1).max(1);
            let id = self.quicklook_id;
            if let Some(ql) = self.quicklook.as_mut() {
                ql.switch_to(hit.path.clone(), hit.name, hit.folder, hit.size, hit.modified, Some((next, total)));
            }
            return Outcome::QuickLookLoad { id, path: hit.path, is_folder: hit.folder };
        }
        let total = self.browser.visible_indices().len();
        let current = self.browser.cursor_position().unwrap_or(0);
        let Some(next) = smooth_core::quicklook::step_visible_index(current, total, delta) else {
            return Outcome::None;
        };
        self.browser.click(next, false, false);
        self.reveal_cursor(rows);
        let Some(entry) = self.entry_at_position(next) else {
            return Outcome::None;
        };
        self.quicklook_id = self.quicklook_id.wrapping_add(1).max(1);
        let id = self.quicklook_id;
        if let Some(ql) = self.quicklook.as_mut() {
            ql.switch_to(entry.path.clone(), entry.name, entry.folder, entry.size, entry.modified, Some((next, total)));
        }
        Outcome::QuickLookLoad { id, path: entry.path, is_folder: entry.folder }
    }

    fn open_quicklook_target(&mut self, path: PathBuf) -> Outcome {
        let is_folder = self.quicklook.as_ref().is_some_and(|ql| ql.is_folder);
        let _ = self.close_quicklook();
        if is_folder {
            self.browser.navigate(path.clone());
            self.workspace.set_active_path(&path);
            self.session_dirty = true;
            self.scroll_top = 0;
            self.filter_focus = false;
            self.reset_search_state();
            Outcome::Navigate(path)
        } else {
            Outcome::OpenPath(path)
        }
    }

    /// Host refreshes this capability before Press/Key instead of waiting for WM_CLIPBOARDUPDATE.
    /// If a menu is open, rebuild it in place and keep focus on the same action when still enabled.
    pub fn set_clipboard_has_files(&mut self, on: bool) -> bool {
        if self.clipboard_has_files == on {
            return false;
        }
        self.clipboard_has_files = on;
        if let Some((kind, bookmark_index)) = self.menu.as_ref().map(|m| (m.kind, m.bookmark_index)) {
            let ctx = self.menu_context(kind, bookmark_index);
            if let Some(menu) = self.menu.as_mut() {
                let focused = menu.entries.get(menu.focus).map(|e| e.action);
                menu.entries = context_menu::entries_for(menu.kind, ctx);
                menu.focus = focused.and_then(|action| menu.entries.iter().position(|e| e.action == action && e.enabled)).or_else(|| context_menu::first_enabled(&menu.entries)).unwrap_or(0);
            }
        }
        true
    }

    /// Cut rows are dimmed only while the owning clipboard payload is still current.
    pub fn set_cut_paths(&mut self, paths: Vec<PathBuf>) -> bool {
        let next: HashSet<PathBuf> = paths.into_iter().collect();
        if next == self.cut_paths {
            return false;
        }
        self.cut_paths = next;
        true
    }

    pub fn set_op_error(&mut self, error: Option<String>) {
        self.op_error = error;
        if self.op_error.is_some() {
            self.editor = None;
        }
    }

    /// Cancel inline edit and delete confirmation (focus loss, view teardown, navigation).
    pub fn focus_lost(&mut self) -> bool {
        let (w, h) = self.viewport.get();
        let transfer_changed = self.transfer.set_card_hover(w, h, None);
        self.swallow_char = false;
        transfer_changed | self.editor.take().is_some() | self.confirm_delete.take().is_some() | self.menu.take().is_some()
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        self.browser.selected()
    }

    /// Keep the cursor/selection row inside the visible details viewport.
    pub fn ensure_selection_visible(&mut self, h: f32) {
        let rows = Self::rows_for(h);
        if rows == 0 {
            return;
        }
        let Some(cursor) = self.browser.cursor().map(Path::to_path_buf) else {
            return;
        };
        let Some(pos) = self.browser.visible_indices().iter().position(|&i| self.browser.entries()[i].path == cursor) else {
            return;
        };
        if pos < self.scroll_top {
            self.scroll_top = pos;
        } else if pos >= self.scroll_top + rows {
            self.scroll_top = pos + 1 - rows;
        }
    }

    /// Start inline rename for an existing row. Used by F2 and by the new-folder completion path
    /// after the listing containing the created folder has been applied.
    pub fn begin_rename_path(&mut self, path: &Path) -> bool {
        let Some(entry) = self.browser.entries().iter().find(|e| e.path == path).cloned() else {
            return false;
        };
        if !self.browser.query().is_empty() {
            self.browser.set_query("");
            self.scroll_top = 0;
        }
        self.browser.reveal(entry.path.clone());
        self.filter_focus = false;
        self.location_focus = false;
        self.location_text.clear();
        self.confirm_delete = None;
        self.op_error = None;
        self.editor = Some(InlineEdit::begin(entry.path, entry.name, entry.folder));
        self.focus_visible = true;
        true
    }

    /// Clear pointer hover when the cursor leaves the client area.
    pub fn hover_left(&mut self) -> bool {
        let (w, h) = self.viewport.get();
        let card_changed = self.transfer.set_card_hover(w, h, None);
        let list_changed = self.hover.take().is_some();
        card_changed | list_changed
    }

    /// Tracks pointer position for hover fills; returns true when the position changed.
    pub fn hover_at(&mut self, x: f32, y: f32) -> bool {
        let (vw, vh) = self.viewport.get();
        if self.transfer.sheet.is_some() {
            let mut changed = self.transfer.set_card_hover(vw, vh, None);
            if self.hover.take().is_some() {
                changed = true;
            }
            return changed;
        }
        let next = Some((x, y));
        let changed = self.hover != next;
        if changed {
            self.hover = next;
        }
        let mut focus_changed = false;
        if let Some(menu) = self.menu.as_mut() {
            if let Some(index) = menu.layout.hit(x, y) {
                if menu.entries.get(index).is_some_and(|e| e.enabled) && menu.focus != index {
                    menu.focus = index;
                    focus_changed = true;
                }
            }
        }
        let card_changed = self.transfer.set_card_hover(vw, vh, next);
        changed || focus_changed || card_changed
    }

    /// Deterministic fixture for tests and the render harness; never reads the real filesystem.
    pub fn fixture() -> Self {
        let folder = PathBuf::from(r"C:\Projects\smooth");
        let mut view = Self::with_places(folder.clone(), synthetic_places());
        view.utc_times = true;
        let row = |name: &str, is_folder: bool, size: Option<u64>, modified: Option<i64>| Entry { name: name.into(), path: folder.join(name), folder: is_folder, hidden: false, size, modified };
        view.browser.set_entries(vec![
            row("design", true, None, Some(1_767_225_600)),
            row("docs", true, None, Some(1_767_139_200)),
            row("src", true, None, Some(1_767_398_400)),
            row("tests", true, None, Some(1_767_312_000)),
            row("README.md", false, Some(2_048), Some(1_767_398_400)),
            row("Cargo.toml", false, Some(1_284), Some(1_767_225_600)),
            row("notes-2026-12-29.md", false, Some(864), Some(1_767_398_400)),
            row("স্ক্রিনশট.png", false, Some(184_320), Some(1_767_398_400)),
            row("অনেক_লম্বা_বাংলা_স্ক্রিনশট_ফাইলের_নাম_২০২৬_আরও_অনেক_লম্বা_নাম_পরীক্ষা.png", false, Some(245_760), Some(1_767_398_400)),
        ]);
        view.browser.reveal(folder.join("README.md"));
        view.drive_space.insert('C', DriveSpace { available: 229_780_922_368, total: 549_755_813_888 });
        view.drive_space.insert('D', DriveSpace { available: 126_701_862_912, total: 1_099_511_627_776 });
        view
    }

    /// Set the drop-target accent and report whether the view needs repainting.
    pub fn set_drop_highlight(&mut self, folder: Option<PathBuf>) -> bool {
        if self.drop_highlight != folder {
            self.drop_highlight = folder;
            true
        } else {
            false
        }
    }

    /// Owned, modal-aware hit-test snapshot for the OLE drop target. Logical coordinates.
    pub fn drop_zones(&self, w: f32, h: f32) -> Vec<DropZone> {
        if self.archive.is_some() {
            return Vec::new();
        }
        if self.palette.is_some() || self.menu.is_some() || self.editor.is_some() || self.properties.is_some() || self.confirm_delete.is_some() || self.transfer.sheet.is_some() {
            return Vec::new();
        }
        let mut zones = Vec::new();
        for tab_box in self.tab_boxes(w) {
            if let Some(tab) = self.workspace.active_pane().tabs.get(tab_box.index) {
                zones.push(DropZone { rect: (tab_box.rect.x, tab_box.rect.y, tab_box.rect.w, tab_box.rect.h), folder: tab.path.clone() });
            }
        }
        let sidebar = Self::sidebar_width(w);
        let top = HEADER + TOOLBAR + COMMAND_BAR_H;
        let rows_y = self.rows_top();
        if self.workspace.is_split() {
            let area_x = sidebar;
            let area_w = w - sidebar;
            let area_h = h - STATUS - top;
            if area_w >= 160.0 && area_h >= 100.0 {
                let divider_x = area_x + area_w * 0.5;
                let gap = 6.0;
                let pane_w = (area_w * 0.5 - gap).max(0.0);
                let left = (area_x, top, pane_w, area_h);
                let right = (divider_x + gap, top, pane_w, area_h);
                let split_rows_y = top + 52.0 + 26.0;
                let available_rows = (((top + area_h - split_rows_y - 6.0).max(0.0)) / ROW_H).floor() as usize;
                for (line, entry) in self.browser.entries().iter().take(available_rows).enumerate() {
                    if entry.folder {
                        zones.push(DropZone { rect: (left.0 + 7.0, split_rows_y + line as f32 * ROW_H + 1.0, (left.2 - 14.0).max(0.0), ROW_H - 2.0), folder: entry.path.clone() });
                    }
                }
                for (line, entry) in self.split_entries.iter().take(available_rows).enumerate() {
                    if entry.folder {
                        zones.push(DropZone { rect: (right.0 + 7.0, split_rows_y + line as f32 * ROW_H + 1.0, (right.2 - 14.0).max(0.0), ROW_H - 2.0), folder: entry.path.clone() });
                    }
                }
                zones.push(DropZone { rect: left, folder: self.browser.folder().to_path_buf() });
                zones.push(DropZone { rect: right, folder: self.split_path.clone() });
                return zones;
            }
        }
        if self.grid_shown() {
            let visible = self.browser.visible_indices();
            let layout = self.grid_layout(w, h, visible.len());
            for pos in layout.visible_range() {
                let Some(&index) = visible.get(pos) else { continue };
                let entry = &self.browser.entries()[index];
                if entry.folder {
                    zones.push(DropZone { rect: (layout.tile(pos).x, layout.tile(pos).y, layout.tile(pos).w, layout.tile(pos).h), folder: entry.path.clone() });
                }
            }
            let side_layout = self.sidebar_layout(w, h);
            for item in &side_layout.rows {
                if let SidebarEntry::Bookmark(index) = item.entry {
                    if let Some(bm) = self.bookmarks.items().get(index) {
                        zones.push(DropZone { rect: (item.row.x, item.row.y, item.row.w, item.row.h), folder: bm.path.clone() });
                    }
                }
            }
            let area = self.grid_area(w, h);
            zones.push(DropZone { rect: (area.x, area.y, area.w, area.h), folder: self.browser.folder().to_path_buf() });
            return zones;
        }
        let rows = Self::rows_for(h);
        let range = self.view_range(rows);
        let visible = self.browser.visible_indices();
        for (line, pos) in range.enumerate() {
            let Some(&index) = visible.get(pos) else { continue };
            let entry = &self.browser.entries()[index];
            if entry.folder {
                zones.push(DropZone { rect: (sidebar + 8.0, rows_y + line as f32 * ROW_H + 1.0, (w - sidebar - 16.0).max(0.0), ROW_H - 2.0), folder: entry.path.clone() });
            }
        }
        let side_layout = self.sidebar_layout(w, h);
        for item in &side_layout.rows {
            if let SidebarEntry::Bookmark(index) = item.entry {
                if let Some(bm) = self.bookmarks.items().get(index) {
                    zones.push(DropZone { rect: (item.row.x, item.row.y, item.row.w, item.row.h), folder: bm.path.clone() });
                }
            }
        }
        zones.push(DropZone { rect: (sidebar, rows_y, (w - sidebar).max(0.0), (h - STATUS - rows_y).max(0.0)), folder: self.browser.folder().to_path_buf() });
        zones
    }

    /// Selected paths when a pointer press landed on a selected browser row (excluding empty space
    /// and chrome), for the drag threshold check in the host.
    pub fn drag_candidates(&self, x: f32, y: f32, w: f32, h: f32) -> Option<Vec<PathBuf>> {
        if self.archive.is_some() {
            return None;
        }
        if self.menu.is_some() || self.editor.is_some() || self.confirm_delete.is_some() || self.transfer.sheet.is_some() {
            return None;
        }
        let rows = Self::rows_for(h);
        let pos = self.row_position(x, y, w, h, rows)?;
        let selected = self.browser.visible_indices().get(pos).is_some_and(|&index| self.browser.is_selected(index));
        selected.then(|| self.selected_paths())
    }

    /// Deterministic Phase-1 workspace scenes for the render harness and visual review.
    pub fn preview_workspace(&mut self, kind: WorkspacePreview, w: f32, h: f32) {
        self.viewport.set((w, h));
        match kind {
            WorkspacePreview::Tabs => {
                self.workspace.rename_tab(0, "smooth");
                self.workspace.pin_tab(0, true);
                self.workspace.open_tab(PathBuf::from(r"C:\Projects\design"));
                self.workspace.open_tab(PathBuf::from(r"C:\Projects\research"));
                self.workspace.open_tab(PathBuf::from(r"C:\Projects\screenshots"));
                self.workspace.activate_tab(0);
            }
            WorkspacePreview::Split => {
                let right = PathBuf::from(r"C:\Projects\design");
                if !self.workspace.is_split() {
                    self.workspace.toggle_split();
                }
                if let Some(pane) = self.workspace.pane_mut(1) {
                    pane.set_active_path(&right);
                    pane.set_sort(Sort { key: SortKey::Name, ascending: true });
                    pane.set_selection(vec![right.join("brand-guidelines.pdf")]);
                }
                self.workspace.set_active_pane(0);
                self.split_path = right.clone();
                let row = |name: &str, folder: bool, size: Option<u64>, modified: i64| Entry { name: name.into(), path: right.join(name), folder, hidden: false, size, modified: Some(modified) };
                self.split_entries = vec![
                    row("brand", true, None, 1_767_398_400),
                    row("motion", true, None, 1_767_225_600),
                    row("exports", true, None, 1_767_139_200),
                    row("brand-guidelines.pdf", false, Some(4_812_800), 1_767_398_400),
                    row("launch-cover.fig", false, Some(1_248_512), 1_767_398_400),
                    row("palette-tokens.json", false, Some(18_432), 1_767_225_600),
                    row("প্রকল্প-নোট.md", false, Some(2_048), 1_767_139_200),
                ];
            }
            WorkspacePreview::Palette => {
                self.open_palette();
                let query = if language_code() == "bn" { "ট্যাব" } else { "tab" };
                if let Some(palette) = self.palette.as_mut() {
                    palette.query = query.into();
                    palette.focus = 0;
                }
                self.refresh_palette();
            }
            WorkspacePreview::Bookmarks => {
                self.bookmarks = BookmarkList::new();
                self.bookmarks.add(PathBuf::from(r"C:\Projects\smooth"), None);
                self.bookmarks.add(PathBuf::from(r"C:\Projects\design"), None);
                self.bookmarks.add(PathBuf::from(r"C:\Users\Ada\প্রকল্প নথি"), None);
                self.bookmarks.add(PathBuf::from(r"C:\Users\Ada\বাংলা ডকুমেন্টস ও নোটস"), None);
            }
            WorkspacePreview::Settings => {
                self.settings = Some(SettingsSheet::preview());
                self.transfer = TransferUi::default();
                self.palette = None;
                self.properties = None;
                self.confirm_delete = None;
                self.editor = None;
                self.menu = None;
            }
            WorkspacePreview::Search => {
                self.settings = None;
                self.palette = None;
                self.menu = None;
                self.filter_focus = true;
                self.search_scope = SearchScope::Subfolders;
                self.deep_searching = false;
                self.deep_capped = false;
                self.deep_scanned_dirs = 14;
                let root = self.browser.folder().to_path_buf();
                let is_bn = language_code() == "bn";
                let query = if is_bn { "স্ক্রিন" } else { "scr" };
                self.browser.set_query(query);
                let make_hit = |name: &str, rel_dir: &str, folder: bool, size: Option<u64>, modified: i64| {
                    let path = if rel_dir.is_empty() { root.join(name) } else { root.join(rel_dir).join(name) };
                    let m = smooth_core::files::search::deep_match(query, name, rel_dir).unwrap_or(smooth_core::files::search::FuzzyMatch { score: 500, positions: Vec::new() });
                    DeepResult { name: name.into(), path, rel_dir: rel_dir.into(), folder, hidden: false, size, modified: Some(modified), score: m.score, positions: m.positions }
                };
                self.deep_results = if is_bn {
                    vec![
                        make_hit("স্ক্রিনশট.png", "", false, Some(184_320), 1_767_398_400),
                        make_hit("স্ক্রিন-লেআউট.fig", r"design\ui", false, Some(1_248_512), 1_767_312_000),
                        make_hit("স্ক্রিন-রিভিউ", r"প্রকল্প\ক্যাপচার", true, None, 1_767_225_600),
                        make_hit("অনেক_লম্বা_বাংলা_স্ক্রিনশট_নোট_২০২৬.md", r"docs\বাংলা-নথি", false, Some(4_096), 1_767_139_200),
                        make_hit("ডিসপ্লে-স্ক্রিন-টেস্ট.rs", r"crates\smooth-files\src", false, Some(12_800), 1_767_139_200),
                    ]
                } else {
                    vec![
                        make_hit("screenshot-review.png", r"assets\captures", false, Some(245_760), 1_767_398_400),
                        make_hit("scroll_view.rs", r"crates\smooth-files\src", false, Some(18_432), 1_767_312_000),
                        make_hit("screen-specs", r"design\v03", true, None, 1_767_225_600),
                        make_hit("smooth_core.rs", r"crates\files-core\src", false, Some(9_216), 1_767_139_200),
                        make_hit("স্ক্রিনশট-capture.png", r"প্রকল্প\স্ক্রিনশট", false, Some(184_320), 1_767_139_200),
                    ]
                };
                self.deep_selected = Some(0);
                self.deep_scroll = 0;
            }
            WorkspacePreview::QuickLookImage => {
                self.quicklook = Some(QuickLookOverlay::preview_image());
                self.settings = None;
                self.transfer = TransferUi::default();
                self.palette = None;
                self.properties = None;
                self.confirm_delete = None;
                self.editor = None;
                self.menu = None;
            }
            WorkspacePreview::QuickLookText => {
                self.quicklook = Some(QuickLookOverlay::preview_text());
                self.settings = None;
                self.transfer = TransferUi::default();
                self.palette = None;
                self.properties = None;
                self.confirm_delete = None;
                self.editor = None;
                self.menu = None;
            }
            WorkspacePreview::QuickLookFolder => {
                self.quicklook = Some(QuickLookOverlay::preview_folder());
                self.settings = None;
                self.transfer = TransferUi::default();
                self.palette = None;
                self.properties = None;
                self.confirm_delete = None;
                self.editor = None;
                self.menu = None;
            }
            WorkspacePreview::TransferCard => {
                self.transfer = TransferUi::default();
                self.transfer.now_ms = 5_000;
                self.transfer.card = Some(crate::transfer_ui::preview_card());
            }
            WorkspacePreview::DndDropHighlight => {
                self.drop_highlight = self.browser.entries().iter().find(|e| e.folder).map(|e| e.path.clone());
                self.hover = None;
            }
            WorkspacePreview::Grid => {
                self.settings = None;
                self.transfer = TransferUi::default();
                self.palette = None;
                self.properties = None;
                self.confirm_delete = None;
                self.editor = None;
                self.menu = None;
                self.quicklook = None;
                self.archive = None;
                self.view_mode = ViewMode::Grid;
                self.grid_scroll = 0;
                self.scroll_top = 0;
                self.viewport.set((w, h));
                let folder = self.browser.folder().to_path_buf();
                let row = |name: &str, is_folder: bool, size: Option<u64>, modified: i64| Entry {
                    name: name.into(),
                    path: folder.join(name),
                    folder: is_folder,
                    hidden: false,
                    size,
                    modified: Some(modified),
                };
                self.browser.set_query("");
                self.browser.set_entries(vec![
                    row("design", true, None, 1_767_225_600),
                    row("src", true, None, 1_767_398_400),
                    row("build.log", false, Some(14_336), 1_767_312_000),
                    row("Cargo.toml", false, Some(1_284), 1_767_225_600),
                    row("cover-light.jpg", false, Some(212_480), 1_767_398_400),
                    row("project-assets.zip", false, Some(842_240), 1_767_139_200),
                    row("README.md", false, Some(2_048), 1_767_398_400),
                    row("screenshot.png", false, Some(184_320), 1_767_398_400),
                    row("soundtrack.mp3", false, Some(3_145_728), 1_767_139_200),
                    row("অনেক_লম্বা_বাংলা_স্ক্রিনশট_ফাইলের_নাম_২০২৬_আরও_অনেক_লম্বা_নাম_পরীক্ষা.png", false, Some(245_760), 1_767_398_400),
                ]);
                // Build real 24-bit BMP bytes in memory and decode them through WIC, so the
                // preview exercises the same decoder path as Quick Look without touching disk.
                let pixels = |ow: u32, oh: u32, a: (u8, u8, u8), b: (u8, u8, u8)| {
                    let row = (ow * 3).div_ceil(4) * 4;
                    let size = 54 + row * oh;
                    let mut bytes = Vec::with_capacity(size as usize);
                    bytes.extend_from_slice(b"BM");
                    bytes.extend_from_slice(&size.to_le_bytes());
                    bytes.extend_from_slice(&0u32.to_le_bytes());
                    bytes.extend_from_slice(&54u32.to_le_bytes());
                    bytes.extend_from_slice(&40u32.to_le_bytes());
                    bytes.extend_from_slice(&(ow as i32).to_le_bytes());
                    bytes.extend_from_slice(&(oh as i32).to_le_bytes());
                    bytes.extend_from_slice(&1u16.to_le_bytes());
                    bytes.extend_from_slice(&24u16.to_le_bytes());
                    bytes.extend_from_slice(&0u32.to_le_bytes());
                    bytes.extend_from_slice(&(row * oh).to_le_bytes());
                    bytes.extend_from_slice(&2835i32.to_le_bytes());
                    bytes.extend_from_slice(&2835i32.to_le_bytes());
                    bytes.extend_from_slice(&0u32.to_le_bytes());
                    bytes.extend_from_slice(&0u32.to_le_bytes());
                    for y in (0..oh).rev() {
                        let mut line = Vec::with_capacity(row as usize);
                        for x in 0..ow {
                            let t = (x + y) as f32 / (ow + oh) as f32;
                            let c = |p: u8, q: u8| (p as f32 * (1.0 - t) + q as f32 * t) as u8;
                            line.extend_from_slice(&[c(b.2, a.2), c(b.1, a.1), c(b.0, a.0)]);
                        }
                        line.resize(row as usize, 0);
                        bytes.extend_from_slice(&line);
                    }
                    let (pixels, _, _) = smooth_platform::quicklook::decode_image_bytes(&bytes, 192).expect("preview BMP decodes through WIC");
                    pixels
                };
                self.preload_thumbnail(&folder.join("screenshot.png"), pixels(192, 144, (0x2f, 0x7c, 0xf6), (0x9f, 0xbf, 0xff)));
                self.preload_thumbnail(&folder.join("cover-light.jpg"), pixels(192, 144, (0xf2, 0xc4, 0x8a), (0x6a, 0xb7, 0xb0)));
                self.preload_thumbnail(&folder.join("অনেক_লম্বা_বাংলা_স্ক্রিনশট_ফাইলের_নাম_২০২৬_আরও_অনেক_লম্বা_নাম_পরীক্ষা.png"), pixels(192, 144, (0xe8, 0x7a, 0x90), (0x9b, 0x8d, 0xff)));
                let selected = self.browser.visible_indices().iter().position(|&i| self.browser.entries().get(i).is_some_and(|e| e.name == "cover-light.jpg")).unwrap_or(0);
                self.browser.click(selected, false, false);
                self.focus_visible = true;
            }
            WorkspacePreview::Archive => {
                self.settings = None;
                self.transfer = TransferUi::default();
                self.palette = None;
                self.properties = None;
                self.confirm_delete = None;
                self.editor = None;
                self.menu = None;
                self.quicklook = None;
                let archive = PathBuf::from(r"C:\Users\Ada\Downloads\project-assets.zip");
                let prefix = vec!["design".to_string()];
                let mut compressed = HashMap::new();
                let mut entries = Vec::new();
                let mut add = |name: &str, folder: bool, size: Option<u64>, csize: u64, modified: i64| {
                    let path = PathBuf::from(format!("archive://{}/design/{}", archive.display(), name));
                    if !folder {
                        compressed.insert(path.clone(), csize);
                    }
                    entries.push(Entry { name: name.into(), path, folder, hidden: false, size, modified: Some(modified) });
                };
                add("exports", true, None, 0, 1_767_398_400);
                add("brand-guidelines.pdf", false, Some(4_812_800), 1_482_000, 1_767_398_400);
                add("launch-cover.fig", false, Some(1_248_512), 384_000, 1_767_398_400);
                add("palette-tokens.json", false, Some(18_432), 4_096, 1_767_225_600);
                self.browser.set_query("");
                self.browser.set_entries(entries);
                self.browser.clear_selection();
                self.archive = Some(ArchiveView { archive, prefix, loading: false, error: None, request_id: None, compressed });
            }
            WorkspacePreview::ConflictSheet => {
                self.transfer = crate::transfer_ui::preview_ui_conflict();
                self.palette = None;
                self.properties = None;
                self.confirm_delete = None;
                self.editor = None;
                self.menu = None;
            }
        }
    }

    pub fn transfer_begin(&mut self, kind: crate::transfer_ui::TransferKind, from: String, to: String, now_ms: u64) {
        self.transfer.begin(kind, from, to, now_ms);
        self.menu = None;
        self.properties = None;
        self.confirm_delete = None;
        self.palette = None;
        self.swallow_char = false;
    }

    pub fn transfer_progress(&mut self, progress: &smooth_platform::fastcopy::TransferProgress, now_ms: u64) {
        self.transfer.now_ms = now_ms;
        if let Some(card) = self.transfer.card_mut() {
            card.observe(progress, now_ms);
        }
    }

    pub fn transfer_clear(&mut self) {
        self.transfer.card = None;
        self.transfer.sheet = None;
    }

    pub fn transfer_finish_ok(&mut self, receipt: &smooth_platform::fastcopy::TransferReceipt, now_ms: u64) {
        self.transfer.close_conflict();
        self.transfer.now_ms = now_ms;
        if let Some(card) = self.transfer.card.as_mut() {
            card.finish_ok(receipt, now_ms);
        }
    }

    pub fn transfer_finish_err(&mut self, error: &str, now_ms: u64) {
        self.transfer.close_conflict();
        self.transfer.now_ms = now_ms;
        if let Some(card) = self.transfer.card.as_mut() {
            card.finish_err(error, now_ms);
        }
    }

    pub fn transfer_open_conflict(&mut self, conflict: smooth_platform::fastcopy::Conflict, src_modified: Option<i64>, dst_modified: Option<i64>, now_ms: u64) {
        self.transfer.now_ms = now_ms;
        self.transfer.open_conflict(conflict, src_modified, dst_modified);
        self.menu = None;
        self.properties = None;
        self.confirm_delete = None;
        self.palette = None;
        self.swallow_char = false;
    }

    pub fn transfer_close_conflict(&mut self) {
        self.transfer.close_conflict();
    }

    fn tick_toast(&mut self, now_ms: u64) -> bool {
        if let Some(toast) = &self.toast {
            if now_ms.saturating_sub(toast.start_ms) >= TOAST_MS {
                self.toast = None;
                return true;
            }
        }
        false
    }

    pub fn transfer_tick(&mut self, now_ms: u64) -> bool {
        let card = self.transfer.tick(now_ms);
        let toast = self.tick_toast(now_ms);
        card || toast
    }

    pub fn show_toast(&mut self, text: String, now_ms: u64) {
        self.toast = Some(Toast { text, start_ms: now_ms });
    }

    pub fn transfer_timer_needed(&self) -> bool {
        self.toast.is_some()
            || self
                .transfer
                .card
                .as_ref()
                .is_some_and(|c| matches!(c.phase, crate::transfer_ui::TransferPhase::Scanning | crate::transfer_ui::TransferPhase::Completed | crate::transfer_ui::TransferPhase::Cancelled))
    }

    fn conflict_outcome(&mut self, outcome: ConflictOutcome, swallow_char: bool) -> Outcome {
        match outcome {
            ConflictOutcome::None => Outcome::None,
            ConflictOutcome::Changed => Outcome::Changed,
            ConflictOutcome::Decide(decision) => {
                self.transfer.close_conflict();
                if swallow_char {
                    self.swallow_char = true;
                }
                Outcome::ConflictsResolve(decision)
            }
        }
    }

    pub fn session(&self) -> u64 {
        self.session
    }

    pub fn accepts(&self, window: u64) -> bool {
        self.session == window
    }

    pub fn folder(&self) -> &Path {
        self.browser.folder()
    }

    #[cfg(test)]
    pub fn browser(&self) -> &Browser {
        &self.browser
    }

    #[cfg(test)]
    pub fn loading(&self) -> bool {
        self.loading
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn active_request_folder(&self) -> Option<&Path> {
        self.requested.as_ref().map(|r| r.folder.as_path())
    }

    /// Bounded UIA rows: only currently visible entries, with their painted client rectangles.
    pub fn uia_rows(&self, w: f32, h: f32) -> (Rect, Vec<UiaRow>) {
        let sidebar = Self::sidebar_width(w);
        let rows_y = self.rows_top();
        let list = rect(sidebar, rows_y, (w - sidebar).max(0.0), (h - STATUS - rows_y).max(0.0));
        if self.grid_shown() {
            let area = self.grid_area(w, h);
            let list = rect(area.x, area.y, area.w, area.h);
            let entries = self.browser.entries();
            let visible = self.browser.visible_indices();
            let layout = self.grid_layout(w, h, visible.len());
            let mut rows = Vec::new();
            for pos in layout.visible_range() {
                let Some(&index) = visible.get(pos) else { continue };
                let entry = &entries[index];
                rows.push(UiaRow {
                    name: entry.name.clone(),
                    path: entry.path.clone(),
                    selected: self.browser.is_selected(index),
                    focused: self.browser.cursor() == Some(entry.path.as_path()),
                    rect: layout.tile(pos),
                });
            }
            return (list, rows);
        }
        if self.is_deep_results_view() {
            let mut rows = Vec::new();
            let cap = self.active_rows_for(h);
            for (line, pos) in self.deep_range(cap).enumerate() {
                let Some(hit) = self.deep_results.get(pos) else { continue };
                let y = rows_y + line as f32 * DEEP_ROW_H;
                let selected = self.deep_selected == Some(pos);
                rows.push(UiaRow { name: hit.name.clone(), path: hit.path.clone(), selected, focused: selected, rect: rect(sidebar + 6.0, y, (w - sidebar - 12.0).max(0.0), DEEP_ROW_H) });
            }
            return (list, rows);
        }
        let entries = self.browser.entries();
        let visible = self.browser.visible_indices();
        let mut rows = Vec::new();
        for (line, pos) in self.view_range(self.active_rows_for(h)).enumerate() {
            let Some(&index) = visible.get(pos) else { continue };
            let entry = &entries[index];
            let y = rows_y + line as f32 * ROW_H;
            rows.push(UiaRow {
                name: entry.name.clone(),
                path: entry.path.clone(),
                selected: self.browser.is_selected(index),
                focused: self.browser.cursor() == Some(entry.path.as_path()),
                rect: rect(sidebar + 6.0, y, (w - sidebar - 12.0).max(0.0), ROW_H),
            });
        }
        (list, rows)
    }

    pub fn uia_select(&mut self, path: &Path, mode: smooth_core::files::browse::SelectionMode) -> Outcome {
        if self.transfer.sheet.is_some() || self.settings.is_some() || self.quicklook.is_some() {
            return Outcome::None;
        }
        if self.browser.select_path(path, mode) {
            self.focus_visible = true;
            Outcome::Changed
        } else {
            Outcome::None
        }
    }

    pub fn uia_focus(&mut self, path: &Path) -> Outcome {
        if self.transfer.sheet.is_some() || self.settings.is_some() || self.quicklook.is_some() {
            return Outcome::None;
        }
        if self.browser.focus_path(path) {
            self.focus_visible = true;
            Outcome::Changed
        } else {
            Outcome::None
        }
    }

    pub fn uia_invoke(&mut self, path: &Path) -> Outcome {
        if let Some(text) = path.to_str() {
            if text.starts_with("bar/") {
                return self.uia_bar_invoke(text);
            }
        }
        if self.transfer.sheet.is_some() || self.settings.is_some() {
            return Outcome::None;
        }
        if self.quicklook.is_some() {
            if path == Path::new("quicklook/close") {
                return self.close_quicklook();
            }
            if path == Path::new("quicklook/open") {
                if let Some(target) = self.quicklook.as_ref().map(|ql| ql.path.clone()) {
                    return self.open_quicklook_target(target);
                }
            }
            return Outcome::None;
        }
        let Some(position) = self.browser.visible_indices().iter().position(|&i| self.browser.entries()[i].path.as_path() == path) else {
            return Outcome::None;
        };
        self.browser.click(position, false, false);
        self.focus_visible = true;
        self.activate_at(position)
    }

    /// Start a listing request without changing what is currently displayed.
    #[cfg(test)]
    pub fn begin_listing(&mut self, folder: PathBuf) -> u64 {
        self.begin_listing_with_reveal(folder, None)
    }

    fn begin_listing_with_reveal(&mut self, folder: PathBuf, reveal: Option<PathBuf>) -> u64 {
        let id = self.tracker.begin();
        self.requested = Some(Request { id, folder, reveal });
        self.loading = true;
        self.error = None;
        id
    }

    /// Show a folder, optionally revealing an item. The requested folder becomes the displayed folder through
    /// `apply_listing`; old rows are cleared now because a new folder is being entered.
    pub fn archive_view(&self) -> Option<&ArchiveView> {
        self.archive.as_ref()
    }

    fn begin_archive_request(&mut self, prefix: Vec<String>) -> Outcome {
        let Some(archive) = self.archive.as_ref().map(|a| a.archive.clone()) else {
            return Outcome::None;
        };
        self.archive_seq = self.archive_seq.wrapping_add(1).max(1);
        let id = self.archive_seq;
        if let Some(a) = self.archive.as_mut() {
            a.prefix = prefix.clone();
            a.loading = true;
            a.error = None;
            a.request_id = Some(id);
        }
        self.loading = true;
        self.error = None;
        self.browser.set_query("");
        self.browser.set_entries(Vec::new());
        self.browser.clear_selection();
        self.scroll_top = 0;
        self.filter_focus = false;
        Outcome::ArchiveLoad { id, archive, prefix }
    }

    pub fn begin_archive(&mut self, path: PathBuf) -> Option<(u64, PathBuf, Vec<String>)> {
        if !smooth_core::archive::is_browseable_zip(&path) {
            return None;
        }
        let _ = self.close_quicklook();
        self.menu = None;
        self.palette = None;
        self.properties = None;
        self.editor = None;
        self.confirm_delete = None;
        self.location_focus = false;
        self.location_text.clear();
        self.archive_seq = self.archive_seq.wrapping_add(1).max(1);
        let id = self.archive_seq;
        self.archive = Some(ArchiveView { archive: path.clone(), prefix: Vec::new(), loading: true, error: None, request_id: Some(id), compressed: HashMap::new() });
        self.loading = true;
        self.error = None;
        self.browser.set_query("");
        self.browser.set_entries(Vec::new());
        self.browser.clear_selection();
        self.scroll_top = 0;
        self.filter_focus = false;
        self.reset_search_state();
        Some((id, path, Vec::new()))
    }

    pub fn refresh_archive_request(&mut self) -> Option<(u64, PathBuf, Vec<String>)> {
        let (archive, prefix) = self.archive.as_ref().map(|a| (a.archive.clone(), a.prefix.clone()))?;
        match self.begin_archive_request(prefix.clone()) {
            Outcome::ArchiveLoad { id, archive, prefix } => Some((id, archive, prefix)),
            _ => {
                let _ = archive;
                None
            }
        }
    }

    pub fn apply_archive_listing(
        &mut self,
        window: u64,
        id: u64,
        archive: PathBuf,
        prefix: Vec<String>,
        result: std::result::Result<smooth_platform::archive::ArchiveListing, smooth_platform::archive::ArchiveError>,
    ) -> bool {
        if !self.accepts(window) {
            return false;
        }
        let current = self.archive.as_ref().is_some_and(|a| a.request_id == Some(id) && a.archive == archive && a.prefix == prefix);
        if !current {
            return false;
        }
        if let Some(a) = self.archive.as_mut() {
            a.request_id = None;
            a.loading = false;
        }
        self.loading = false;
        match result {
            Ok(listing) => {
                let mut compressed = HashMap::new();
                let entries = listing
                    .entries
                    .into_iter()
                    .map(|row| {
                        let key = PathBuf::from(format!("archive://{}/{}", archive.display(), row.virtual_path));
                        compressed.insert(key.clone(), row.compressed);
                        Entry { name: row.name, path: key, folder: row.folder, hidden: false, size: if row.folder { None } else { Some(row.size) }, modified: row.modified }
                    })
                    .collect();
                if let Some(a) = self.archive.as_mut() {
                    a.compressed = compressed;
                    a.error = None;
                }
                self.error = None;
                self.browser.set_entries(entries);
                self.browser.clear_selection();
                self.scroll_top = 0;
            }
            Err(err) => {
                let detail = err.detail();
                let message = if detail.is_empty() { tr(err.key()).to_string() } else { format!("{}: {}", tr(err.key()), detail) };
                if let Some(a) = self.archive.as_mut() {
                    a.error = Some(message.clone());
                }
                self.error = Some(message);
                self.browser.set_entries(Vec::new());
            }
        }
        true
    }

    fn archive_up(&mut self) -> Outcome {
        let Some(a) = self.archive.as_ref() else {
            return Outcome::None;
        };
        if !a.prefix.is_empty() {
            let mut prefix = a.prefix.clone();
            prefix.pop();
            return self.begin_archive_request(prefix);
        }
        let Some(a) = self.archive.take() else {
            return Outcome::None;
        };
        let parent = a.archive.parent().map(Path::to_path_buf).unwrap_or_default();
        self.loading = false;
        self.error = None;
        self.browser.set_query("");
        self.browser.set_entries(Vec::new());
        self.browser.navigate(parent.clone());
        self.workspace.set_active_path(&parent);
        self.session_dirty = true;
        self.scroll_top = 0;
        self.filter_focus = false;
        self.reset_search_state();
        Outcome::Navigate(parent)
    }

    fn crumb_view(&self) -> Vec<(String, PathBuf)> {
        if let Some(a) = self.archive.as_ref() {
            let root = a.archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| a.archive.display().to_string());
            let mut out = vec![(root, PathBuf::from("archive://root"))];
            for (i, seg) in a.prefix.iter().enumerate() {
                out.push((seg.clone(), PathBuf::from(format!("archive://{}", i + 1))));
            }
            out
        } else {
            self.browser.crumbs()
        }
    }

    fn archive_bar_buttons(&self, w: f32) -> (Rect, Rect) {
        let x = Self::sidebar_width(w) + 14.0;
        let y = self.archive_top() + 5.0;
        (rect(x, y, 164.0, 30.0), rect(x + 176.0, y, 228.0, 30.0))
    }

    pub fn show(&mut self, folder: PathBuf, select: Option<PathBuf>) -> u64 {
        let _ = self.close_quicklook();
        self.archive = None;
        self.menu = None;
        self.properties = None;
        self.palette = None;
        self.location_focus = false;
        self.location_text.clear();
        if self.workspace.active_path() != folder {
            self.workspace.set_active_path(&folder);
            self.session_dirty = true;
        }
        let changed = self.browser.folder() != folder;
        self.browser.navigate(folder.clone());
        if changed {
            self.filter_focus = false;
            self.scroll_top = 0;
            self.snap_cursor = false;
            self.reset_search_state();
        }
        if let Some(select) = &select {
            self.browser.reveal(select.clone());
        }
        self.begin_listing_with_reveal(folder, select)
    }

    fn search_bar_visible(&self) -> bool {
        if self.archive.is_some() {
            return false;
        }
        self.filter_focus || !self.browser.query().is_empty() || self.search_scope == SearchScope::Subfolders
    }

    fn is_deep_results_view(&self) -> bool {
        self.search_scope == SearchScope::Subfolders && !self.browser.query().trim().is_empty()
    }

    fn search_bar_height(&self) -> f32 {
        if self.search_bar_visible() {
            SEARCH_BAR_H
        } else {
            0.0
        }
    }

    fn bars_top(&self) -> f32 {
        HEADER + TOOLBAR + COMMAND_BAR_H
    }

    fn archive_top(&self) -> f32 {
        self.bars_top() + self.search_bar_height()
    }

    fn columns_top(&self) -> f32 {
        self.bars_top() + self.search_bar_height() + if self.archive.is_some() { ARCHIVE_BAR_H } else { 0.0 }
    }

    fn rows_top(&self) -> f32 {
        self.columns_top() + COLUMN
    }

    fn active_row_height(&self) -> f32 {
        if self.is_deep_results_view() {
            DEEP_ROW_H
        } else {
            ROW_H
        }
    }

    fn active_rows_for(&self, h: f32) -> usize {
        (((h - STATUS - self.rows_top()).max(0.0)) / self.active_row_height()).floor().max(0.0) as usize
    }

    fn deep_range(&self, rows: usize) -> Range<usize> {
        let total = self.deep_results.len();
        let max = total.saturating_sub(rows);
        let start = self.deep_scroll.min(max);
        start..(start + rows).min(total)
    }

    fn reveal_deep_selection(&mut self, rows: usize) {
        if rows == 0 {
            return;
        }
        let Some(pos) = self.deep_selected else {
            return;
        };
        if pos < self.deep_scroll {
            self.deep_scroll = pos;
        } else if pos >= self.deep_scroll + rows {
            self.deep_scroll = pos + 1 - rows;
        }
    }

    fn search_scope_rects(&self, w: f32) -> (Rect, Rect) {
        let sidebar = Self::sidebar_width(w);
        let y = self.bars_top() + 4.0;
        let seg_w = if w < 760.0 { 92.0 } else { 104.0 };
        let first = rect(sidebar + 12.0, y, seg_w, 24.0);
        let second = rect(first.x + first.w + 2.0, y, seg_w, 24.0);
        (first, second)
    }

    fn reset_search_state(&mut self) {
        self.search_scope = SearchScope::ThisFolder;
        self.search_id = self.search_id.wrapping_add(1);
        self.deep_searching = false;
        self.deep_capped = false;
        self.deep_scanned_dirs = 0;
        self.deep_results.clear();
        self.deep_selected = None;
        self.deep_scroll = 0;
    }

    fn start_or_refresh_deep_search(&mut self) -> Outcome {
        let query = self.browser.query().trim().to_owned();
        self.search_id = self.search_id.wrapping_add(1).max(1);
        self.deep_results.clear();
        self.deep_selected = None;
        self.deep_scroll = 0;
        self.deep_capped = false;
        self.deep_scanned_dirs = 0;
        if query.is_empty() {
            self.deep_searching = false;
            return Outcome::CancelDeepSearch;
        }
        self.deep_searching = true;
        Outcome::StartDeepSearch { id: self.search_id, root: self.browser.folder().to_path_buf(), query, show_hidden: self.show_hidden }
    }

    /// Receive an incremental batch of deep search results from the background worker.
    pub fn on_search_batch(&mut self, window: u64, id: u64, batch: smooth_platform::search::SearchBatch) -> bool {
        if !self.accepts(window) || id != self.search_id || self.search_scope != SearchScope::Subfolders {
            return false;
        }
        let selected_path = self.deep_selected.and_then(|i| self.deep_results.get(i)).map(|r| r.path.clone());
        self.deep_scanned_dirs = batch.scanned_dirs;
        for hit in batch.hits {
            self.deep_results.push(DeepResult {
                name: hit.name,
                path: hit.path,
                rel_dir: hit.rel_dir,
                folder: hit.folder,
                hidden: hit.hidden,
                size: hit.size,
                modified: hit.modified,
                score: hit.score,
                positions: hit.positions,
            });
        }
        self.deep_results
            .sort_unstable_by(|a, b| b.score.cmp(&a.score).then_with(|| b.folder.cmp(&a.folder)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then_with(|| a.path.cmp(&b.path)));
        if let Some(sel_path) = selected_path {
            self.deep_selected = self.deep_results.iter().position(|r| r.path == sel_path);
        }
        true
    }

    /// Mark an in-flight recursive search complete (or cancelled).
    pub fn on_search_done(&mut self, window: u64, id: u64, done: smooth_platform::search::SearchDone) -> bool {
        if !self.accepts(window) || id != self.search_id {
            return false;
        }
        self.deep_searching = false;
        self.deep_capped = done.capped;
        self.deep_scanned_dirs = done.scanned_dirs;
        true
    }

    pub fn deep_search_restart_if_active(&mut self) -> Option<Outcome> {
        if self.is_deep_results_view() {
            Some(self.start_or_refresh_deep_search())
        } else {
            None
        }
    }

    fn activate_deep_result(&mut self, index: usize) -> Outcome {
        let Some(hit) = self.deep_results.get(index).cloned() else {
            return Outcome::None;
        };
        if hit.folder {
            self.browser.set_query("");
            self.reset_search_state();
            self.browser.navigate(hit.path.clone());
            self.workspace.set_active_path(&hit.path);
            self.session_dirty = true;
            self.finish_navigation(hit.path)
        } else {
            Outcome::OpenPath(hit.path)
        }
    }

    pub fn apply_listing(&mut self, id: u64, folder: PathBuf, result: Result<Vec<Row>, ListError>) -> bool {
        if self.archive.is_some() {
            return false;
        }
        let Some(request) = self.requested.as_ref() else {
            return false;
        };
        if request.id != id || request.folder != folder {
            return false;
        }
        if !self.tracker.accept(id) {
            return false;
        }
        let reveal = self.requested.take().and_then(|r| r.reveal);
        self.loading = false;
        match result {
            Ok(rows) => {
                self.browser.navigate(folder.clone());
                if self.workspace.active_path() != folder {
                    self.workspace.set_active_path(&folder);
                    self.session_dirty = true;
                }
                self.snap_cursor = reveal.is_some();
                if let Some(reveal) = reveal {
                    self.browser.reveal(reveal);
                }
                self.browser.set_entries(rows.into_iter().map(entry_from_row).collect());
                if self.workspace.is_split() && self.split_path == folder {
                    self.split_entries = self.browser.entries().to_vec();
                }
                self.error = None;
                true
            }
            Err(ListError::Cancelled) => false,
            Err(ListError::Unreadable(_)) => {
                self.error = Some(tr("Can't open this folder").into());
                false
            }
        }
    }

    /// The right pane only: when it is visible on a different path that this history replay touched.
    pub fn split_folder_for_refresh(&self, affected: Option<&[PathBuf]>) -> Option<PathBuf> {
        if !self.workspace.is_split() || self.split_path == *self.browser.folder() {
            return None;
        }
        let hit = affected.is_none_or(|list| list.iter().any(|p| self.split_path == *p || self.split_path.starts_with(p)));
        hit.then(|| self.split_path.clone())
    }

    pub fn apply_split_listing(&mut self, folder: &Path, rows: Vec<Row>) -> bool {
        if self.workspace.is_split() && self.split_path == folder {
            self.split_entries = rows.into_iter().map(entry_from_row).collect();
            true
        } else {
            false
        }
    }

    fn body(&self) -> Body {
        if self.error.is_some() {
            Body::Error
        } else if self.loading && self.browser.entries().is_empty() {
            Body::Loading
        } else if self.browser.entries().is_empty() {
            Body::Empty
        } else if self.browser.visible_indices().is_empty() {
            Body::NoMatches
        } else {
            Body::Rows
        }
    }

    pub fn clamp_scroll(&mut self, h: f32) {
        if self.grid_shown() {
            let (vw, vh) = self.viewport.get();
            let total = self.browser.visible_indices().len();
            let layout = self.grid_layout(vw, vh, total);
            if self.snap_cursor {
                if let Some(pos) = self.browser.cursor_position() {
                    self.grid_scroll = layout.reveal_top(pos);
                }
                self.snap_cursor = false;
            } else {
                self.grid_scroll = layout.clamp_top(self.grid_scroll);
            }
            return;
        }
        let rows = Self::rows_for(h);
        if rows == 0 {
            self.scroll_top = 0;
            return;
        }
        if self.snap_cursor {
            self.reveal_cursor(rows);
            self.snap_cursor = false;
        }
        self.scroll_top = self.view_range(rows).start;
    }

    fn error_button(w: f32) -> Rect {
        let sidebar = Self::sidebar_width(w);
        rect(sidebar + 24.0, HEADER + TOOLBAR + COMMAND_BAR_H + COLUMN + 88.0, 238.0, 34.0)
    }

    fn rows_for(h: f32) -> usize {
        (((h - STATUS - (HEADER + TOOLBAR + COMMAND_BAR_H + COLUMN)).max(0.0)) / ROW_H).floor().max(0.0) as usize
    }

    fn settings_button_rect(w: f32) -> Rect {
        rect((w - 44.0).max(122.0), HEADER + 5.0, 30.0, 30.0)
    }

    fn filter_rect(w: f32) -> Rect {
        let width = if w < 760.0 { 160.0 } else { 210.0 };
        rect((w - width - 52.0).max(122.0), HEADER + 5.0, width, 30.0)
    }

    fn filter_clear_rect(w: f32) -> Rect {
        let filter = Self::filter_rect(w);
        rect(filter.x + filter.w - 30.0, filter.y + 4.0, 24.0, 24.0)
    }

    fn clear_filter(&mut self) -> Outcome {
        let was_deep = self.deep_searching || self.search_scope == SearchScope::Subfolders;
        self.browser.set_query("");
        self.reset_search_state();
        self.scroll_top = 0;
        self.filter_focus = true;
        self.focus_visible = true;
        if was_deep {
            Outcome::CancelDeepSearch
        } else {
            Outcome::Changed
        }
    }

    /// Shared paint/hit layout for breadcrumbs. Long paths collapse to root › … › current.
    fn crumb_pieces(crumbs: &[(String, PathBuf)], widths: &[f32], ellipsis_width: f32, start: f32, end: f32) -> Vec<CrumbPiece> {
        let available = (end - start).max(0.0);
        if crumbs.is_empty() || available <= 0.0 {
            return Vec::new();
        }
        let width = |index: usize| widths.get(index).copied().unwrap_or(0.0).max(0.0);
        let total: f32 = (0..crumbs.len()).map(width).sum::<f32>() + CRUMB_GAP * (crumbs.len().saturating_sub(1) as f32);
        if total <= available {
            let mut x = start;
            let mut pieces = Vec::with_capacity(crumbs.len());
            for index in 0..crumbs.len() {
                let last = index + 1 == crumbs.len();
                let piece_width = width(index) + if last { 0.0 } else { CRUMB_GAP };
                pieces.push(CrumbPiece { index: Some(index), x, width: piece_width, separator: !last, current: last });
                x += piece_width;
            }
            return pieces;
        }
        let last = crumbs.len() - 1;
        let last_width = width(last);
        if crumbs.len() > 2 {
            let first_width = width(0) + CRUMB_GAP;
            if first_width + ellipsis_width + last_width <= available {
                let ellipsis_x = start + first_width;
                let last_x = ellipsis_x + ellipsis_width;
                return vec![
                    CrumbPiece { index: Some(0), x: start, width: first_width, separator: true, current: false },
                    CrumbPiece { index: None, x: ellipsis_x, width: ellipsis_width, separator: true, current: false },
                    CrumbPiece { index: Some(last), x: last_x, width: last_width, separator: false, current: true },
                ];
            }
            if ellipsis_width + last_width <= available {
                return vec![
                    CrumbPiece { index: None, x: start, width: ellipsis_width, separator: true, current: false },
                    CrumbPiece { index: Some(last), x: start + ellipsis_width, width: last_width, separator: false, current: true },
                ];
            }
        }
        vec![CrumbPiece { index: Some(last), x: start, width: last_width.min(available), separator: false, current: true }]
    }

    fn sidebar_width(w: f32) -> f32 {
        if w < 760.0 {
            150.0
        } else {
            190.0
        }
    }

    /// Shared sidebar geometry for painting, hit-testing and drop zones:
    /// Quick Access -> (subtle hairline + Bookmarks when non-empty) -> (subtle hairline + Drives).
    fn sidebar_layout(&self, w: f32, h: f32) -> SidebarLayout {
        let sidebar = Self::sidebar_width(w);
        let bottom = h - STATUS;
        let mut y = HEADER + TOOLBAR + 8.0;
        let mut rows = Vec::new();
        let mut dividers = Vec::new();
        let mut bookmarks_header = None;

        for (index, place) in self.places.iter().enumerate() {
            if matches!(place.kind, PlaceKind::Drive(_)) {
                continue;
            }
            if y >= bottom {
                break;
            }
            rows.push(SidebarRow { entry: SidebarEntry::Place(index), y, row: rect(8.0, y, (sidebar - 16.0).max(0.0), ROW_H - 4.0), is_drive: false });
            y += ROW_H;
        }

        if !self.bookmarks.is_empty() {
            if !rows.is_empty() && y + 6.0 < bottom {
                dividers.push(y + 3.0);
                y += 10.0;
            }
            if y + 20.0 < bottom {
                bookmarks_header = Some(rect(16.0, y, (sidebar - 32.0).max(0.0), 20.0));
                y += 24.0;
            }
            for index in 0..self.bookmarks.len() {
                if y >= bottom {
                    break;
                }
                rows.push(SidebarRow { entry: SidebarEntry::Bookmark(index), y, row: rect(8.0, y, (sidebar - 16.0).max(0.0), ROW_H - 4.0), is_drive: false });
                y += ROW_H;
            }
        }

        let drives: Vec<usize> = self.places.iter().enumerate().filter(|(_, p)| matches!(p.kind, PlaceKind::Drive(_))).map(|(i, _)| i).collect();
        if !drives.is_empty() {
            if (!rows.is_empty() || bookmarks_header.is_some()) && y + 6.0 < bottom {
                dividers.push(y + 3.0);
                y += 10.0;
            }
            for index in drives {
                if y >= bottom {
                    break;
                }
                rows.push(SidebarRow { entry: SidebarEntry::Place(index), y, row: rect(8.0, y, (sidebar - 16.0).max(0.0), DRIVE_ROW_H - 4.0), is_drive: true });
                y += DRIVE_ROW_H;
            }
        }

        SidebarLayout { rows, dividers, bookmarks_header }
    }

    fn view_range(&self, rows: usize) -> Range<usize> {
        let total = self.browser.visible_indices().len();
        let max = total.saturating_sub(rows);
        let start = self.scroll_top.min(max);
        start..(start + rows).min(total)
    }

    fn reveal_cursor(&mut self, rows: usize) {
        if self.grid_shown() {
            let (vw, vh) = self.viewport.get();
            let total = self.browser.visible_indices().len();
            if let Some(pos) = self.browser.cursor_position() {
                self.grid_scroll = self.grid_layout(vw, vh, total).reveal_top(pos);
            }
            return;
        }
        if rows == 0 {
            return;
        }
        let Some(pos) = self.browser.cursor_position() else {
            return;
        };
        if pos < self.scroll_top {
            self.scroll_top = pos;
        } else if pos >= self.scroll_top + rows {
            self.scroll_top = pos + 1 - rows;
        }
    }

    fn activate_at(&mut self, position: usize) -> Outcome {
        if let Some(a) = self.archive.as_ref() {
            let Some(&index) = self.browser.visible_indices().get(position) else {
                return Outcome::None;
            };
            let Some(entry) = self.browser.entries().get(index).cloned() else {
                return Outcome::None;
            };
            if entry.folder {
                let mut prefix = a.prefix.clone();
                prefix.push(entry.name);
                return self.begin_archive_request(prefix);
            }
            return Outcome::Changed;
        }
        match self.browser.activate(position) {
            Activation::EnterFolder(path) => {
                self.browser.navigate(path.clone());
                self.scroll_top = 0;
                self.filter_focus = false;
                self.location_focus = false;
                self.location_text.clear();
                Outcome::Navigate(path)
            }
            Activation::OpenFile(path) => Outcome::OpenPath(path),
            Activation::None => Outcome::None,
        }
    }

    fn press_caption_button(&mut self, pointer: Pointer, shared: &Shared) -> Outcome {
        let Pointer { x, y, w, h, right, ctrl, shift } = pointer;
        if self.confirm_delete.is_some() {
            if right {
                return Outcome::None;
            }
            let m = confirm_modal_rect(w, h);
            if !m.contains(x, y) {
                self.confirm_delete = None;
                return Outcome::Changed;
            }
            let (cancel, delete) = confirm_buttons(w, h);
            if delete.contains(x, y) {
                let paths = self.confirm_delete.take().map(|c| c.paths).unwrap_or_default();
                return Outcome::Delete { paths, permanent: true };
            }
            if cancel.contains(x, y) {
                self.confirm_delete = None;
                return Outcome::Changed;
            }
            return Outcome::None;
        }
        if self.editor.is_some() {
            // A click outside the custom inline edit (including another row or column) cancels it.
            self.editor = None;
            return Outcome::Changed;
        }
        let sidebar = Self::sidebar_width(w);
        let filter = Self::filter_rect(w);
        let toolbar_y = HEADER;
        // Toolbar navigation buttons.
        if y >= toolbar_y && y < toolbar_y + TOOLBAR {
            for (index, hit) in [(0usize, 14.0f32), (1, 48.0), (2, 82.0)] {
                if x >= hit && x < hit + 30.0 {
                    if self.archive.is_some() {
                        return if matches!(index, 0 | 2) { self.archive_up() } else { Outcome::Changed };
                    }
                    let moved = match index {
                        0 => self.browser.back(),
                        1 => self.browser.forward(),
                        _ => self.browser.up(),
                    };
                    if let Some(path) = moved {
                        self.scroll_top = 0;
                        self.filter_focus = false;
                        return Outcome::Navigate(path);
                    }
                    return Outcome::Changed;
                }
            }
            // Filter field: clear button first, then focusing the field.
            if !right && Self::settings_button_rect(w).contains(x, y) {
                return Outcome::OpenSettings;
            }
            if !self.browser.query().is_empty() && Self::filter_clear_rect(w).contains(x, y) {
                return self.clear_filter();
            }
            if filter.contains(x, y) {
                self.filter_focus = true;
                self.focus_visible = true;
                return Outcome::Changed;
            }
            // Breadcrumbs use the same layout as paint, including collapsed ancestors.
            let crumbs = self.crumb_view();
            let widths: Vec<f32> = crumbs
                .iter()
                .enumerate()
                .map(|(index, (label, _))| {
                    let weight: u16 = if index + 1 == crumbs.len() { 500 } else { 400 };
                    shared.measure(label, 12.5, weight, None).0
                })
                .collect();
            let ellipsis_width = shared.measure(CRUMB_ELLIPSIS, 12.5, 400, None).0 + CRUMB_GAP;
            let end = (filter.x - 10.0).max(CRUMB_TEXT_X);
            for piece in Self::crumb_pieces(&crumbs, &widths, ellipsis_width, CRUMB_TEXT_X, end) {
                if x >= piece.x && x < piece.x + piece.width {
                    if let Some(index) = piece.index {
                        if !piece.current {
                            if self.archive.is_some() {
                                let prefix = self.archive.as_ref().map(|a| a.prefix[..index.min(a.prefix.len())].to_vec()).unwrap_or_default();
                                return self.begin_archive_request(prefix);
                            }
                            let target = crumbs[index].1.clone();
                            if target != self.browser.folder() {
                                self.browser.navigate(target.clone());
                                self.scroll_top = 0;
                                return Outcome::Navigate(target);
                            }
                        }
                    }
                    return Outcome::Changed;
                }
            }
            return Outcome::Changed;
        }
        // Search context bar (scope toggle: This folder / Subfolders).
        if self.search_bar_visible() && !right && x >= sidebar && y >= self.bars_top() && y < self.bars_top() + SEARCH_BAR_H {
            let (this_btn, sub_btn) = self.search_scope_rects(w);
            if this_btn.contains(x, y) {
                if self.search_scope != SearchScope::ThisFolder {
                    self.reset_search_state();
                    self.scroll_top = 0;
                    return Outcome::CancelDeepSearch;
                }
                return Outcome::Changed;
            }
            if sub_btn.contains(x, y) {
                if self.search_scope != SearchScope::Subfolders {
                    self.search_scope = SearchScope::Subfolders;
                    self.filter_focus = true;
                    if !self.browser.query().trim().is_empty() {
                        return self.start_or_refresh_deep_search();
                    }
                    return Outcome::Changed;
                }
                return Outcome::Changed;
            }
            return Outcome::Changed;
        }
        // Column headers.
        let col_y = self.columns_top();
        if y >= col_y && y < col_y + COLUMN && x >= sidebar && !self.is_deep_results_view() && !self.grid_shown() {
            let columns = Columns::new(w, sidebar);
            let key = if x < columns.size_x {
                Some(SortKey::Name)
            } else if x < columns.size_x + columns.size_w {
                Some(SortKey::Size)
            } else if columns.type_w > 0.0 && x < columns.type_x + columns.type_w {
                Some(SortKey::Kind)
            } else {
                Some(SortKey::Modified)
            };
            if let Some(key) = key {
                self.browser.toggle_sort(key);
                self.workspace.set_sort(self.browser.sort());
                self.session_dirty = true;
                return Outcome::Changed;
            }
        }
        if self.body() == Body::Error && Self::error_button(w).contains(x, y) {
            return Outcome::Explore { path: self.browser.folder().to_path_buf(), select: None };
        }
        // Sidebar places and bookmarks (shared layout with paint).
        if x < sidebar && y >= HEADER + TOOLBAR && y < h - STATUS {
            let layout = self.sidebar_layout(w, h);
            for item in layout.rows {
                let row_h = if item.is_drive { DRIVE_ROW_H } else { ROW_H };
                if y >= item.y && y < item.y + row_h {
                    match item.entry {
                        SidebarEntry::Place(index) => {
                            if right {
                                return Outcome::Changed;
                            }
                            if let Some(place) = self.places.get(index) {
                                let path = place.path.clone();
                                if !same_path(&path, self.browser.folder()) {
                                    self.browser.navigate(path.clone());
                                    self.workspace.set_active_path(&path);
                                    self.session_dirty = true;
                                    self.scroll_top = 0;
                                    self.filter_focus = false;
                                    return Outcome::Navigate(path);
                                }
                            }
                            return Outcome::Changed;
                        }
                        SidebarEntry::Bookmark(index) => {
                            if right {
                                self.open_bookmark_menu_at(index, x, y, w, h);
                                return Outcome::Changed;
                            }
                            if let Some(bm) = self.bookmarks.items().get(index) {
                                let path = bm.path.clone();
                                if !same_path(&path, self.browser.folder()) {
                                    self.browser.navigate(path.clone());
                                    self.workspace.set_active_path(&path);
                                    self.session_dirty = true;
                                    self.scroll_top = 0;
                                    self.filter_focus = false;
                                    return Outcome::Navigate(path);
                                }
                            }
                            return Outcome::Changed;
                        }
                    }
                }
            }
        }
        let _ = (right, ctrl, shift);
        Outcome::None
    }

    /// Pointer press. `right` is the secondary button; `ctrl`/`shift` are keyboard modifiers.
    pub fn press(&mut self, pointer: Pointer, shared: &Shared) -> Outcome {
        let Pointer { x, y, w, h, right, ctrl, shift } = pointer;
        if self.transfer.sheet.is_some() {
            let outcome = self.transfer.click_conflict(x, y, w, h);
            return self.conflict_outcome(outcome, false);
        }
        if let Some(sheet) = self.settings.as_mut() {
            if right {
                return Outcome::None;
            }
            return match sheet.click(x, y, w, h) {
                SettingsAction::Close => {
                    self.settings = None;
                    Outcome::Changed
                }
                SettingsAction::None | SettingsAction::Consumed | SettingsAction::Changed => Outcome::Changed,
                action => Outcome::SettingsChanged(action),
            };
        }
        if let Some(ql) = self.quicklook.as_mut() {
            if right {
                return Outcome::None;
            }
            return match ql.click(x, y, w, h) {
                QuickLookAction::Close => self.close_quicklook(),
                QuickLookAction::Open(path) => self.open_quicklook_target(path),
                QuickLookAction::Changed | QuickLookAction::Consumed | QuickLookAction::None | QuickLookAction::Step(_) => Outcome::Changed,
            };
        }
        if self.transfer.card.is_some() {
            if right && self.transfer.card_contains(w, h, x, y) {
                return Outcome::None;
            }
            match self.transfer.click_card(x, y, w, h, self.transfer.now_ms) {
                CardAction::None => {}
                CardAction::Consumed => return Outcome::None,
                CardAction::ChangedCollapsed(_) => return Outcome::Changed,
                CardAction::Dismiss => return Outcome::TransferDismiss,
                CardAction::Pause => return Outcome::TransferPause,
                CardAction::Resume => return Outcome::TransferResume,
                CardAction::Cancel => return Outcome::TransferCancel,
            }
        }
        if self.palette.is_some() {
            let card = Self::palette_card_rect(w, h, self.palette.as_ref().map(|p| p.matches.len()).unwrap_or(1));
            if !card.contains(x, y) {
                self.palette = None;
            }
            return Outcome::Changed;
        }
        if self.properties.is_some() {
            let modal = properties_modal_rect(w, h);
            if properties_close_rect(w, h).contains(x, y) || !modal.contains(x, y) {
                self.properties = None;
            }
            return Outcome::Changed;
        }
        if let Some(menu) = self.menu.clone() {
            if menu.layout.rect.contains(x, y) {
                if let Some(index) = menu.layout.hit(x, y) {
                    return self.activate_menu_index(index);
                }
                return Outcome::None;
            }
            self.menu = None;
            return Outcome::Changed;
        }
        if self.location_focus {
            let filter = Self::filter_rect(w);
            let end = (filter.x - 10.0).max(CRUMB_TEXT_X);
            let pill = rect(CRUMB_PILL_X, HEADER + 5.0, (end - CRUMB_PILL_X).max(0.0), 30.0);
            if pill.contains(x, y) {
                return Outcome::Changed;
            }
            self.location_focus = false;
            self.location_text.clear();
        }
        if y < HEADER && x >= TAB_START && x < (w - CAPTION_W - TAB_ZONE_CAPTION_GAP).max(TAB_START) {
            let outcome = self.press_tab_strip(x, y, w);
            if outcome != Outcome::None {
                return outcome;
            }
            return Outcome::Changed;
        }
        if !right && (HEADER + TOOLBAR..HEADER + TOOLBAR + COMMAND_BAR_H).contains(&y) {
            return self.press_command_bar(w, x, y);
        }
        if !right && y >= h - STATUS {
            return self.press_status_bar(w, h, x, y);
        }
        let sidebar = Self::sidebar_width(w);
        let rows_y = self.rows_top();
        if self.archive.is_some() && rect(sidebar, self.archive_top(), (w - sidebar).max(0.0), ARCHIVE_BAR_H).contains(x, y) {
            if right {
                return Outcome::Changed;
            }
            let (here, folder) = self.archive_bar_buttons(w);
            let archive = self.archive.as_ref().map(|a| a.archive.clone()).unwrap_or_default();
            if here.contains(x, y) {
                return Outcome::ArchiveExtractHere { archives: vec![archive] };
            }
            if folder.contains(x, y) {
                return Outcome::ArchiveExtractToFolder { archives: vec![archive] };
            }
            return Outcome::Changed;
        }
        if self.archive.is_some() && right && x >= sidebar && y >= self.rows_top() {
            return Outcome::None;
        }
        if self.is_deep_results_view() {
            let rows = self.active_rows_for(h);
            if x >= sidebar && y >= rows_y && y < h - STATUS && rows > 0 {
                if let Some(pos) = self.deep_row_position(x, y, w, h, rows) {
                    self.deep_selected = Some(pos);
                    self.filter_focus = false;
                    self.focus_visible = true;
                    if right {
                        self.open_search_menu_at(pos, x, y, w, h);
                    }
                    return Outcome::Changed;
                }
            }
        } else if self.grid_shown() {
            let count = self.browser.visible_indices().len();
            let layout = self.grid_layout(w, h, count);
            if let Some(pos) = layout.position_at(x, y) {
                if right {
                    if self.entry_at_position(pos).is_some() {
                        self.item_menu_from_row(pos, x, y, w, h);
                        return Outcome::Changed;
                    }
                } else if self.body() == Body::Rows {
                    self.browser.click(pos, ctrl, shift);
                    self.filter_focus = false;
                    self.focus_visible = true;
                    return Outcome::Changed;
                }
            }
            if right && self.body() != Body::Error && x >= sidebar && y >= self.columns_top() && y < h - STATUS {
                self.open_menu_at(MenuKind::Canvas, x, y, w, h);
                return Outcome::Changed;
            }
        } else {
            let rows = self.active_rows_for(h);
            if x >= sidebar && y >= rows_y && y < h - STATUS && rows > 0 {
                if let Some(pos) = self.row_position(x, y, w, h, rows) {
                    if right {
                        if self.entry_at_position(pos).is_some() {
                            self.item_menu_from_row(pos, x, y, w, h);
                            return Outcome::Changed;
                        }
                    } else if self.body() == Body::Rows {
                        self.browser.click(pos, ctrl, shift);
                        self.filter_focus = false;
                        self.focus_visible = true;
                        return Outcome::Changed;
                    }
                }
                if right && self.body() != Body::Error {
                    self.open_menu_at(MenuKind::Canvas, x, y, w, h);
                    return Outcome::Changed;
                }
            }
        }
        let outcome = self.press_caption_button(pointer, shared);
        if outcome == Outcome::None {
            if self.filter_focus && !Self::filter_rect(w).contains(x, y) {
                self.filter_focus = false;
                return Outcome::Changed;
            }
            return Outcome::Changed;
        }
        outcome
    }

    pub fn double_click(&mut self, x: f32, y: f32, w: f32, h: f32) -> Outcome {
        if self.transfer.sheet.is_some() || self.settings.is_some() || self.quicklook.is_some() || self.transfer.card_contains(w, h, x, y) {
            return Outcome::None;
        }
        if self.properties.is_some() || self.menu.is_some() || self.editor.is_some() || self.confirm_delete.is_some() {
            return Outcome::None;
        }
        let sidebar = Self::sidebar_width(w);
        let rows_y = self.rows_top();
        if self.is_deep_results_view() {
            let rows = self.active_rows_for(h);
            if x >= sidebar && y >= rows_y && y < h - STATUS {
                if let Some(pos) = self.deep_row_position(x, y, w, h, rows) {
                    self.deep_selected = Some(pos);
                    self.focus_visible = true;
                    return self.activate_deep_result(pos);
                }
            }
            return Outcome::None;
        }
        if self.grid_shown() {
            if self.body() != Body::Rows {
                return Outcome::None;
            }
            let count = self.browser.visible_indices().len();
            if let Some(pos) = self.grid_layout(w, h, count).position_at(x, y) {
                self.browser.click(pos, false, false);
                self.focus_visible = true;
                self.grid_scroll = self.grid_layout(w, h, count).reveal_top(pos);
                return self.activate_at(pos);
            }
            return Outcome::None;
        }
        if self.body() != Body::Rows {
            return Outcome::None;
        }
        let rows = self.active_rows_for(h);
        if x >= sidebar && y >= rows_y && y < h - STATUS {
            if let Some(pos) = self.row_position(x, y, w, h, rows) {
                self.browser.click(pos, false, false);
                self.focus_visible = true;
                return self.activate_at(pos);
            }
        }
        Outcome::None
    }

    fn entry_at_position(&self, position: usize) -> Option<Entry> {
        let &index = self.browser.visible_indices().get(position)?;
        self.browser.entries().get(index).cloned()
    }

    fn row_position(&self, x: f32, y: f32, w: f32, h: f32, rows: usize) -> Option<usize> {
        if self.grid_shown() {
            let count = self.browser.visible_indices().len();
            return self.grid_layout(w, h, count).position_at(x, y);
        }
        let sidebar = Self::sidebar_width(w);
        if x < sidebar || rows == 0 {
            return None;
        }
        let rows_y = self.rows_top();
        if y < rows_y || y >= h - STATUS {
            return None;
        }
        let line = ((y - rows_y) / ROW_H).floor() as usize;
        let range = self.view_range(rows);
        let pos = range.start + line;
        (pos < range.end).then_some(pos)
    }

    fn deep_row_position(&self, x: f32, y: f32, w: f32, h: f32, rows: usize) -> Option<usize> {
        let sidebar = Self::sidebar_width(w);
        if x < sidebar || rows == 0 {
            return None;
        }
        let rows_y = self.rows_top();
        if y < rows_y || y >= h - STATUS {
            return None;
        }
        let line = ((y - rows_y) / DEEP_ROW_H).floor() as usize;
        let range = self.deep_range(rows);
        let pos = range.start + line;
        (pos < range.end).then_some(pos)
    }

    /// Right-click rule: an already-selected row keeps the whole selection; a different row becomes
    /// the only selected row before the anchored menu opens.
    fn item_menu_from_row(&mut self, pos: usize, x: f32, y: f32, w: f32, h: f32) {
        let is_selected = self.browser.visible_indices().get(pos).is_some_and(|&index| self.browser.is_selected(index));
        if !is_selected {
            self.browser.click(pos, false, false);
        }
        self.open_menu_at(MenuKind::Item, x, y, w, h);
    }

    fn selected_single_folder(&self) -> Option<PathBuf> {
        let paths = self.selected_paths();
        if paths.len() != 1 {
            return None;
        }
        let target = &paths[0];
        self.browser.entries().iter().find(|e| e.folder && e.path == *target).map(|e| e.path.clone())
    }

    fn menu_context(&self, kind: MenuKind, bookmark_index: Option<usize>) -> MenuContext {
        let selected_paths = self.selected_paths();
        let selected = selected_paths.len();
        let all_archives = selected > 0 && selected_paths.iter().all(|p| smooth_core::archive::archive_kind(p).is_some_and(|k| k.extractable()));
        let archive_stem = if selected == 1 && all_archives { selected_paths[0].file_name().map(|n| smooth_core::archive::archive_stem(&n.to_string_lossy())) } else { None };
        let single_folder_path = if kind == MenuKind::Item { self.selected_single_folder() } else { None };
        let bookmarked = match kind {
            MenuKind::Item => single_folder_path.as_deref().is_some_and(|p| self.bookmarks.contains(p)),
            MenuKind::Canvas => self.bookmarks.contains(self.browser.folder()),
            MenuKind::Bookmark | MenuKind::SearchResult => false,
        };
        let (can_move_up, can_move_down) = match (kind, bookmark_index) {
            (MenuKind::Bookmark, Some(idx)) => (idx > 0 && idx < self.bookmarks.len(), idx + 1 < self.bookmarks.len()),
            _ => (false, false),
        };
        MenuContext {
            selected,
            clipboard_has_files: self.clipboard_has_files,
            single_folder: single_folder_path.is_some(),
            bookmarked,
            can_move_up,
            can_move_down,
            all_archives,
            can_compress: selected > 0,
            archive_stem,
        }
    }

    fn open_menu_at(&mut self, kind: MenuKind, x: f32, y: f32, w: f32, h: f32) {
        let ctx = self.menu_context(kind, None);
        let entries = context_menu::entries_for(kind, ctx);
        let layout = context_menu::layout(x, y, w, h, &entries);
        let focus = context_menu::first_enabled(&entries).unwrap_or(0);
        self.menu = Some(Menu { kind, entries, layout, focus, anchor: (x, y), bookmark_index: None, search_index: None });
        self.filter_focus = false;
        self.location_focus = false;
        self.location_text.clear();
    }

    fn open_bookmark_menu_at(&mut self, index: usize, x: f32, y: f32, w: f32, h: f32) {
        if index >= self.bookmarks.len() {
            return;
        }
        let ctx = self.menu_context(MenuKind::Bookmark, Some(index));
        let entries = context_menu::entries_for(MenuKind::Bookmark, ctx);
        let layout = context_menu::layout(x, y, w, h, &entries);
        let focus = context_menu::first_enabled(&entries).unwrap_or(0);
        self.menu = Some(Menu { kind: MenuKind::Bookmark, entries, layout, focus, anchor: (x, y), bookmark_index: Some(index), search_index: None });
        self.filter_focus = false;
        self.location_focus = false;
        self.location_text.clear();
    }

    fn open_search_menu_at(&mut self, index: usize, x: f32, y: f32, w: f32, h: f32) {
        if index >= self.deep_results.len() {
            return;
        }
        let ctx = self.menu_context(MenuKind::SearchResult, None);
        let entries = context_menu::entries_for(MenuKind::SearchResult, ctx);
        let layout = context_menu::layout(x, y, w, h, &entries);
        let focus = context_menu::first_enabled(&entries).unwrap_or(0);
        self.menu = Some(Menu { kind: MenuKind::SearchResult, entries, layout, focus, anchor: (x, y), bookmark_index: None, search_index: Some(index) });
        self.filter_focus = false;
        self.location_focus = false;
        self.location_text.clear();
    }

    fn activate_menu_index(&mut self, index: usize) -> Outcome {
        let Some(menu) = self.menu.as_ref() else {
            return Outcome::None;
        };
        let Some(entry) = menu.entries.get(index) else {
            return Outcome::None;
        };
        if !entry.enabled {
            return Outcome::None;
        }
        let action = entry.action;
        let kind = menu.kind;
        let anchor = menu.anchor;
        let bookmark_index = menu.bookmark_index;
        let search_index = menu.search_index;
        self.menu = None;
        match action {
            MenuAction::MoreOptions => {
                let (paths, folder) = match kind {
                    MenuKind::Item => (self.selected_paths(), self.browser.folder().to_path_buf()),
                    MenuKind::Canvas | MenuKind::Bookmark | MenuKind::SearchResult => (Vec::new(), self.browser.folder().to_path_buf()),
                };
                return Outcome::ShellMenu { paths, folder, x: anchor.0, y: anchor.1 };
            }
            MenuAction::PinToSidebar => {
                let target = match kind {
                    MenuKind::Item => self.selected_single_folder(),
                    MenuKind::Canvas => Some(self.browser.folder().to_path_buf()),
                    MenuKind::Bookmark | MenuKind::SearchResult => None,
                };
                if let Some(path) = target {
                    if self.bookmarks.add(path, None) {
                        self.bookmarks_dirty = true;
                        return Outcome::Changed;
                    }
                }
                return Outcome::None;
            }
            MenuAction::UnpinFromSidebar => {
                let target = match kind {
                    MenuKind::Item => self.selected_single_folder(),
                    MenuKind::Canvas => Some(self.browser.folder().to_path_buf()),
                    MenuKind::Bookmark | MenuKind::SearchResult => None,
                };
                if let Some(path) = target {
                    if self.bookmarks.remove(&path) {
                        self.bookmarks_dirty = true;
                        return Outcome::Changed;
                    }
                }
                return Outcome::None;
            }
            MenuAction::SearchOpen => {
                let Some(idx) = search_index else {
                    return Outcome::None;
                };
                return self.activate_deep_result(idx);
            }
            MenuAction::SearchRevealInFolder => {
                let Some(hit) = search_index.and_then(|i| self.deep_results.get(i)).cloned() else {
                    return Outcome::None;
                };
                let folder = hit.path.parent().map(Path::to_path_buf).unwrap_or_else(|| self.browser.folder().to_path_buf());
                self.browser.set_query("");
                self.reset_search_state();
                self.filter_focus = false;
                self.scroll_top = 0;
                return Outcome::RevealInFolder { folder, item: hit.path };
            }
            MenuAction::SearchOpenNewTab => {
                let Some(hit) = search_index.and_then(|i| self.deep_results.get(i)).cloned() else {
                    return Outcome::None;
                };
                let (folder, select) = if hit.folder {
                    (hit.path.clone(), None)
                } else {
                    let parent = hit.path.parent().map(Path::to_path_buf).unwrap_or_else(|| self.browser.folder().to_path_buf());
                    (parent, Some(hit.path))
                };
                self.browser.set_query("");
                self.reset_search_state();
                self.workspace.open_tab(folder.clone());
                self.session_dirty = true;
                self.filter_focus = false;
                self.scroll_top = 0;
                return Outcome::OpenFolderNewTab { folder, select };
            }
            MenuAction::SearchCopyPath => {
                let Some(hit) = search_index.and_then(|i| self.deep_results.get(i)) else {
                    return Outcome::None;
                };
                return Outcome::CopyPath(hit.path.clone());
            }
            MenuAction::BookmarkOpen => {
                let Some(path) = bookmark_index.and_then(|i| self.bookmarks.items().get(i)).map(|b| b.path.clone()) else {
                    return Outcome::None;
                };
                if !same_path(&path, self.browser.folder()) {
                    self.browser.navigate(path.clone());
                    self.workspace.set_active_path(&path);
                    self.session_dirty = true;
                    return self.finish_navigation(path);
                }
                return Outcome::Changed;
            }
            MenuAction::BookmarkOpenNewTab => {
                let Some(path) = bookmark_index.and_then(|i| self.bookmarks.items().get(i)).map(|b| b.path.clone()) else {
                    return Outcome::None;
                };
                self.workspace.open_tab(path.clone());
                self.session_dirty = true;
                self.browser.navigate(path.clone());
                return self.finish_navigation(path);
            }
            MenuAction::BookmarkMoveUp => {
                if bookmark_index.is_some_and(|i| self.bookmarks.move_up(i)) {
                    self.bookmarks_dirty = true;
                    return Outcome::Changed;
                }
                return Outcome::None;
            }
            MenuAction::BookmarkMoveDown => {
                if bookmark_index.is_some_and(|i| self.bookmarks.move_down(i)) {
                    self.bookmarks_dirty = true;
                    return Outcome::Changed;
                }
                return Outcome::None;
            }
            MenuAction::BookmarkRemove => {
                if bookmark_index.and_then(|i| self.bookmarks.remove_at(i)).is_some() {
                    self.bookmarks_dirty = true;
                    return Outcome::Changed;
                }
                return Outcome::None;
            }
            _ => {}
        }
        match action.command() {
            Some(command) => self.dispatch_command(command),
            None => Outcome::None,
        }
    }

    fn move_menu_focus(&mut self, dir: i32) -> bool {
        let Some(menu) = self.menu.as_mut() else {
            return false;
        };
        let Some(next) = context_menu::step(&menu.entries, menu.focus, dir) else {
            return false;
        };
        if next == menu.focus {
            return false;
        }
        menu.focus = next;
        true
    }

    fn menu_focus_edge(&mut self, first_edge: bool) -> bool {
        let Some(menu) = self.menu.as_mut() else {
            return false;
        };
        let next = if first_edge { context_menu::first(&menu.entries) } else { context_menu::last(&menu.entries) };
        match next {
            Some(next) if next != menu.focus => {
                menu.focus = next;
                true
            }
            _ => false,
        }
    }

    fn keyboard_menu(&mut self) -> Outcome {
        if self.archive.is_some() {
            return Outcome::None;
        }
        let (vw, vh) = self.viewport.get();
        if self.grid_shown() {
            let count = self.browser.visible_indices().len();
            if self.body() == Body::Rows && count > 0 {
                let layout = self.grid_layout(vw, vh, count);
                if let Some(pos) = self.browser.cursor_position() {
                    if let Some(&index) = self.browser.visible_indices().get(pos) {
                        if !self.browser.is_selected(index) {
                            self.browser.click(pos, false, false);
                        }
                        let tile = layout.tile(pos);
                        if tile.y >= self.columns_top() && tile.y + tile.h <= vh - STATUS {
                            self.open_menu_at(MenuKind::Item, tile.x + tile.w * 0.5, tile.y + tile.h, vw, vh);
                            return Outcome::Changed;
                        }
                    }
                }
            }
            self.open_menu_at(MenuKind::Canvas, vw * 0.5, vh * 0.5, vw, vh);
            return Outcome::Changed;
        }
        if self.body() == Body::Rows {
            if let Some(pos) = self.browser.cursor_position() {
                if let Some(&index) = self.browser.visible_indices().get(pos) {
                    if !self.browser.is_selected(index) {
                        self.browser.click(pos, false, false);
                    }
                    let rows = Self::rows_for(vh);
                    let range = self.view_range(rows);
                    if pos >= range.start && pos < range.end {
                        let rows_y = self.rows_top();
                        let ax = Self::sidebar_width(vw) + 40.0;
                        let ay = rows_y + (pos - range.start) as f32 * ROW_H + ROW_H;
                        self.open_menu_at(MenuKind::Item, ax, ay, vw, vh);
                        return Outcome::Changed;
                    }
                }
            }
        }
        self.open_menu_at(MenuKind::Canvas, vw * 0.5, vh * 0.5, vw, vh);
        Outcome::Changed
    }

    fn open_palette(&mut self) {
        if self.palette.is_some() {
            return;
        }
        self.palette = Some(PaletteState { query: String::new(), focus: 0, matches: Vec::new() });
        self.menu = None;
        self.location_focus = false;
        self.location_text.clear();
        self.filter_focus = false;
        self.refresh_palette();
    }

    fn palette_label(&self, key: &'static str) -> &'static str {
        if key == "Pin to sidebar" && self.bookmarks.contains(self.browser.folder()) {
            tr("Remove from sidebar")
        } else {
            tr(key)
        }
    }

    fn refresh_palette(&mut self) {
        let query = self.palette.as_ref().map(|p| p.query.clone()).unwrap_or_default();
        let matches = self.registry.search(&query, |key| self.palette_label(key).into());
        if let Some(palette) = self.palette.as_mut() {
            palette.matches = matches;
            if palette.matches.is_empty() {
                palette.focus = 0;
            } else if palette.focus >= palette.matches.len() {
                palette.focus = palette.matches.len() - 1;
            }
        }
    }

    fn key_palette(&mut self, vk: u16, ctrl: bool, shift: bool, alt: bool) -> Outcome {
        if alt {
            return Outcome::None;
        }
        if vk == 0x1B {
            self.palette = None;
            return Outcome::Changed;
        }
        if vk == 0x26 || vk == 0x28 {
            let Some(palette) = self.palette.as_mut() else {
                return Outcome::None;
            };
            if palette.matches.is_empty() {
                return Outcome::None;
            }
            let next = if vk == 0x26 { palette.focus.saturating_sub(1) } else { (palette.focus + 1).min(palette.matches.len() - 1) };
            if next == palette.focus {
                return Outcome::None;
            }
            palette.focus = next;
            return Outcome::Changed;
        }
        if vk == 0x0D {
            let command = self.palette.as_ref().and_then(|p| p.matches.get(p.focus)).map(|m| m.command);
            return match command {
                Some(command) => self.execute_command(command),
                None => Outcome::None,
            };
        }
        if vk == 0x08 && !ctrl && !shift {
            let popped = self.palette.as_mut().and_then(|p| p.query.pop());
            if popped.is_some() {
                self.refresh_palette();
                return Outcome::Changed;
            }
        }
        Outcome::None
    }

    fn execute_command(&mut self, command: CommandRef) -> Outcome {
        self.palette = None;
        if matches!(command, CommandRef::Workspace(WorkspaceCommand::TogglePalette)) {
            return Outcome::Changed;
        }
        match command {
            CommandRef::File(command) => self.dispatch_command(command),
            CommandRef::Workspace(command) => self.dispatch_workspace_command(command),
        }
    }

    fn activate_workspace_tab(&mut self, index: usize) -> Outcome {
        let changed = self.workspace.activate_tab(index);
        if changed {
            self.session_dirty = true;
        }
        let path = self.workspace.active_path().to_path_buf();
        if path != self.browser.folder() {
            self.browser.navigate(path.clone());
            self.scroll_top = 0;
            self.filter_focus = false;
            return Outcome::Navigate(path);
        }
        if changed {
            Outcome::Changed
        } else {
            Outcome::None
        }
    }

    fn close_workspace_tab(&mut self, index: usize) -> Outcome {
        if self.workspace.close_tab(index).is_none() {
            return Outcome::None;
        }
        self.session_dirty = true;
        let path = self.workspace.active_path().to_path_buf();
        if path != self.browser.folder() {
            self.browser.navigate(path.clone());
            self.scroll_top = 0;
            self.filter_focus = false;
            Outcome::Navigate(path)
        } else {
            Outcome::Changed
        }
    }

    fn dispatch_workspace_command(&mut self, command: WorkspaceCommand) -> Outcome {
        match command {
            WorkspaceCommand::NewTab => {
                let path = self.browser.folder().to_path_buf();
                self.workspace.open_tab(path);
                self.session_dirty = true;
                Outcome::Changed
            }
            WorkspaceCommand::CloseTab => {
                let index = self.workspace.active_pane().active;
                self.close_workspace_tab(index)
            }
            WorkspaceCommand::NextTab | WorkspaceCommand::PrevTab => {
                let forward = matches!(command, WorkspaceCommand::NextTab);
                if self.workspace.cycle_tab(forward).is_none() {
                    return Outcome::None;
                }
                self.session_dirty = true;
                let path = self.workspace.active_path().to_path_buf();
                if path != self.browser.folder() {
                    self.browser.navigate(path.clone());
                    self.scroll_top = 0;
                    self.filter_focus = false;
                    Outcome::Navigate(path)
                } else {
                    Outcome::Changed
                }
            }
            WorkspaceCommand::ActivateTab(number) => {
                let index = number.saturating_sub(1);
                if index >= self.workspace.active_pane().tabs.len() {
                    Outcome::None
                } else {
                    self.activate_workspace_tab(index)
                }
            }
            WorkspaceCommand::ToggleSplit => {
                let was_split = self.workspace.is_split();
                let mode = self.workspace.toggle_split();
                self.session_dirty = true;
                if !was_split && mode.is_split() {
                    let path = self.browser.folder().to_path_buf();
                    self.split_path = path.clone();
                    self.split_entries = self.browser.entries().to_vec();
                    if let Some(pane) = self.workspace.pane_mut(1) {
                        pane.set_active_path(&path);
                    }
                    self.workspace.set_active_pane(0);
                }
                Outcome::Changed
            }
            WorkspaceCommand::TogglePalette => {
                if self.palette.is_some() {
                    self.palette = None;
                } else {
                    self.open_palette();
                }
                Outcome::Changed
            }
            WorkspaceCommand::Undo => Outcome::Undo,
            WorkspaceCommand::Redo => Outcome::Redo,
            WorkspaceCommand::PinTab => {
                let index = self.workspace.active_pane().active;
                if self.workspace.toggle_pin(index) {
                    self.session_dirty = true;
                    Outcome::Changed
                } else {
                    Outcome::None
                }
            }
            WorkspaceCommand::RenameTab => Outcome::None,
            WorkspaceCommand::ToggleBookmark => {
                let path = self.browser.folder().to_path_buf();
                let _ = self.bookmarks.toggle(path);
                self.bookmarks_dirty = true;
                Outcome::Changed
            }
            WorkspaceCommand::OpenSettings => Outcome::OpenSettings,
            WorkspaceCommand::ToggleHiddenFiles => Outcome::ToggleHiddenFiles,
            WorkspaceCommand::SearchSubfolders => {
                self.location_focus = false;
                self.location_text.clear();
                self.filter_focus = true;
                self.focus_visible = true;
                self.search_scope = SearchScope::Subfolders;
                if !self.browser.query().trim().is_empty() {
                    self.start_or_refresh_deep_search()
                } else {
                    Outcome::Changed
                }
            }
            WorkspaceCommand::QuickLook => {
                if self.quicklook.is_some() {
                    self.close_quicklook()
                } else {
                    self.open_quicklook_for_current()
                }
            }
        }
    }

    fn tab_width(&self, w: f32) -> f32 {
        let count = self.workspace.active_pane().tabs.len();
        if count == 0 {
            return TAB_MIN_W;
        }
        // Account for app icon (48px from left) and + button
        let available = (w - TAB_START - CAPTION_W - TAB_ZONE_CAPTION_GAP - TAB_PLUS_W - 6.0).max(0.0);
        (available / count as f32).clamp(TAB_MIN_W, TAB_MAX_W)
    }

    fn tab_boxes(&self, w: f32) -> Vec<TabBox> {
        let tabs = &self.workspace.active_pane().tabs;
        let width = self.tab_width(w);
        let y = (HEADER - TAB_H) / 2.0;
        tabs.iter()
            .enumerate()
            .map(|(index, _)| {
                // Connected tabs: no gap between tabs
                let x = TAB_START + index as f32 * width;
                TabBox { index, rect: rect(x, y, width, TAB_H), close: rect(x + width - 28.0, y + 9.0, 18.0, 18.0) }
            })
            .collect()
    }

    fn tab_plus_rect(&self, w: f32) -> Rect {
        let count = self.workspace.active_pane().tabs.len();
        let width = self.tab_width(w);
        let zone_end = (w - CAPTION_W - TAB_ZONE_CAPTION_GAP).max(TAB_START);
        let x = (TAB_START + count as f32 * width).min((zone_end - TAB_PLUS_W).max(TAB_START));
        rect(x, (HEADER - TAB_H) / 2.0, TAB_PLUS_W, TAB_H)
    }

    fn press_tab_strip(&mut self, x: f32, y: f32, w: f32) -> Outcome {
        if self.tab_plus_rect(w).contains(x, y) {
            let path = self.browser.folder().to_path_buf();
            self.workspace.open_tab(path);
            self.session_dirty = true;
            return Outcome::Changed;
        }
        for tab in self.tab_boxes(w) {
            let pinned = self.workspace.active_pane().tabs.get(tab.index).is_some_and(|t| t.pinned);
            if !pinned && tab.close.contains(x, y) {
                return self.close_workspace_tab(tab.index);
            }
            if tab.rect.contains(x, y) {
                return self.activate_workspace_tab(tab.index);
            }
        }
        Outcome::None
    }

    fn palette_card_rect(w: f32, h: f32, rows: usize) -> Rect {
        let width = 600.0_f32.min((w - 48.0).max(340.0));
        let rows = rows.clamp(1, 6) as f32;
        let height = (104.0 + rows * 46.0 + 8.0).min((h - 72.0).max(240.0));
        let x = (w - width) / 2.0;
        let y = ((h - height) / 2.0 - 24.0).max(36.0);
        rect(x, y, width, height)
    }

    /// Deterministic fixture hook for `--render --menu item|canvas`; never probes the real clipboard.
    pub fn preview_menu(&mut self, kind: MenuKind, w: f32, h: f32) {
        self.viewport.set((w, h));
        self.clipboard_has_files = true;
        if kind == MenuKind::Item && self.selected_paths().is_empty() {
            if let Some(pos) = self.browser.cursor_position() {
                self.browser.click(pos, false, false);
            }
        }
        let (ax, ay) = match kind {
            MenuKind::Item => (w * 0.46, 150.0),
            MenuKind::Canvas => (w * 0.58, 140.0),
            MenuKind::Bookmark => {
                if self.bookmarks.is_empty() {
                    self.preview_workspace(WorkspacePreview::Bookmarks, w, h);
                }
                self.open_bookmark_menu_at(0, 120.0, 310.0, w, h);
                return;
            }
            MenuKind::SearchResult => {
                if self.deep_results.is_empty() {
                    self.preview_workspace(WorkspacePreview::Search, w, h);
                }
                self.open_search_menu_at(0, w * 0.46, 190.0, w, h);
                return;
            }
        };
        self.open_menu_at(kind, ax, ay, w, h);
    }

    pub fn wheel(&mut self, delta: i32, h: f32) -> Outcome {
        if self.transfer.sheet.is_some() || self.settings.is_some() {
            return Outcome::None;
        }
        if let Some(ql) = self.quicklook.as_mut() {
            let vw = self.viewport.get().0;
            return if ql.wheel(delta, vw, h) { Outcome::Changed } else { Outcome::None };
        }
        if self.properties.is_some() || self.menu.is_some() || self.editor.is_some() || self.confirm_delete.is_some() {
            return Outcome::None;
        }
        if self.is_deep_results_view() {
            let rows = self.active_rows_for(h);
            if rows == 0 {
                return Outcome::None;
            }
            let total = self.deep_results.len();
            let max = total.saturating_sub(rows);
            let step = ((delta / 120).abs().max(1) * 3) as usize;
            if delta > 0 {
                self.deep_scroll = self.deep_scroll.saturating_sub(step);
            } else {
                self.deep_scroll = self.deep_scroll.saturating_add(step).min(max);
            }
            self.deep_scroll = self.deep_scroll.min(max);
            return Outcome::Changed;
        }
        if self.grid_shown() {
            let (vw, vh) = self.viewport.get();
            let total = self.browser.visible_indices().len();
            if total == 0 {
                return Outcome::None;
            }
            let layout = self.grid_layout(vw, vh, total);
            let step = ((delta / 120).abs().max(1) * 2) as usize;
            let next = if delta > 0 { self.grid_scroll.saturating_sub(step) } else { self.grid_scroll.saturating_add(step) };
            self.grid_scroll = layout.clamp_top(next);
            return Outcome::Changed;
        }
        let rows = self.active_rows_for(h);
        if rows == 0 {
            return Outcome::None;
        }
        let total = self.browser.visible_indices().len();
        let max = total.saturating_sub(rows);
        let step = ((delta / 120).abs().max(1) * 3) as usize;
        if delta > 0 {
            self.scroll_top = self.scroll_top.saturating_sub(step);
        } else {
            self.scroll_top = self.scroll_top.saturating_add(step).min(max);
        }
        self.scroll_top = self.scroll_top.min(max);
        Outcome::Changed
    }

    fn filtered_count_text(&self) -> String {
        let matched = self.browser.visible_indices().len();
        let total = self.browser.total_unfiltered_count();
        let total_items = plural(total as u64, "item", "items");
        tr("{} of {}").replacen("{}", &matched.to_string(), 1).replacen("{}", &total_items, 1)
    }

    fn deep_count_text(&self) -> String {
        let count_str = if self.deep_capped { format!("{}+", plural(self.deep_results.len() as u64, "item", "items")) } else { plural(self.deep_results.len() as u64, "item", "items") };
        if self.deep_searching {
            format!("{} · {}", tr("Searching subfolders…"), count_str)
        } else {
            count_str
        }
    }

    /// Selection summary shown in the status bar. Folders count as items but contribute no bytes;
    /// unknown file sizes are marked as a lower bound instead of being treated as zero.
    fn status_text(&self) -> String {
        if let Some(edit) = &self.editor {
            if let Some(error) = &edit.error {
                return error.clone();
            }
        }
        if let Some(error) = &self.op_error {
            return error.clone();
        }
        if self.is_deep_results_view() {
            return self.deep_count_text();
        }
        let mut status = if !self.browser.query().trim().is_empty() { self.filtered_count_text() } else { plural(self.browser.visible_indices().len() as u64, "item", "items") };
        let summary = self.browser.selection_summary();
        if summary.count > 0 {
            status.push_str(&format!(" · {} {}", summary.count, tr("selected")));
            if summary.files > 0 {
                let lower_bound = if summary.unknown_files > 0 { "≥" } else { "" };
                status.push_str(&format!(" · {}{}", lower_bound, human_size(summary.known_bytes)));
            }
        }
        if self.loading && !self.browser.entries().is_empty() {
            status.push_str(&format!(" · {}", tr("Loading…")));
        }
        status
    }

    /// Returns the free space string for the active drive (if on a fixed local drive).
    fn active_drive_free_space(&self) -> String {
        let folder = self.browser.folder();
        if let Some(drive_letter) = folder.to_string_lossy().chars().next() {
            if drive_letter.is_ascii_alphabetic() {
                if let Some(ds) = self.drive_space.get(&drive_letter.to_ascii_uppercase()) {
                    let free = ds.available;
                    if free >= 1_099_576_627_776 {
                        return format!("{:.1} TB free", free as f64 / 1_099_511_627_776.0);
                    } else if free >= 1_073_741_824 {
                        return format!("{:.1} GB free", free as f64 / 1_073_741_824.0);
                    } else if free >= 1_048_576 {
                        return format!("{:.1} MB free", free as f64 / 1_048_576.0);
                    } else {
                        return format!("{} KB free", free / 1024);
                    }
                }
            }
        }
        String::new()
    }

    fn command_enabled(&self, action: CommandAction) -> bool {
        let selected = self.browser.selected().len();
        match action {
            CommandAction::New | CommandAction::Sort | CommandAction::Split | CommandAction::QuickLook => true,
            CommandAction::Cut | CommandAction::Copy | CommandAction::Delete => selected > 0,
            CommandAction::Paste => self.clipboard_has_files,
            CommandAction::Rename => selected == 1,
        }
    }

    fn command_bar_hits(&self, w: f32) -> Vec<CommandBarHit> {
        let sidebar = Self::sidebar_width(w);
        let start = sidebar + 12.0;
        let available = (w - start - 12.0).max(0.0);
        let labels: Vec<String> = CommandAction::ALL.iter().map(|a| tr(a.label()).to_string()).collect();
        let label_width = |s: &str| s.chars().count() as f32 * 6.0;
        let full: f32 = CommandAction::ALL.iter().zip(labels.iter()).map(|(_, l)| 44.0 + label_width(l)).sum::<f32>() + 4.0 * 8.0 + 9.0 * 4.0;
        let compact = full > available;
        let mut x = start;
        let mut out = Vec::with_capacity(CommandAction::ALL.len());
        let y = HEADER + TOOLBAR + 4.0;
        let h = COMMAND_BAR_H - 8.0;
        for (i, action) in CommandAction::ALL.iter().enumerate() {
            if matches!(i, 1 | 4 | 6 | 7) {
                x += 8.0;
            }
            let bw = if compact { 32.0 } else { 44.0 + label_width(&labels[i]) };
            out.push(CommandBarHit { action: *action, rect: rect(x, y, bw, h), enabled: self.command_enabled(*action), compact });
            x += bw + 4.0;
        }
        out
    }

    fn press_command_bar(&mut self, w: f32, x: f32, y: f32) -> Outcome {
        if let Some(hit) = self.command_bar_hits(w).into_iter().find(|h| h.rect.contains(x, y)) {
            if hit.enabled {
                return self.dispatch_command_action(hit.action);
            }
        }
        Outcome::None
    }

    fn press_status_bar(&mut self, w: f32, h: f32, x: f32, y: f32) -> Outcome {
        let controls = self.status_controls(w, h);
        let action = if controls.details.contains(x, y) {
            Some(StatusAction::Details)
        } else if controls.grid.contains(x, y) {
            Some(StatusAction::Grid)
        } else if controls.split.contains(x, y) {
            Some(StatusAction::Split)
        } else if controls.quicklook.contains(x, y) {
            Some(StatusAction::QuickLook)
        } else {
            None
        };
        if let Some(action) = action {
            return self.dispatch_status_action(action);
        }
        Outcome::None
    }

    fn status_controls(&self, w: f32, h: f32) -> StatusControls {
        let sy = (h - STATUS).max(0.0);
        let seg_h = STATUS - 8.0;
        let seg_y = sy + 4.0;
        let gap = 8.0;
        let right = w - 12.0;
        let label_w = |s: &str| s.chars().count() as f32 * 8.0;
        let ql_w = label_w(tr("Quick Look")) + 24.0;
        let quicklook = rect((right - ql_w).max(0.0), seg_y, ql_w, seg_h);
        let split_w = label_w(tr("Split")) + 24.0;
        let split = rect((quicklook.x - gap - split_w).max(0.0), seg_y, split_w, seg_h);
        let details_w = label_w(tr("Details")) + 16.0;
        let grid_w = label_w(tr("Grid")) + 16.0;
        let view_w = details_w + grid_w + 14.0;
        let view = rect((split.x - gap - view_w).max(0.0), seg_y, view_w, seg_h);
        let details = rect(view.x + 4.0, seg_y, details_w, seg_h);
        let grid = rect(details.x + details_w + 6.0, seg_y, grid_w, seg_h);
        StatusControls { details, grid, view, split, quicklook }
    }

    pub fn set_view_mode(&mut self, mode: ViewMode) -> Outcome {
        if self.view_mode == mode {
            Outcome::None
        } else {
            if self.view_mode == ViewMode::Grid {
                self.clear_thumbnails();
            }
            self.view_mode = mode;
            self.scroll_top = 0;
            self.grid_scroll = 0;
            Outcome::Changed
        }
    }

    #[allow(dead_code)]
    pub fn view_mode(&self) -> ViewMode {
        self.view_mode
    }

    pub fn grid_active(&self) -> bool {
        self.grid_shown()
    }

    /// True only where Grid owns the whole content pane. Archive listings, deep search and split
    /// panes keep their dedicated presentation.
    fn grid_shown(&self) -> bool {
        self.view_mode == ViewMode::Grid && self.archive.is_none() && !self.is_deep_results_view() && !self.workspace.is_split()
    }

    fn grid_area(&self, w: f32, h: f32) -> Rect {
        let sidebar = Self::sidebar_width(w);
        let top = self.columns_top();
        rect(sidebar, top, (w - sidebar).max(0.0), (h - STATUS - top).max(0.0))
    }

    fn grid_layout(&self, w: f32, h: f32, count: usize) -> crate::grid::GridLayout {
        crate::grid::GridLayout::new(self.grid_area(w, h), count, self.grid_scroll)
    }

    pub fn clear_thumbnails(&mut self) {
        self.thumb_generation = self.thumb_generation.wrapping_add(1).max(1);
        self.thumb_pending.borrow_mut().clear();
        self.thumb_failed.borrow_mut().clear();
        self.thumbs.borrow_mut().clear();
    }

    pub fn note_thumbnail_folder(&mut self, folder: &Path) -> bool {
        if self.thumb_folder != folder {
            self.thumb_folder = folder.to_path_buf();
            self.grid_scroll = 0;
            self.clear_thumbnails();
            return true;
        }
        false
    }

    pub fn thumb_generation(&self) -> u64 {
        self.thumb_generation
    }

    /// Visible image tiles that still need a decode. Deduplicated by the pending set; failures are
    /// negatively cached until the folder changes so unsupported codecs cannot spin the UI.
    pub fn thumbnail_requests(&mut self, w: f32, h: f32) -> (u64, Vec<PathBuf>) {
        if !self.grid_shown() || self.body() != Body::Rows || self.loading || self.error.is_some() {
            return (self.thumb_generation, Vec::new());
        }
        let visible = self.browser.visible_indices();
        let layout = self.grid_layout(w, h, visible.len());
        let mut out = Vec::new();
        let mut pending = self.thumb_pending.borrow_mut();
        let failed = self.thumb_failed.borrow();
        let cache = self.thumbs.borrow();
        let mut image_slots = 0usize;
        for pos in layout.visible_range() {
            if out.len() >= MAX_THUMBNAIL_BATCH {
                break;
            }
            let Some(&index) = visible.get(pos) else { continue };
            let Some(entry) = self.browser.entries().get(index) else { continue };
            if semantic::icon_kind(entry) != IconKind::Image {
                continue;
            }
            image_slots += 1;
            if image_slots > MAX_THUMBNAILS {
                break;
            }
            if cache.contains(&entry.path) || pending.contains(&entry.path) || failed.contains(&entry.path) {
                continue;
            }
            pending.insert(entry.path.clone());
            out.push(entry.path.clone());
        }
        (self.thumb_generation, out)
    }

    /// Apply a worker result on the UI thread. Stale generations, stale sessions and paths no longer
    /// present are rejected before any Bitmap is created.
    pub fn apply_thumbnail(&mut self, generation: u64, path: PathBuf, result: Result<Option<smooth_platform::image::Pixels>, String>) -> bool {
        if generation != self.thumb_generation {
            return false;
        }
        // Pending membership is generation-qualified and invalidated with the folder, so this
        // rejects duplicate/late results without scanning a huge folder per decoded tile.
        if !self.thumb_pending.borrow_mut().remove(&path) {
            return false;
        }
        match result {
            Ok(Some(pixels)) => {
                let bitmap = Bitmap::new(pixels.w, pixels.h, pixels.bgra);
                self.thumbs.borrow_mut().insert(path, bitmap);
                true
            }
            Ok(None) | Err(_) => {
                // Current-generation None means skipped/unsupported (cancellation bumps the
                // generation first). Negative-cache it so repaint cannot retry forever.
                self.thumb_failed.borrow_mut().insert(path);
                false
            }
        }
    }

    pub fn preload_thumbnail(&mut self, path: &Path, pixels: smooth_platform::image::Pixels) {
        let bitmap = Bitmap::new(pixels.w, pixels.h, pixels.bgra);
        self.thumbs.borrow_mut().insert(path.to_path_buf(), bitmap);
    }

    fn thumbnail(&self, path: &Path) -> Option<Rc<Bitmap>> {
        self.thumbs.borrow_mut().get(path)
    }

    fn dispatch_command_action(&mut self, action: CommandAction) -> Outcome {
        if !self.command_enabled(action) {
            return Outcome::None;
        }
        let file_command = match action {
            CommandAction::New => Some(FileCommand::NewFolder),
            CommandAction::Cut => Some(FileCommand::Cut),
            CommandAction::Copy => Some(FileCommand::Copy),
            CommandAction::Paste => Some(FileCommand::Paste),
            CommandAction::Rename => Some(FileCommand::Rename),
            CommandAction::Delete => Some(FileCommand::Delete),
            CommandAction::Sort | CommandAction::Split | CommandAction::QuickLook => None,
        };
        if let Some(command) = file_command {
            return self.dispatch_command(command);
        }
        match action {
            CommandAction::Sort => {
                let key = self.browser.sort().key;
                self.browser.toggle_sort(key);
                self.workspace.set_sort(self.browser.sort());
                self.session_dirty = true;
                Outcome::Changed
            }
            CommandAction::Split => self.dispatch_workspace_command(WorkspaceCommand::ToggleSplit),
            CommandAction::QuickLook => self.dispatch_workspace_command(WorkspaceCommand::QuickLook),
            _ => Outcome::None,
        }
    }

    fn dispatch_status_action(&mut self, action: StatusAction) -> Outcome {
        match action {
            StatusAction::Details => self.set_view_mode(ViewMode::Details),
            StatusAction::Grid => self.set_view_mode(ViewMode::Grid),
            StatusAction::Split => self.dispatch_workspace_command(WorkspaceCommand::ToggleSplit),
            StatusAction::QuickLook => self.dispatch_workspace_command(WorkspaceCommand::QuickLook),
        }
    }

    pub fn set_drive_space(&mut self, values: &[(char, Option<DriveSpace>)]) -> bool {
        let mut changed = false;
        for (letter, space) in values {
            let key = letter.to_ascii_uppercase();
            match space {
                Some(ds) => {
                    if self.drive_space.get(&key) != Some(ds) {
                        self.drive_space.insert(key, *ds);
                        changed = true;
                    }
                }
                None => {
                    if self.drive_space.remove(&key).is_some() {
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    pub(crate) fn uia_bar_items(&self, w: f32, h: f32) -> Vec<(String, String, Rect, bool)> {
        let mut out = Vec::new();
        for hit in self.command_bar_hits(w) {
            out.push((format!("bar/command/{}", hit.action.key()), tr(hit.action.label()).to_string(), hit.rect, hit.enabled));
        }
        let controls = self.status_controls(w, h);
        out.push(("bar/status/details".into(), tr("Details").to_string(), controls.details, true));
        out.push(("bar/status/grid".into(), tr("Grid").to_string(), controls.grid, true));
        out.push(("bar/status/split".into(), tr("Split").to_string(), controls.split, true));
        out.push(("bar/status/quicklook".into(), tr("Quick Look").to_string(), controls.quicklook, true));
        out
    }

    fn uia_bar_invoke(&mut self, path: &str) -> Outcome {
        if let Some(key) = path.strip_prefix("bar/command/") {
            if let Some(action) = CommandAction::ALL.iter().copied().find(|a| a.key() == key) {
                return self.dispatch_command_action(action);
            }
        }
        if let Some(key) = path.strip_prefix("bar/status/") {
            let action = match key {
                "details" => Some(StatusAction::Details),
                "grid" => Some(StatusAction::Grid),
                "split" => Some(StatusAction::Split),
                "quicklook" => Some(StatusAction::QuickLook),
                _ => None,
            };
            if let Some(action) = action {
                return self.dispatch_status_action(action);
            }
        }
        Outcome::None
    }

    fn start_location(&mut self) -> Outcome {
        self.filter_focus = false;
        self.location_focus = true;
        self.location_text = self.browser.folder().to_string_lossy().into_owned();
        self.location_fresh = true;
        self.focus_visible = true;
        Outcome::Changed
    }

    fn finish_navigation(&mut self, path: PathBuf) -> Outcome {
        self.archive = None;
        self.scroll_top = 0;
        self.filter_focus = false;
        self.location_focus = false;
        self.location_text.clear();
        self.menu = None;
        Outcome::Navigate(path)
    }

    /// Shared command entry point for keyboard, context menu (Phase 2) and accessibility.
    /// Commands requiring shell operations return `Deferred` without mutating selection or files.
    pub fn dispatch_command(&mut self, command: FileCommand) -> Outcome {
        if self.archive.is_some() {
            match &command {
                FileCommand::NavigateBack | FileCommand::NavigateUp => return self.archive_up(),
                FileCommand::NavigateForward => return Outcome::None,
                FileCommand::Refresh => return self.begin_archive_request(self.archive.as_ref().map(|a| a.prefix.clone()).unwrap_or_default()),
                FileCommand::Open => {
                    let paths = self.selected_paths();
                    if paths.len() == 1 {
                        if let Some(a) = self.archive.as_ref() {
                            if let Some(entry) = self.browser.entries().iter().find(|e| e.path == paths[0] && e.folder).cloned() {
                                let mut prefix = a.prefix.clone();
                                prefix.push(entry.name);
                                return self.begin_archive_request(prefix);
                            }
                        }
                    }
                    return Outcome::None;
                }
                FileCommand::ExtractHere => {
                    if let Some(a) = self.archive.as_ref() {
                        return Outcome::ArchiveExtractHere { archives: vec![a.archive.clone()] };
                    }
                    return Outcome::None;
                }
                FileCommand::ExtractToFolder => {
                    if let Some(a) = self.archive.as_ref() {
                        return Outcome::ArchiveExtractToFolder { archives: vec![a.archive.clone()] };
                    }
                    return Outcome::None;
                }
                FileCommand::CompressZip => return Outcome::None,
                FileCommand::Copy
                | FileCommand::Cut
                | FileCommand::Paste
                | FileCommand::Rename
                | FileCommand::Delete
                | FileCommand::DeletePermanently
                | FileCommand::NewFolder
                | FileCommand::CopyPath
                | FileCommand::OpenInTerminal
                | FileCommand::RevealInExplorer
                | FileCommand::OpenInExplorer
                | FileCommand::Properties => return Outcome::None,
                _ => {}
            }
        }
        match command {
            FileCommand::NavigateBack => match self.browser.back() {
                Some(path) => self.finish_navigation(path),
                None => Outcome::None,
            },
            FileCommand::NavigateForward => match self.browser.forward() {
                Some(path) => self.finish_navigation(path),
                None => Outcome::None,
            },
            FileCommand::NavigateUp => match self.browser.up() {
                Some(path) => self.finish_navigation(path),
                None => Outcome::None,
            },
            FileCommand::FocusFilter => {
                self.location_focus = false;
                self.location_text.clear();
                self.filter_focus = true;
                self.focus_visible = true;
                Outcome::Changed
            }
            FileCommand::FocusLocation => self.start_location(),
            FileCommand::SelectAll => {
                self.browser.select_all();
                self.focus_visible = true;
                self.filter_focus = false;
                Outcome::Changed
            }
            FileCommand::Refresh => {
                self.editor = None;
                self.confirm_delete = None;
                Outcome::Refresh
            }
            FileCommand::Copy => {
                let paths = self.selected_paths();
                if paths.is_empty() {
                    Outcome::None
                } else {
                    Outcome::CopyFiles(paths)
                }
            }
            FileCommand::Cut => {
                let paths = self.selected_paths();
                if paths.is_empty() {
                    Outcome::None
                } else {
                    Outcome::CutFiles(paths)
                }
            }
            FileCommand::Paste => Outcome::Paste { destination: self.browser.folder().to_path_buf() },
            FileCommand::Rename => {
                let paths = self.selected_paths();
                if paths.len() != 1 {
                    return Outcome::None;
                }
                if self.begin_rename_path(&paths[0]) {
                    Outcome::Changed
                } else {
                    Outcome::None
                }
            }
            FileCommand::NewFolder => Outcome::NewFolder { folder: self.browser.folder().to_path_buf(), base: tr("New folder").into() },
            FileCommand::Delete => {
                let paths = self.selected_paths();
                if paths.is_empty() {
                    Outcome::None
                } else {
                    Outcome::Delete { paths, permanent: false }
                }
            }
            FileCommand::DeletePermanently => {
                let paths = self.selected_paths();
                if paths.is_empty() {
                    Outcome::None
                } else {
                    self.confirm_delete = Some(DeleteConfirm { paths, delete_focus: false });
                    self.editor = None;
                    Outcome::Changed
                }
            }
            FileCommand::Open => {
                let paths = self.selected_paths();
                if paths.len() != 1 {
                    return Outcome::None;
                }
                let path = paths[0].clone();
                let is_folder = self.browser.entries().iter().find(|e| e.path == path).is_some_and(|e| e.folder);
                if is_folder {
                    if path != *self.browser.folder() {
                        self.browser.navigate(path.clone());
                        self.scroll_top = 0;
                    }
                    self.finish_navigation(path)
                } else {
                    Outcome::OpenPath(path)
                }
            }
            FileCommand::CopyPath => {
                let paths = self.selected_paths();
                match paths.len() {
                    0 => Outcome::None,
                    1 => Outcome::CopyPath(paths[0].clone()),
                    _ => Outcome::CopyPathText(paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\r\n")),
                }
            }
            FileCommand::OpenInTerminal => {
                let paths = self.selected_paths();
                let current = self.browser.folder().to_path_buf();
                let folder = if paths.len() == 1 {
                    let entry = self.browser.entries().iter().find(|e| e.path == paths[0]);
                    if entry.is_some_and(|e| e.folder) {
                        paths[0].clone()
                    } else {
                        paths[0].parent().map(Path::to_path_buf).unwrap_or(current)
                    }
                } else {
                    current
                };
                Outcome::OpenTerminal(folder)
            }
            FileCommand::RevealInExplorer => {
                let current = self.browser.folder().to_path_buf();
                let paths = self.selected_paths();
                if paths.len() == 1 {
                    let target = paths[0].clone();
                    if let Some(parent) = target.parent() {
                        Outcome::Explore { path: parent.to_path_buf(), select: Some(target) }
                    } else {
                        Outcome::Explore { path: target, select: None }
                    }
                } else {
                    Outcome::Explore { path: current, select: None }
                }
            }
            FileCommand::OpenInExplorer => Outcome::Explore { path: self.browser.folder().to_path_buf(), select: None },
            FileCommand::ExtractHere => {
                let archives: Vec<PathBuf> = self.selected_paths().into_iter().filter(|p| smooth_core::archive::archive_kind(p).is_some_and(|k| k.extractable())).collect();
                if archives.is_empty() {
                    Outcome::None
                } else {
                    Outcome::ArchiveExtractHere { archives }
                }
            }
            FileCommand::ExtractToFolder => {
                let paths = self.selected_paths();
                if paths.len() == 1 && smooth_core::archive::archive_kind(&paths[0]).is_some_and(|k| k.extractable()) {
                    Outcome::ArchiveExtractToFolder { archives: paths }
                } else {
                    Outcome::None
                }
            }
            FileCommand::CompressZip => {
                let sources = self.selected_paths();
                if sources.is_empty() {
                    Outcome::None
                } else {
                    Outcome::CompressZip { sources, destination: self.browser.folder().to_path_buf() }
                }
            }
            other => Outcome::Deferred(other),
        }
    }

    pub fn key(&mut self, vk: u16, ctrl: bool, shift: bool, alt: bool, rows: usize) -> Outcome {
        if self.transfer.sheet.is_some() {
            let outcome = self.transfer.key_conflict(vk, shift);
            return self.conflict_outcome(outcome, matches!(vk, 0x0D | 0x20));
        }
        if self.settings.is_some() {
            if ctrl && !shift && !alt && vk == 0xBC {
                self.settings = None;
                return Outcome::Changed;
            }
            let action = self.settings.as_mut().map(|s| s.key(vk, shift)).unwrap_or(SettingsAction::None);
            return match action {
                SettingsAction::Close => {
                    self.settings = None;
                    Outcome::Changed
                }
                SettingsAction::None => Outcome::None,
                SettingsAction::Consumed | SettingsAction::Changed => Outcome::Changed,
                other => Outcome::SettingsChanged(other),
            };
        }
        if self.quicklook.is_some() {
            let (vw, vh) = self.viewport.get();
            let action = self.quicklook.as_mut().map(|ql| ql.key(vk, vw, vh)).unwrap_or(QuickLookAction::None);
            return match action {
                QuickLookAction::Close => {
                    if vk == 0x20 {
                        self.swallow_char = true;
                    }
                    self.close_quicklook()
                }
                QuickLookAction::Open(path) => self.open_quicklook_target(path),
                QuickLookAction::Step(delta) => self.step_quicklook(delta, rows),
                QuickLookAction::Changed => Outcome::Changed,
                QuickLookAction::None | QuickLookAction::Consumed => Outcome::None,
            };
        }
        if self.palette.is_some() {
            return self.key_palette(vk, ctrl, shift, alt);
        }
        if self.properties.is_some() {
            if vk == 0x1B {
                self.properties = None;
                return Outcome::Changed;
            }
            return Outcome::None;
        }
        if self.menu.is_some() {
            if vk == 0x1B || (vk == 0x5D && !ctrl && !alt) || (vk == 0x79 && shift && !ctrl && !alt) {
                self.menu = None;
                return Outcome::Changed;
            }
            match vk {
                0x26 => return if self.move_menu_focus(-1) { Outcome::Changed } else { Outcome::None },
                0x28 => return if self.move_menu_focus(1) { Outcome::Changed } else { Outcome::None },
                0x24 => return if self.menu_focus_edge(true) { Outcome::Changed } else { Outcome::None },
                0x23 => return if self.menu_focus_edge(false) { Outcome::Changed } else { Outcome::None },
                0x0D | 0x20 => {
                    let Some(index) = self.menu.as_ref().map(|m| m.focus) else {
                        return Outcome::None;
                    };
                    return self.activate_menu_index(index);
                }
                _ => return Outcome::None,
            }
        }
        if let Some(confirm) = self.confirm_delete.as_mut() {
            match vk {
                0x1B => {
                    self.confirm_delete = None;
                    return Outcome::Changed;
                }
                0x09 | 0x25 | 0x27 | 0x26 | 0x28 => {
                    confirm.delete_focus = !confirm.delete_focus;
                    return Outcome::Changed;
                }
                0x0D | 0x20 => {
                    let paths = confirm.paths.clone();
                    let delete = confirm.delete_focus;
                    self.confirm_delete = None;
                    if delete {
                        return Outcome::Delete { paths, permanent: true };
                    }
                    return Outcome::Changed;
                }
                _ => return Outcome::None,
            }
        }
        if self.editor.is_some() {
            let mut commit: Option<Outcome> = None;
            if let Some(edit) = self.editor.as_mut() {
                match vk {
                    0x1B => {
                        self.editor = None;
                        return Outcome::Changed;
                    }
                    0x0D => {
                        let name = edit.name();
                        if let Err(error) = validate_name(&name) {
                            edit.error = Some(error.to_string());
                            return Outcome::Changed;
                        }
                        if name == edit.original {
                            self.editor = None;
                            return Outcome::Changed;
                        }
                        let source = edit.path.clone();
                        self.editor = None;
                        commit = Some(Outcome::Rename { source, name });
                    }
                    0x08 => {
                        edit.backspace();
                        return Outcome::Changed;
                    }
                    0x2E => {
                        edit.delete();
                        return Outcome::Changed;
                    }
                    0x25 => {
                        edit.left();
                        return Outcome::Changed;
                    }
                    0x27 => {
                        edit.right();
                        return Outcome::Changed;
                    }
                    0x24 => {
                        edit.start = 0;
                        edit.end = 0;
                        return Outcome::Changed;
                    }
                    0x23 => {
                        edit.start = edit.text.len();
                        edit.end = edit.text.len();
                        return Outcome::Changed;
                    }
                    _ if ctrl && !alt && vk == 0x41 => {
                        edit.start = 0;
                        edit.end = edit.text.len();
                        return Outcome::Changed;
                    }
                    _ if ctrl && !alt && vk == 0x43 => {
                        if let Some(text) = edit.selected() {
                            let _ = smooth_platform::clipboard::write(self.clipboard_owner, &smooth_platform::clipboard::Clip::Text(text));
                        }
                        return Outcome::Changed;
                    }
                    _ if ctrl && !alt && vk == 0x58 => {
                        if let Some(text) = edit.selected() {
                            if smooth_platform::clipboard::write(self.clipboard_owner, &smooth_platform::clipboard::Clip::Text(text)) {
                                edit.delete_selection();
                            }
                        }
                        return Outcome::Changed;
                    }
                    _ if ctrl && !alt && vk == 0x56 => {
                        if let Some(text) = smooth_platform::clipboard::read_text(self.clipboard_owner) {
                            let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                            edit.replace_selection(&clean);
                        }
                        return Outcome::Changed;
                    }
                    _ => return Outcome::None,
                }
            }
            if let Some(outcome) = commit {
                return outcome;
            }
        }
        if self.location_focus {
            if vk == 0x1B {
                self.location_focus = false;
                self.location_text.clear();
                return Outcome::Changed;
            }
            if vk == 0x0D {
                return self.commit_location();
            }
            if vk == 0x08 && !ctrl && !alt {
                if self.location_fresh {
                    self.location_text.clear();
                    self.location_fresh = false;
                } else {
                    self.location_text.pop();
                }
                return Outcome::Changed;
            }
            if ctrl && !shift && !alt && vk == 0x46 {
                self.location_focus = false;
                self.location_text.clear();
                self.filter_focus = true;
                self.focus_visible = true;
                return Outcome::Changed;
            }
            return Outcome::None;
        }
        if vk == 0x1B {
            if self.filter_focus || !self.browser.query().is_empty() || self.search_scope == SearchScope::Subfolders {
                let was_deep = self.deep_searching || self.search_scope == SearchScope::Subfolders;
                self.browser.set_query("");
                self.reset_search_state();
                self.filter_focus = false;
                self.scroll_top = 0;
                self.location_focus = false;
                self.focus_visible = true;
                return if was_deep { Outcome::CancelDeepSearch } else { Outcome::Changed };
            } else {
                self.browser.clear_selection();
            }
            self.location_focus = false;
            self.focus_visible = true;
            return Outcome::Changed;
        }
        if let Some(mode) = view_mode_shortcut(vk, ctrl, shift, alt) {
            return self.set_view_mode(mode);
        }
        if let Some(command) = WorkspaceCommand::shortcut(vk, ctrl, shift, alt) {
            if self.filter_focus && matches!(command, WorkspaceCommand::Undo | WorkspaceCommand::Redo) {
                return Outcome::None;
            }
            return self.dispatch_workspace_command(command);
        }
        if ctrl && !shift && !alt && vk == 0x4C {
            return self.start_location();
        }
        if ctrl && !shift && !alt && vk == 0x46 {
            self.location_focus = false;
            self.location_text.clear();
            self.filter_focus = true;
            self.focus_visible = true;
            return Outcome::Changed;
        }
        if self.filter_focus && vk == 0x08 {
            let mut q = self.browser.query().to_string();
            q.pop();
            self.browser.set_query(&q);
            self.scroll_top = 0;
            if self.search_scope == SearchScope::Subfolders {
                return self.start_or_refresh_deep_search();
            }
            return Outcome::Changed;
        }
        if self.filter_focus && vk == 0x0D && !self.browser.query().trim().is_empty() {
            if self.search_scope == SearchScope::ThisFolder {
                self.search_scope = SearchScope::Subfolders;
                return self.start_or_refresh_deep_search();
            }
            if !self.deep_searching && !self.deep_results.is_empty() {
                let target = self.deep_selected.unwrap_or(0);
                return self.activate_deep_result(target);
            }
            return self.start_or_refresh_deep_search();
        }
        if self.filter_focus && !matches!(vk, 0x26 | 0x28 | 0x24 | 0x23 | 0x21 | 0x22 | 0x0D | 0x09 | 0x25 | 0x27) {
            return Outcome::None;
        }
        if self.is_deep_results_view() {
            if vk == 0x5D || (vk == 0x79 && shift && !ctrl && !alt) {
                if let Some(pos) = self.deep_selected.or_else(|| (!self.deep_results.is_empty()).then_some(0)) {
                    self.deep_selected = Some(pos);
                    let (vw, vh) = self.viewport.get();
                    let range = self.deep_range(self.active_rows_for(vh));
                    let line = pos.saturating_sub(range.start);
                    let ax = Self::sidebar_width(vw) + 40.0;
                    let ay = self.rows_top() + line as f32 * DEEP_ROW_H + DEEP_ROW_H;
                    self.open_search_menu_at(pos, ax, ay, vw, vh);
                    return Outcome::Changed;
                }
                return Outcome::None;
            }
            if ctrl && shift && !alt && vk == 0x43 {
                if let Some(hit) = self.deep_selected.and_then(|i| self.deep_results.get(i)) {
                    return Outcome::CopyPath(hit.path.clone());
                }
                return Outcome::None;
            }
            let total = self.deep_results.len();
            let deep_rows = self.active_rows_for(self.viewport.get().1).max(1);
            self.focus_visible = true;
            self.filter_focus = false;
            return match vk {
                0x26 | 0x25 if total > 0 => {
                    let next = self.deep_selected.map(|i| i.saturating_sub(1)).unwrap_or(0);
                    self.deep_selected = Some(next);
                    self.reveal_deep_selection(deep_rows);
                    Outcome::Changed
                }
                0x28 | 0x27 if total > 0 => {
                    let next = self.deep_selected.map(|i| (i + 1).min(total - 1)).unwrap_or(0);
                    self.deep_selected = Some(next);
                    self.reveal_deep_selection(deep_rows);
                    Outcome::Changed
                }
                0x24 if total > 0 => {
                    self.deep_selected = Some(0);
                    self.reveal_deep_selection(deep_rows);
                    Outcome::Changed
                }
                0x23 if total > 0 => {
                    self.deep_selected = Some(total - 1);
                    self.reveal_deep_selection(deep_rows);
                    Outcome::Changed
                }
                0x21 if total > 0 => {
                    let next = self.deep_selected.unwrap_or(0).saturating_sub(deep_rows);
                    self.deep_selected = Some(next);
                    self.reveal_deep_selection(deep_rows);
                    Outcome::Changed
                }
                0x22 if total > 0 => {
                    let next = (self.deep_selected.unwrap_or(0) + deep_rows).min(total - 1);
                    self.deep_selected = Some(next);
                    self.reveal_deep_selection(deep_rows);
                    Outcome::Changed
                }
                0x0D if total > 0 => {
                    let target = self.deep_selected.unwrap_or(0);
                    self.activate_deep_result(target)
                }
                0x20 if !ctrl && !shift && !alt && total > 0 => {
                    self.swallow_char = true;
                    self.open_quicklook_for_current()
                }
                _ => Outcome::None,
            };
        }
        if vk == 0x20 && !ctrl && !shift && !alt && !self.filter_focus && self.body() == Body::Rows {
            let outcome = self.open_quicklook_for_current();
            if outcome != Outcome::None {
                self.swallow_char = true;
                return outcome;
            }
        }
        if vk == 0x5D || (vk == 0x79 && shift && !ctrl && !alt) {
            return self.keyboard_menu();
        }
        if let Some(command) = FileCommand::shortcut(vk, ctrl, shift, alt) {
            return self.dispatch_command(command);
        }
        if !alt && vk == 0x08 {
            if self.archive.is_some() {
                return self.archive_up();
            }
            if let Some(path) = self.browser.back() {
                return self.finish_navigation(path);
            }
            return Outcome::None;
        }
        self.focus_visible = true;
        self.filter_focus = false;
        if self.grid_shown() {
            let (vw, vh) = self.viewport.get();
            let total = self.browser.visible_indices().len();
            if total == 0 {
                return Outcome::None;
            }
            if matches!(vk, 0x21..=0x28) {
                let layout = self.grid_layout(vw, vh, total);
                let cur = self.browser.cursor_position();
                let target = match vk {
                    0x25 => layout.step(cur, -1, 0),
                    0x27 => layout.step(cur, 1, 0),
                    0x26 => layout.step(cur, 0, -1),
                    0x28 => layout.step(cur, 0, 1),
                    0x21 => layout.step(cur, 0, -(layout.visible_rows.max(1) as i32)),
                    0x22 => layout.step(cur, 0, layout.visible_rows.max(1) as i32),
                    0x24 => Some(0),
                    0x23 => Some(total - 1),
                    _ => None,
                };
                if let Some(pos) = target {
                    if cur == Some(pos) {
                        return Outcome::None;
                    }
                    if let Some(c) = cur {
                        self.browser.move_cursor(pos as i32 - c as i32, shift);
                    } else {
                        self.browser.click(pos, false, shift);
                    }
                    self.grid_scroll = layout.reveal_top(pos);
                    return Outcome::Changed;
                }
                return Outcome::None;
            }
        }
        match vk {
            0x26 | 0x25 => {
                self.browser.move_cursor(-1, shift);
                self.reveal_cursor(rows);
                Outcome::Changed
            }
            0x28 | 0x27 => {
                self.browser.move_cursor(1, shift);
                self.reveal_cursor(rows);
                Outcome::Changed
            }
            0x24 => {
                self.browser.jump_cursor(false, shift);
                self.reveal_cursor(rows);
                Outcome::Changed
            }
            0x23 => {
                self.browser.jump_cursor(true, shift);
                self.reveal_cursor(rows);
                Outcome::Changed
            }
            0x21 => {
                let step = rows.max(1) as i32;
                self.browser.move_cursor(-step, shift);
                self.scroll_top = self.scroll_top.saturating_sub(rows.max(1));
                self.reveal_cursor(rows);
                Outcome::Changed
            }
            0x22 => {
                let step = rows.max(1) as i32;
                self.browser.move_cursor(step, shift);
                let total = self.browser.visible_indices().len();
                let max = total.saturating_sub(rows.max(1));
                self.scroll_top = (self.scroll_top + rows.max(1)).min(max);
                self.reveal_cursor(rows);
                Outcome::Changed
            }
            0x0D => {
                if self.body() != Body::Rows {
                    return Outcome::None;
                }
                if let Some(position) = self.browser.cursor_position().or_else(|| (!self.browser.visible_indices().is_empty()).then_some(0)) {
                    return self.activate_at(position);
                }
                Outcome::None
            }
            _ => Outcome::None,
        }
    }

    fn commit_location(&mut self) -> Outcome {
        let raw = self.location_text.trim();
        if raw.is_empty() {
            return Outcome::None;
        }
        let path = PathBuf::from(raw);
        self.location_focus = false;
        self.location_text.clear();
        self.location_fresh = false;
        self.filter_focus = false;
        self.scroll_top = 0;
        if path == self.browser.folder() {
            return Outcome::Changed;
        }
        self.browser.navigate(path.clone());
        Outcome::Navigate(path)
    }

    pub fn char_input(&mut self, c: char) -> Outcome {
        if self.swallow_char {
            self.swallow_char = false;
            return Outcome::None;
        }
        if self.transfer.sheet.is_some() || self.settings.is_some() || self.quicklook.is_some() || c.is_control() {
            return Outcome::None;
        }
        if self.palette.is_some() {
            if let Some(palette) = self.palette.as_mut() {
                palette.query.push(c);
            }
            self.refresh_palette();
            return Outcome::Changed;
        }
        if self.confirm_delete.is_some() || self.properties.is_some() || self.menu.is_some() {
            return Outcome::None;
        }
        if let Some(edit) = self.editor.as_mut() {
            edit.replace_selection(&c.to_string());
            return Outcome::Changed;
        }
        if self.location_focus {
            if self.location_fresh {
                self.location_text.clear();
                self.location_fresh = false;
            }
            self.location_text.push(c);
            return Outcome::Changed;
        }
        if !self.filter_focus {
            return Outcome::None;
        }
        let mut q = self.browser.query().to_string();
        q.push(c);
        self.browser.set_query(&q);
        self.scroll_top = 0;
        if self.search_scope == SearchScope::Subfolders {
            return self.start_or_refresh_deep_search();
        }
        Outcome::Changed
    }

    pub fn key_with_height(&mut self, vk: u16, ctrl: bool, shift: bool, alt: bool, h: f32) -> Outcome {
        self.viewport.set((self.viewport.get().0, h));
        let rows = self.active_rows_for(h);
        self.key(vk, ctrl, shift, alt, rows)
    }

    fn paint_grid(&self, p: &mut Painter, w: f32, h: f32, sidebar: f32, skin: &Skin, pal: &Palette) {
        let rows_y = self.columns_top();
        match self.body() {
            Body::Rows => {}
            Body::Empty => {
                text_message(p, tr("This folder is empty"), sidebar, rows_y, w, h, pal);
                return;
            }
            Body::NoMatches => {
                text_message(p, tr("No matches"), sidebar, rows_y, w, h, pal);
                return;
            }
            Body::Loading => {
                text_message(p, tr("Loading…"), sidebar, rows_y, w, h, pal);
                return;
            }
            Body::Error => {
                text_message(p, tr("This folder could not be opened"), sidebar, rows_y, w, h, pal);
                return;
            }
        }
        let visible = self.browser.visible_indices();
        let layout = self.grid_layout(w, h, visible.len());
        let hover = self.hover;
        let cursor_pos = self.browser.cursor_position();
        for pos in layout.visible_range() {
            let Some(&index) = visible.get(pos) else { continue };
            let Some(entry) = self.browser.entries().get(index) else { continue };
            let tile = layout.tile(pos);
            let selected = self.browser.is_selected(index);
            let cursor = cursor_pos == Some(pos);
            let hot = hover.is_some_and(|(x, y)| x >= tile.x && x < tile.x + tile.w && y >= tile.y && y < tile.y + tile.h);
            let on_accent = selected && self.high_contrast;
            let bg = if on_accent {
                pal.accent
            } else if selected {
                skin.selected
            } else if hot {
                skin.hover
            } else {
                skin.layer2
            };
            p.fill(tile, 10.0, bg);
            if selected && !on_accent {
                p.stroke(tile, 10.0, 1.5, pal.accent);
            }
            if cursor && self.focus_visible {
                p.stroke(tile, 10.0, 1.5, pal.accent);
            }
            if self.drop_highlight.as_deref() == Some(entry.path.as_path()) && entry.folder {
                p.stroke(tile, 10.0, 2.0, pal.accent);
            }
            let frame = layout.thumb_frame(tile);
            p.fill(frame, 8.0, if on_accent { pal.card } else { skin.layer1 });
            if !self.high_contrast {
                p.stroke(frame, 8.0, 1.0, skin.line.alpha(0.7));
            }
            let kind = semantic::icon_kind(entry);
            let bitmap = if kind == IconKind::Image { self.thumbnail(&entry.path) } else { None };
            if let Some(bitmap) = bitmap.as_ref() {
                p.clip(frame);
                p.image_fit_rounded(bitmap, rect(frame.x + 2.0, frame.y + 2.0, (frame.w - 4.0).max(0.0), (frame.h - 4.0).max(0.0)), 7.0, 1.0, if selected && !on_accent { 0.88 } else { 1.0 });
                p.unclip();
            }
            if bitmap.is_none() {
                let (tint, ink) = icon_colors(kind, skin, pal, on_accent, self.high_contrast);
                let size = (frame.w.min(frame.h) * 0.44).clamp(28.0, 52.0);
                let ir = rect(frame.x + (frame.w - size) / 2.0, frame.y + (frame.h - size) / 2.0, size, size);
                semantic::paint_icon(p, kind, ir, tint, ink);
            }
            if self.cut_paths.contains(&entry.path) {
                p.fill(frame, 8.0, black_alpha(0.18));
            }
            if selected {
                let bx = tile.x + tile.w - 22.0;
                let by = tile.y + 14.0;
                p.circle(bx + 8.0, by + 8.0, 8.0, if on_accent { pal.on_accent } else { pal.accent });
                p.polyline(&[(bx + 4.0, by + 8.2), (bx + 7.0, by + 11.2), (bx + 12.0, by + 5.0)], 1.6, if on_accent { pal.accent } else { pal.on_accent });
            }
            let (first, second) = grid_two_lines(p, &entry.name, (tile.w - 16.0).max(0.0));
            let fg = if on_accent {
                pal.on_accent
            } else if selected || self.high_contrast {
                pal.text
            } else if self.cut_paths.contains(&entry.path) {
                pal.faint
            } else {
                pal.text
            };
            let label_w = (tile.w - 16.0).max(0.0);
            let label_y = frame.y + frame.h + 7.0;
            p.text(&first, rect(tile.x + 8.0, label_y, label_w, 17.0), TextStyle { size: 12.0, weight: if selected { 600 } else { 500 }, align: Align::Center, color: fg, wrap: false });
            if !second.is_empty() {
                p.text(&second, rect(tile.x + 8.0, label_y + 16.0, label_w, 16.0), TextStyle { size: 11.5, weight: 400, align: Align::Center, color: fg.alpha(0.86), wrap: false });
            }
        }
    }

    pub fn paint(&self, p: &mut Painter, w: f32, h: f32, pal: &Palette, glass: bool) {
        self.viewport.set((w, h));
        let filter = Self::filter_rect(w);
        let skin = Skin::new(pal, self.high_contrast, glass);
        let (mx, my) = self.hover.unwrap_or((-10000.0, -10000.0));
        let hovered = |r: Rect| mx >= r.x && mx < r.x + r.w && my >= r.y && my < r.y + r.h;
        macro_rules! text {
            ($s:expr, $r:expr, $size:expr, $weight:expr, $color:expr, $align:expr) => {
                p.text($s, $r, TextStyle { size: $size, weight: $weight, align: $align, color: $color, wrap: false })
            };
        }

        // Header and custom caption controls.
        p.fill(rect(0.0, 0.0, w, HEADER.min(h)), 0.0, skin.layer0);
        p.fill(rect(0.0, HEADER.min(h) - 1.0, w, 1.0), 0.0, skin.line);
        self.paint_tab_strip(p, w, h, pal, &skin);
        let bw = 46.0;
        for (i, glyph) in ["–", "□", "×"].iter().enumerate() {
            let x = (w - bw * (3 - i) as f32).max(0.0);
            let hit = rect(x, 0.0, bw, HEADER.min(h));
            let hot = hovered(hit);
            if hot {
                let fill = if i == 2 { skin.close_hover } else { skin.hover };
                p.fill(rect(x + 7.0, 8.0, 32.0, 28.0), 6.0, fill);
            }
            let color = if hot && i == 2 { skin.on_close } else { pal.text };
            text!(glyph, hit, 15.0, 500, color, Align::Center);
        }

        // Toolbar: navigation, breadcrumb address bar and search.
        let ty = HEADER;
        p.fill(rect(0.0, ty, w, TOOLBAR.min((h - ty).max(0.0))), 0.0, skin.layer0);
        p.fill(rect(0.0, ty + TOOLBAR.min((h - ty).max(0.0)) - 1.0, w, 1.0), 0.0, skin.line);
        for (i, glyph) in ["←", "→", "↑"].iter().enumerate() {
            let x = 14.0 + i as f32 * 34.0;
            let can = if self.archive.is_some() { [true, false, true][i] } else { [self.browser.can_back(), self.browser.can_forward(), self.browser.can_up()][i] };
            let hit = rect(x, ty + 5.0, 30.0, 30.0);
            let visual = rect(x - 1.0, ty + 6.0, 32.0, 28.0);
            if can && hovered(hit) {
                p.fill(visual, 6.0, skin.hover);
            }
            let color = if can {
                pal.text
            } else if self.high_contrast {
                pal.dim
            } else {
                pal.dim.alpha(0.36)
            };
            text!(glyph, visual, 15.0, 500, color, Align::Center);
        }
        let crumb_end = (filter.x - 10.0).max(CRUMB_TEXT_X);
        let location_pill = rect(CRUMB_PILL_X, ty + 5.0, (crumb_end - CRUMB_PILL_X).max(0.0), 30.0);
        if self.location_focus {
            if location_pill.w > 4.0 {
                p.fill(location_pill, 8.0, skin.layer2);
                p.stroke(location_pill, 8.0, 1.5, pal.accent);
            }
            p.clip(rect(CRUMB_PILL_X, ty, (crumb_end - CRUMB_PILL_X).max(0.0), TOOLBAR));
            text!(&self.location_text, rect(CRUMB_TEXT_X, ty + 5.0, (crumb_end - CRUMB_TEXT_X - 8.0).max(0.0), 30.0), 12.5, 400, pal.text, Align::Left);
            p.unclip();
        } else {
            let crumbs = self.crumb_view();
            let crumb_end = (filter.x - 10.0).max(CRUMB_TEXT_X);
            let pill = rect(CRUMB_PILL_X, ty + 5.0, (crumb_end - CRUMB_PILL_X).max(0.0), 30.0);
            if pill.w > 4.0 {
                p.fill(pill, 8.0, skin.layer2);
                p.stroke(pill, 8.0, 1.0, skin.border);
            }
            let widths: Vec<f32> = crumbs
                .iter()
                .enumerate()
                .map(|(index, (label, _))| {
                    let weight: u16 = if index + 1 == crumbs.len() { 600 } else { 400 };
                    p.measure(label, 12.5, weight)
                })
                .collect();
            let ellipsis_width = p.measure(CRUMB_ELLIPSIS, 12.5, 400) + CRUMB_GAP;
            let pieces = Self::crumb_pieces(&crumbs, &widths, ellipsis_width, CRUMB_TEXT_X, crumb_end);
            p.clip(rect(CRUMB_PILL_X, ty, (crumb_end - CRUMB_PILL_X).max(0.0), TOOLBAR));
            for piece in &pieces {
                let (label, color, weight): (&str, _, u16) = match piece.index {
                    Some(index) => (crumbs[index].0.as_str(), if piece.current { pal.text } else { pal.dim }, if piece.current { 600 } else { 400 }),
                    None => (CRUMB_ELLIPSIS, pal.dim, 400),
                };
                text!(label, rect(piece.x, ty + 5.0, piece.width, 30.0), 12.5, weight, color, Align::Left);
                if piece.separator {
                    let center = piece.x + piece.width - CRUMB_GAP / 2.0;
                    text!("›", rect(center - 8.0, ty + 5.0, 16.0, 30.0), 12.5, 400, if self.high_contrast { pal.dim } else { pal.dim.alpha(0.72) }, Align::Center);
                }
            }
            p.unclip();
        }

        p.fill(filter, 8.0, skin.layer2);
        p.stroke(filter, 8.0, if self.filter_focus { 1.5 } else { 1.0 }, if self.filter_focus { pal.accent } else { skin.border });
        let mut search = filter.inset(10.0, 0.0);
        p.icon(g::SEARCH, search.cut_left(16.0), 14.0, pal.dim);
        let query = self.browser.query();
        if query.is_empty() {
            text!(tr("Search this folder"), rect(filter.x + 34.0, filter.y, filter.w - 42.0, filter.h), 12.5, 400, pal.dim, Align::Left);
        } else {
            let text_width = (filter.w - 42.0 - 26.0).max(0.0);
            text!(query, rect(filter.x + 34.0, filter.y, text_width, filter.h), 12.5, 400, pal.text, Align::Left);
            text!("×", Self::filter_clear_rect(w), 14.0, 500, pal.dim, Align::Center);
        }
        let gear = Self::settings_button_rect(w);
        let gear_active = self.settings.is_some();
        let gear_hot = hovered(gear);
        if gear_active {
            p.fill(gear, 6.0, if self.high_contrast { pal.accent } else { pal.accent.alpha(if pal.dark { 0.22 } else { 0.14 }) });
            p.stroke(gear, 6.0, 1.0, pal.accent);
        } else if gear_hot {
            p.fill(gear, 6.0, skin.hover);
        }
        let gear_color = if gear_active && self.high_contrast {
            pal.on_accent
        } else if gear_active {
            pal.accent
        } else {
            pal.text
        };
        p.icon(g::SETTINGS, gear, 14.5, gear_color);

        // Calm contextual command bar (38dp) inside Layer1
        self.paint_command_bar(p, w, h, pal, &skin);

        // Sidebar with Quick Access, optional Bookmarks section, and Drives separated by hairlines.
        let sidebar = Self::sidebar_width(w);
        let side = rect(0.0, HEADER + TOOLBAR, sidebar, (h - HEADER - TOOLBAR - STATUS).max(0.0));
        p.fill(side, 0.0, skin.layer0);
        let side_layout = self.sidebar_layout(w, h);
        p.clip(side);
        for divider_y in &side_layout.dividers {
            p.fill(rect(14.0, *divider_y, (sidebar - 28.0).max(0.0), 1.0), 0.0, skin.line);
        }
        if let Some(header_rect) = side_layout.bookmarks_header {
            let section_color = if self.high_contrast { pal.dim } else { pal.dim.alpha(0.76) };
            let title = fit_text(p, &tr("Bookmarks").to_uppercase(), 10.5, 600, header_rect.w);
            text!(&title, header_rect, 10.5, 600, section_color, Align::Left);
        }
        for item in &side_layout.rows {
            let y = item.y;
            let row = item.row;
            let is_drive_row = item.is_drive;
            match item.entry {
                SidebarEntry::Place(index) => {
                    let Some(place) = self.places.get(index) else { continue };
                    let selected = same_path(&place.path, self.browser.folder());
                    if selected {
                        p.fill(row, 8.0, if self.high_contrast { pal.well } else { skin.selected });
                        p.fill(rect(8.0, y + 5.0, 3.0, if is_drive_row { DRIVE_ROW_H } else { ROW_H } - 14.0), 1.5, pal.accent);
                    } else if hovered(row) {
                        p.fill(row, 8.0, if self.high_contrast { pal.raised } else { skin.hover });
                    }
                    let icon_color = if selected { pal.text } else { pal.dim };
                    let icon_size = if is_drive_row { 20.0 } else { 14.0 };
                    let row_h = if is_drive_row { DRIVE_ROW_H } else { ROW_H };
                    p.icon(place_glyph(&place.kind), rect(16.0, y, 22.0, row_h - 4.0), icon_size, icon_color);
                    let label: String = match place.kind {
                        PlaceKind::Known(Known::Home) => tr("Home").into(),
                        PlaceKind::Known(Known::Desktop) => tr("Desktop").into(),
                        PlaceKind::Known(Known::Downloads) => tr("Downloads").into(),
                        PlaceKind::Known(Known::Documents) => tr("Documents").into(),
                        PlaceKind::Known(Known::Pictures) => tr("Pictures").into(),
                        PlaceKind::Drive(c) => format!("{c}:"),
                    };
                    let weight = if selected { 600 } else { 400 };
                    let label_w = (sidebar - 60.0).max(0.0);
                    let shown = fit_text(p, &label, 12.5, weight, label_w);
                    text!(&shown, rect(44.0, y, label_w, row_h - 4.0), 12.5, weight, if selected { pal.text } else { pal.dim }, Align::Left);

                    // Drive storage bar and free space
                    if is_drive_row {
                        if let Some(place) = self.places.get(index) {
                            if let PlaceKind::Drive(letter) = place.kind {
                                // Get drive space from off-thread data (drive_space field uses char key)
                                let (used_percent, free_space_str) = self
                                    .drive_space
                                    .get(&letter)
                                    .map(|ds| {
                                        let used = ds.used_percent();
                                        let free = ds.available;
                                        let free_str = if free >= 1_099_511_627_776 {
                                            format!("{:.1} TB free", free as f64 / 1_099_511_627_776.0)
                                        } else if free >= 1_073_741_824 {
                                            format!("{:.1} GB free", free as f64 / 1_073_741_824.0)
                                        } else if free >= 1_048_576 {
                                            format!("{:.1} MB free", free as f64 / 1_048_576.0)
                                        } else {
                                            format!("{} KB free", free / 1024)
                                        };
                                        (used as f32, free_str)
                                    })
                                    .unwrap_or((0.0, String::new()));

                                // Storage bar track (3px height, zero-CLS slot at bottom of row)
                                let bar_y = y + row_h - 7.0;
                                let track = rect(16.0, bar_y, (sidebar - 32.0).max(0.0), 3.0);
                                p.fill(track, 1.5, skin.layer2);

                                // Storage bar fill with color based on usage
                                let fill_w = (track.w * (used_percent / 100.0)).max(0.0);
                                let bar_color = if used_percent >= 95.0 {
                                    skin.accent_red
                                } else if used_percent >= 85.0 {
                                    skin.accent_amber
                                } else {
                                    pal.accent
                                };
                                if fill_w > 0.0 {
                                    p.fill(rect(track.x, track.y, fill_w, track.h), 1.5, bar_color);
                                }

                                // Free space label (tabular, right-aligned)
                                if !free_space_str.is_empty() {
                                    let free_x = sidebar - 12.0 - p.measure(&free_space_str, 10.5, 400);
                                    text!(&free_space_str, rect(free_x, y + 2.0, sidebar - free_x - 12.0, row_h - 4.0), 10.5, 400, pal.dim, Align::Right);
                                }
                            }
                        }
                    }
                }
                SidebarEntry::Bookmark(index) => {
                    let Some(bm) = self.bookmarks.items().get(index) else { continue };
                    let selected = same_path(&bm.path, self.browser.folder());
                    let is_drop = self.drop_highlight.as_deref().is_some_and(|d| same_path(d, &bm.path));
                    if selected {
                        p.fill(row, 8.0, if self.high_contrast { pal.well } else { skin.selected });
                        p.fill(rect(8.0, y + 5.0, 3.0, ROW_H - 14.0), 1.5, pal.accent);
                    } else if hovered(row) {
                        p.fill(row, 8.0, if self.high_contrast { pal.raised } else { skin.hover });
                    }
                    if is_drop {
                        p.fill(row, 8.0, pal.accent.alpha(if pal.dark { 0.22 } else { 0.12 }));
                        p.stroke(row, 8.0, 1.5, pal.accent);
                    }
                    let icon_color = if selected {
                        pal.accent
                    } else if self.high_contrast {
                        pal.text
                    } else {
                        pal.dim
                    };
                    p.icon(g::PIN, rect(16.0, y, 22.0, ROW_H - 4.0), 13.0, icon_color);
                    let weight = if selected { 600 } else { 400 };
                    let label_w = (sidebar - 60.0).max(0.0);
                    let shown = fit_text(p, &bm.display_title(), 12.5, weight, label_w);
                    text!(&shown, rect(44.0, y, label_w, ROW_H - 4.0), 12.5, weight, if selected { pal.text } else { pal.dim }, Align::Left);
                }
            }
        }
        p.unclip();
        p.fill(rect(sidebar, HEADER + TOOLBAR, 1.0, h - HEADER - TOOLBAR), 0.0, skin.line);

        if let Some(a) = self.archive.as_ref() {
            let by = self.archive_top();
            p.fill(rect(sidebar + 1.0, by, (w - sidebar - 1.0).max(0.0), ARCHIVE_BAR_H), 0.0, skin.layer0);
            p.fill(rect(sidebar + 1.0, by + ARCHIVE_BAR_H - 1.0, (w - sidebar - 1.0).max(0.0), 1.0), 0.0, skin.line);
            let (here, folder) = self.archive_bar_buttons(w);
            for (r, label) in [(here, tr("Extract here")), (folder, tr("Extract to folder..."))] {
                p.fill(r, 7.0, if hovered(r) { skin.hover } else { skin.layer2 });
                p.stroke(r, 7.0, 1.0, skin.border);
                text!(label, r, 12.0, 500, pal.text, Align::Center);
            }
            let name = a.archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let info = format!("{} · {}", tr("Read-only archive"), name);
            let ix = folder.x + folder.w + 14.0;
            if ix < w - 16.0 {
                text!(&info, rect(ix, by, (w - ix - 16.0).max(0.0), ARCHIVE_BAR_H), 11.5, 400, pal.dim, Align::Left);
            }
        }

        // Optional calm search scope bar (visible when searching or Subfolders scope is active).
        if self.search_bar_visible() {
            let sby = self.bars_top();
            p.fill(rect(sidebar + 1.0, sby, (w - sidebar - 1.0).max(0.0), SEARCH_BAR_H), 0.0, skin.layer0);
            p.fill(rect(sidebar + 1.0, sby + SEARCH_BAR_H - 1.0, (w - sidebar - 1.0).max(0.0), 1.0), 0.0, skin.line);
            let (this_btn, sub_btn) = self.search_scope_rects(w);
            let track = rect(this_btn.x - 2.0, this_btn.y - 2.0, (sub_btn.x + sub_btn.w - this_btn.x) + 4.0, this_btn.h + 4.0);
            p.fill(track, 7.0, skin.layer2);
            p.stroke(track, 7.0, 1.0, skin.border);
            for (scope, seg, label_key) in [(SearchScope::ThisFolder, this_btn, "This folder"), (SearchScope::Subfolders, sub_btn, "Subfolders")] {
                let active = self.search_scope == scope;
                if active {
                    let fill = if self.high_contrast {
                        pal.accent
                    } else if pal.dark {
                        pal.accent.alpha(0.24)
                    } else {
                        pal.accent.alpha(0.14)
                    };
                    p.fill(seg, 5.0, fill);
                    p.stroke(seg, 5.0, 1.0, if self.high_contrast { pal.on_accent } else { pal.accent.alpha(if pal.dark { 0.45 } else { 0.35 }) });
                } else if hovered(seg) {
                    p.fill(seg, 5.0, skin.hover);
                }
                let fg = if active && self.high_contrast {
                    pal.on_accent
                } else if active {
                    if pal.dark {
                        rgb(0x7CC4FA)
                    } else {
                        rgb(0x0B57D0)
                    }
                } else {
                    pal.dim
                };
                let shown = fit_text(p, tr(label_key), 11.5, if active { 600 } else { 500 }, (seg.w - 10.0).max(0.0));
                text!(&shown, seg, 11.5, if active { 600 } else { 500 }, fg, Align::Center);
            }
            let badge_x = track.x + track.w + 14.0;
            let badge_w = (w - badge_x - 16.0).max(0.0);
            if badge_w > 24.0 {
                let summary = if self.is_deep_results_view() {
                    self.deep_count_text()
                } else if !self.browser.query().trim().is_empty() {
                    self.filtered_count_text()
                } else if self.search_scope == SearchScope::Subfolders {
                    tr("Search subfolders").to_string()
                } else {
                    plural(self.browser.total_unfiltered_count() as u64, "item", "items")
                };
                if self.deep_searching {
                    let text_w = p.measure(&summary, 11.5, 500).min((badge_w - 14.0).max(0.0));
                    let dot_x = (w - 16.0 - text_w - 12.0).max(badge_x);
                    p.fill(rect(dot_x, sby + SEARCH_BAR_H * 0.5 - 3.0, 6.0, 6.0), 3.0, if pal.dark { rgb(0x7CC4FA) } else { pal.accent });
                }
                let shown = fit_text(p, &summary, 11.5, 500, badge_w);
                text!(&shown, rect(badge_x, sby, badge_w, SEARCH_BAR_H), 11.5, 500, pal.dim, Align::Right);
            }
        }

        // Column headers (Details only; Grid tiles own the content pane).
        let columns = Columns::new(w, sidebar);
        let cy = self.columns_top();
        let grid_mode = self.grid_shown();
        let sort = self.browser.sort();
        let deep_mode = self.is_deep_results_view();
        if !grid_mode {
            p.fill(rect(sidebar, cy, w - sidebar, COLUMN), 0.0, skin.layer1);
        }
        let arrow = |key: SortKey| {
            if !deep_mode && self.browser.query().trim().is_empty() && sort.key == key {
                if sort.ascending {
                    " ▲"
                } else {
                    " ▼"
                }
            } else {
                ""
            }
        };
        let header_color = if self.high_contrast { pal.dim } else { pal.dim.alpha(0.95) };
        let header = |label: &str, x: f32, width: f32, key: SortKey, align: Align| {
            if width <= 0.0 {
                return;
            }
            let s = format!("{}{}", label, arrow(key));
            text!(&s, rect(x, cy, width, COLUMN), 12.0, 600, if self.high_contrast { pal.text } else { header_color }, align);
        };
        if !grid_mode {
            header(tr("Name"), columns.name_x, columns.name_w, SortKey::Name, Align::Left);
            header(tr("Size"), columns.size_x, columns.size_w - SIZE_RIGHT_PAD, SortKey::Size, Align::Right);
            header(if self.archive.is_some() { tr("Compressed") } else { tr("Type") }, columns.type_x, columns.type_w, SortKey::Kind, Align::Left);
            header(tr("Modified"), columns.modified_x, columns.modified_w, SortKey::Modified, Align::Left);
            p.fill(rect(sidebar, cy + COLUMN - 1.0, w - sidebar, 1.0), 0.0, skin.line);
        }

        // Content area: Grid tiles or Details rows.
        let rows_y = if grid_mode { cy } else { cy + COLUMN };
        let area = rect(sidebar, rows_y, w - sidebar, (h - STATUS - rows_y).max(0.0));
        p.fill(area, 0.0, skin.canvas);
        if self.drop_highlight.as_deref() == Some(self.browser.folder()) {
            p.stroke(rect(area.x + 2.0, area.y + 2.0, (area.w - 4.0).max(0.0), (area.h - 4.0).max(0.0)), 5.0, 1.5, pal.accent);
        }
        p.clip(area);
        let match_accent = |selected: bool| {
            if self.high_contrast {
                if selected {
                    pal.on_accent
                } else {
                    pal.accent
                }
            } else if pal.dark {
                rgb(0x7CC4FA)
            } else {
                rgb(0x0B57D0)
            }
        };
        if grid_mode {
            self.paint_grid(p, w, h, sidebar, &skin, pal);
        } else if deep_mode {
            if self.deep_results.is_empty() {
                let msg = if self.deep_searching { tr("Searching subfolders…") } else { tr("No matches") };
                text!(msg, rect(sidebar + 24.0, rows_y + 48.0, (w - sidebar - 48.0).max(0.0), 28.0), 14.0, 400, pal.dim, Align::Left);
            } else {
                let rows = self.active_rows_for(h);
                let range = self.deep_range(rows);
                for (line, pos) in range.enumerate() {
                    let hit = &self.deep_results[pos];
                    let y = rows_y + line as f32 * DEEP_ROW_H;
                    let selected = self.deep_selected == Some(pos);
                    let row = rect(sidebar + 8.0, y + 1.0, (w - sidebar - 16.0).max(0.0), DEEP_ROW_H - 2.0);
                    if selected {
                        p.fill(row, 6.0, if self.high_contrast { pal.accent } else { skin.selected });
                        p.fill(rect(sidebar + 11.0, y + 10.0, 3.0, DEEP_ROW_H - 20.0), 1.5, if self.high_contrast { pal.on_accent } else { pal.accent });
                    } else if hovered(row) {
                        p.fill(row, 6.0, if self.high_contrast { pal.raised } else { skin.hover });
                    }
                    if selected && self.focus_visible {
                        p.stroke(row, 6.0, 1.5, pal.accent);
                    }
                    let on_row = if selected && self.high_contrast {
                        pal.on_accent
                    } else if selected {
                        pal.text
                    } else {
                        pal.dim
                    };
                    let tmp_entry = Entry { name: hit.name.clone(), path: hit.path.clone(), folder: hit.folder, hidden: hit.hidden, size: hit.size, modified: hit.modified };
                    let kind = semantic::icon_kind(&tmp_entry);
                    let (icon_color, ink) = icon_colors(kind, &skin, pal, selected && self.high_contrast, self.high_contrast);
                    semantic::paint_icon(p, kind, rect(sidebar + 18.0, y + 5.0, 18.0, 18.0), icon_color, ink);
                    let name_fg = if selected { on_row } else { pal.text };
                    draw_highlighted_fitted(p, &hit.name, &hit.positions, rect(columns.name_x, y + 4.0, columns.name_w, 20.0), 12.5, if selected { 600 } else { 500 }, name_fg, match_accent(selected));
                    let subtitle_raw = if hit.rel_dir.is_empty() { tr("This folder") } else { hit.rel_dir.as_str() };
                    let subtitle = fit_text(p, subtitle_raw, 11.0, 400, columns.name_w);
                    let sub_color = if selected && self.high_contrast { pal.on_accent } else { pal.dim };
                    text!(&subtitle, rect(columns.name_x, y + 23.0, columns.name_w, 16.0), 11.0, 400, sub_color, Align::Left);
                    text!(&size_text(&tmp_entry), rect(columns.size_x, y, columns.size_w - SIZE_RIGHT_PAD, DEEP_ROW_H), 11.5, 400, if selected { on_row } else { pal.dim }, Align::Right);
                    if columns.type_w > 0.0 {
                        text!(&type_text(&tmp_entry), rect(columns.type_x, y, columns.type_w, DEEP_ROW_H), 11.5, 400, if selected { on_row } else { pal.dim }, Align::Left);
                    }
                    text!(&modified_text(hit.modified, self.utc_times), rect(columns.modified_x, y, columns.modified_w, DEEP_ROW_H), 11.5, 400, if selected { on_row } else { pal.dim }, Align::Left);
                }
            }
        } else {
            let entries = self.browser.entries();
            let visible = self.browser.visible_indices();
            if let Some(error) = &self.error {
                text!(error, rect(sidebar + 24.0, rows_y + 48.0, (w - sidebar - 48.0).max(0.0), 28.0), 14.0, 500, pal.text, Align::Left);
                let button = rect(sidebar + 24.0, rows_y + 88.0, 238.0, 34.0);
                p.fill(button, 8.0, skin.layer2);
                p.stroke(button, 8.0, 1.0, skin.border);
                text!(tr("Open in Windows Explorer"), button, 12.5, 500, pal.text, Align::Center);
            } else if self.loading && entries.is_empty() {
                text!(tr("Loading…"), rect(sidebar + 24.0, rows_y + 48.0, (w - sidebar - 48.0).max(0.0), 28.0), 14.0, 400, pal.dim, Align::Left);
            } else if entries.is_empty() {
                text!(tr("This folder is empty"), rect(sidebar + 24.0, rows_y + 48.0, (w - sidebar - 48.0).max(0.0), 28.0), 14.0, 400, pal.dim, Align::Left);
            } else if visible.is_empty() {
                text!(tr("No matches"), rect(sidebar + 24.0, rows_y + 48.0, (w - sidebar - 48.0).max(0.0), 28.0), 14.0, 400, pal.dim, Align::Left);
            } else {
                let rows = self.active_rows_for(h);
                let range = self.view_range(rows);
                for (line, pos) in range.clone().enumerate() {
                    let entry_index = visible[pos];
                    let entry = &entries[entry_index];
                    let y = rows_y + line as f32 * ROW_H;
                    let selected = self.browser.is_selected(entry_index);
                    let row = rect(sidebar + 8.0, y + 1.0, (w - sidebar - 16.0).max(0.0), ROW_H - 2.0);
                    if selected {
                        p.fill(row, 6.0, if self.high_contrast { pal.accent } else { skin.selected });
                        p.fill(rect(sidebar + 11.0, y + 8.0, 3.0, ROW_H - 16.0), 1.5, pal.accent);
                    } else if hovered(row) {
                        p.fill(row, 6.0, if self.high_contrast { pal.raised } else { skin.hover });
                    }
                    if entry.folder && self.drop_highlight.as_deref() == Some(entry.path.as_path()) {
                        p.fill(row, 6.0, pal.accent.alpha(if pal.dark { 0.22 } else { 0.12 }));
                        p.stroke(row, 6.0, 1.5, pal.accent);
                    }
                    let is_cursor = self.browser.cursor() == Some(entry.path.as_path());
                    if is_cursor && self.focus_visible {
                        p.stroke(row, 6.0, 1.5, pal.accent);
                    }
                    let cut_row = self.cut_paths.contains(&entry.path);
                    let faded = |c: Color| if cut_row && !self.high_contrast { c.alpha(0.42) } else { c };
                    let on_row = if selected && self.high_contrast {
                        pal.on_accent
                    } else if selected {
                        pal.text
                    } else {
                        pal.dim
                    };
                    let kind = semantic::icon_kind(entry);
                    let (icon_color, ink) = icon_colors(kind, &skin, pal, selected && self.high_contrast, self.high_contrast);
                    semantic::paint_icon(p, kind, rect(sidebar + 18.0, y + 8.0, 18.0, 18.0), faded(icon_color), faded(ink));
                    if let Some(edit) = self.editor.as_ref().filter(|e| e.path == entry.path) {
                        let field = rect(columns.name_x - 4.0, y + 3.0, (columns.name_w + 8.0).max(90.0), ROW_H - 6.0);
                        p.fill(field, 5.0, skin.layer2);
                        p.stroke(field, 5.0, 1.5, pal.accent);
                        let a = edit.start.min(edit.end).min(edit.text.len());
                        let b = edit.start.max(edit.end).min(edit.text.len());
                        let before: String = edit.text[..a].iter().collect();
                        let selected_text: String = edit.text[a..b].iter().collect();
                        let bw = p.measure(&before, 12.5, 500);
                        let sw = p.measure(&selected_text, 12.5, 500);
                        p.clip(field);
                        if !selected_text.is_empty() {
                            p.fill(rect(columns.name_x + bw, y + 6.0, sw.max(1.0), ROW_H - 12.0), 3.0, pal.accent.alpha(0.35));
                        }
                        text!(&edit.name(), rect(columns.name_x, y, columns.name_w, ROW_H), 12.5, 500, pal.text, Align::Left);
                        if selected_text.is_empty() {
                            p.fill(rect(columns.name_x + bw, y + 7.0, 1.5, ROW_H - 14.0), 0.0, pal.accent);
                        }
                        p.unclip();
                    } else {
                        let positions = self.browser.match_positions(entry_index);
                        let name_color = faded(if selected { on_row } else { pal.text });
                        if positions.is_empty() {
                            let shown = fit_text(p, &entry.name, 12.5, if selected { 600 } else { 400 }, columns.name_w);
                            text!(&shown, rect(columns.name_x, y, columns.name_w, ROW_H), 12.5, if selected { 600 } else { 400 }, name_color, Align::Left);
                        } else {
                            draw_highlighted_fitted(
                                p,
                                &entry.name,
                                positions,
                                rect(columns.name_x, y, columns.name_w, ROW_H),
                                12.5,
                                if selected { 600 } else { 500 },
                                name_color,
                                faded(match_accent(selected)),
                            );
                        }
                    }
                    text!(&size_text(entry), rect(columns.size_x, y, columns.size_w - SIZE_RIGHT_PAD, ROW_H), 11.5, 400, faded(if selected { on_row } else { pal.dim }), Align::Right);
                    if columns.type_w > 0.0 {
                        let kind = if let Some(c) = self.archive.as_ref().and_then(|a| a.compressed.get(&entry.path)).copied() {
                            if c >= 1_048_576 {
                                format!("{:.1} MB", c as f64 / 1_048_576.0)
                            } else {
                                format!("{} KB", c.div_ceil(1024))
                            }
                        } else {
                            type_text(entry)
                        };
                        text!(&kind, rect(columns.type_x, y, columns.type_w, ROW_H), 11.5, 400, faded(if selected { on_row } else { pal.dim }), Align::Left);
                    }
                    text!(
                        &modified_text(entry.modified, self.utc_times),
                        rect(columns.modified_x, y, columns.modified_w, ROW_H),
                        11.5,
                        400,
                        faded(if selected { on_row } else { pal.dim }),
                        Align::Left
                    );
                }
            }
        }
        p.unclip();

        if self.workspace.is_split() && !self.is_deep_results_view() {
            self.paint_split(p, w, h, sidebar, pal, &skin);
        }

        // Full-width unified status surface with a hairline top border.
        let sy = (h - STATUS).max(0.0);
        // Status bar background: Layer1 elevated surface with hairline top border
        p.fill(rect(0.0, sy, w, STATUS.min(h)), 0.0, skin.layer1);
        p.fill(rect(0.0, sy, w, 1.0), 0.0, skin.line);

        let sidebar = Self::sidebar_width(w);
        let content_left = sidebar + 12.0;
        let content_right = w - 12.0;

        // Left side: item count, selection count/size, active drive free space
        let status_text = self.status_text();
        // Add active drive free space if available
        let active_drive_free = self.active_drive_free_space();
        let left_text = if !active_drive_free.is_empty() { format!("{} · {}", status_text, active_drive_free) } else { status_text };
        let left_w = (content_right - content_left).min(p.measure(&left_text, 11.5, 400) + 4.0);
        text!(&left_text, rect(content_left, sy, left_w, STATUS), 11.5, 400, pal.dim, Align::Left);

        // Right side: View Mode switcher (Details/Grid), Split toggle, Quick-Look toggle
        let seg_h = STATUS - 8.0;
        let seg_y = sy + 4.0;
        let controls = self.status_controls(w, h);

        // Quick-Look toggle
        {
            let label = tr("Quick Look");
            let seg_rect = controls.quicklook;
            let has_ql = self.quicklook.is_some();
            let (mx, my) = self.hover.unwrap_or((-10000.0, -10000.0));
            let hot = seg_rect.contains(mx, my);
            if hot {
                p.fill(seg_rect, 6.0, skin.hover);
            }
            if has_ql {
                p.fill(seg_rect, 6.0, pal.accent.alpha(0.15));
            }
            let icon_color = if has_ql { pal.accent } else { pal.dim };
            p.icon(g::QUICK_LOOK, rect(seg_rect.x + 10.0, seg_y + (seg_h - 14.0) / 2.0, 14.0, 14.0), 14.0, icon_color);
            text!(&label, rect(seg_rect.x + 28.0, seg_y, (seg_rect.w - 32.0).max(0.0), seg_h), 11.5, 400, icon_color, Align::Left);
        }

        // Split View toggle
        {
            let label = tr("Split");
            let seg_rect = controls.split;
            let is_split = self.workspace.is_split();
            let (mx, my) = self.hover.unwrap_or((-10000.0, -10000.0));
            let hot = seg_rect.contains(mx, my);
            if hot {
                p.fill(seg_rect, 6.0, skin.hover);
            }
            if is_split {
                p.fill(seg_rect, 6.0, pal.accent.alpha(0.15));
            }
            let icon_color = if is_split { pal.accent } else { pal.dim };
            p.icon(g::SPLIT, rect(seg_rect.x + 10.0, seg_y + (seg_h - 14.0) / 2.0, 14.0, 14.0), 14.0, icon_color);
            text!(&label, rect(seg_rect.x + 28.0, seg_y, (seg_rect.w - 32.0).max(0.0), seg_h), 11.5, 400, icon_color, Align::Left);
        }

        // View Mode switcher (Details/Grid)
        {
            let details_label = tr("Details");
            let grid_label = tr("Grid");
            let seg_rect = controls.view;
            let (mx, my) = self.hover.unwrap_or((-10000.0, -10000.0));
            let hot = seg_rect.contains(mx, my);
            if hot {
                p.fill(seg_rect, 6.0, skin.hover);
            }
            // Background for segmented control
            p.fill(seg_rect, 6.0, skin.layer2);

            // Details segment
            let details_rect = controls.details;
            let is_details = matches!(self.view_mode, ViewMode::Details);
            if is_details {
                p.fill(details_rect, 6.0, pal.accent.alpha(0.2));
            }
            let details_color = if is_details {
                pal.accent
            } else if hot {
                pal.text
            } else {
                pal.dim
            };
            text!(&details_label, details_rect, 11.5, is_details as u16 * 200 + 400, details_color, Align::Center);

            // Grid segment
            let grid_rect = controls.grid;
            let is_grid = matches!(self.view_mode, ViewMode::Grid);
            if is_grid {
                p.fill(grid_rect, 6.0, pal.accent.alpha(0.2));
            }
            let grid_color = if is_grid {
                pal.accent
            } else if hot {
                pal.text
            } else {
                pal.dim
            };
            text!(&grid_label, grid_rect, 11.5, is_grid as u16 * 200 + 400, grid_color, Align::Center);
        }

        // Fluent context menu: floating card, hairline border, hover pill, shortcut hints and dividers.
        if let Some(menu) = &self.menu {
            let r = menu.layout.rect;
            let surface = if self.high_contrast {
                pal.card
            } else if pal.dark {
                rgb(0x1F2228).alpha(0.98)
            } else {
                rgb(0xFCFCFD).alpha(0.98)
            };
            if !self.high_contrast {
                p.fill(rect(r.x, r.y + 3.0, r.w, r.h), 11.0, black_alpha(0.20));
            }
            p.fill(r, 11.0, surface);
            p.stroke(r, 11.0, 1.0, if self.high_contrast { pal.line } else { skin.border });
            for sep in &menu.layout.separators {
                p.fill(rect(r.x + 10.0, *sep, (r.w - 20.0).max(0.0), 1.0), 0.0, skin.line);
            }
            for (i, entry) in menu.entries.iter().enumerate() {
                let row = menu.layout.items[i];
                let hot = entry.enabled && menu.focus == i;
                if hot {
                    let pill = if self.high_contrast {
                        pal.accent
                    } else if pal.dark {
                        rgb(0xFFFFFF).alpha(0.10)
                    } else {
                        rgb(0x000000).alpha(0.06)
                    };
                    p.fill(row, 6.0, pill);
                }
                let on_pill = hot && self.high_contrast;
                let fg = if !entry.enabled {
                    if self.high_contrast {
                        pal.faint
                    } else {
                        pal.faint.alpha(0.75)
                    }
                } else if on_pill {
                    pal.on_accent
                } else {
                    pal.text
                };
                let hint = if !entry.enabled {
                    if self.high_contrast {
                        pal.faint
                    } else {
                        pal.faint.alpha(0.65)
                    }
                } else if on_pill {
                    pal.on_accent
                } else {
                    pal.dim
                };
                text!(&entry.label, rect(row.x + 10.0, row.y, (row.w - 94.0).max(0.0), row.h), 12.5, 400, fg, Align::Left);
                if !entry.shortcut.is_empty() {
                    text!(entry.shortcut, rect(row.x + row.w - 86.0, row.y, 78.0, row.h), 11.0, 400, hint, Align::Right);
                }
            }
        }
        if let Some(props) = &self.properties {
            p.fill(rect(0.0, 0.0, w, h), 0.0, black_alpha(0.28));
            let m = properties_modal_rect(w, h);
            p.fill(m, 12.0, pal.solid);
            p.stroke(m, 12.0, 1.0, pal.line);
            text!(tr("Properties"), rect(m.x + 20.0, m.y + 14.0, m.w - 76.0, 30.0), 15.0, 600, pal.text, Align::Left);
            let close = properties_close_rect(w, h);
            text!("×", close, 16.0, 500, pal.dim, Align::Center);
            let rows = [
                (tr("Name"), props.name.clone()),
                (tr("Path"), props.path.display().to_string()),
                (tr("Type"), if props.folder { tr("Folder").into() } else { tr("File").into() }),
                (tr("Size"), if props.folder { "—".into() } else { props.size.map(human_size).unwrap_or_else(|| "—".into()) }),
                (tr("Modified"), modified_text(props.modified, self.utc_times)),
            ];
            for (i, (label, value)) in rows.iter().enumerate() {
                let y = m.y + 54.0 + i as f32 * 34.0;
                text!(label, rect(m.x + 20.0, y, 86.0, 26.0), 12.0, 500, pal.dim, Align::Left);
                text!(value, rect(m.x + 112.0, y, m.w - 132.0, 26.0), 12.0, 400, pal.text, Align::Left);
            }
        }
        if let Some(confirm) = &self.confirm_delete {
            p.fill(rect(0.0, 0.0, w, h), 0.0, black_alpha(0.32));
            let m = confirm_modal_rect(w, h);
            p.fill(m, 12.0, pal.solid);
            p.stroke(m, 12.0, 1.0, pal.line);
            text!(tr("Delete permanently?"), rect(m.x + 20.0, m.y + 14.0, m.w - 40.0, 28.0), 15.0, 600, pal.text, Align::Left);
            let message = if confirm.paths.len() == 1 {
                format!("{}: {}", tr("Delete"), confirm.paths[0].display())
            } else {
                format!("{} {}", tr("Delete"), plural(confirm.paths.len() as u64, "item", "items"))
            };
            text!(&message, rect(m.x + 20.0, m.y + 50.0, m.w - 40.0, 42.0), 12.0, 400, pal.dim, Align::Left);
            text!("This cannot be undone.", rect(m.x + 20.0, m.y + 76.0, m.w - 40.0, 24.0), 11.5, 400, pal.dim, Align::Left);
            let (cancel, delete) = confirm_buttons(w, h);
            p.fill(cancel, 7.0, if !confirm.delete_focus { pal.accent } else { skin.layer2 });
            p.stroke(cancel, 7.0, if !confirm.delete_focus { 1.5 } else { 1.0 }, if !confirm.delete_focus { pal.accent } else { pal.line });
            text!(tr("Cancel"), cancel, 12.5, 500, if !confirm.delete_focus && self.high_contrast { pal.on_accent } else { pal.text }, Align::Center);
            p.fill(delete, 7.0, if confirm.delete_focus { pal.bad } else { skin.layer2 });
            p.stroke(delete, 7.0, if confirm.delete_focus { 1.5 } else { 1.0 }, if confirm.delete_focus { pal.bad } else { pal.line });
            text!("Delete permanently", delete, 12.5, 500, if confirm.delete_focus { pal.on_accent } else { pal.text }, Align::Center);
        }
        if self.palette.is_some() {
            self.paint_palette(p, w, h, pal, &skin);
        }
        if let Some(card) = &self.transfer.card {
            crate::transfer_ui::paint_card(p, card, w, h, pal, self.high_contrast, self.transfer.now_ms);
        }
        if let Some(toast) = &self.toast {
            let max_w = (w - 36.0).max(160.0);
            let upper = max_w.min(460.0);
            let lower = 170.0_f32.min(upper);
            let tw = (p.measure(toast.text.as_str(), 12.0, 500) + 40.0).clamp(lower, upper);
            let tr = rect(18.0, (h - STATUS - 48.0).max(0.0), tw, 36.0);
            let (fill, border) = if self.high_contrast { (pal.solid, pal.line) } else { (glass_surface(pal, true), pal.rim.1.mix(pal.line, 0.5)) };
            p.fill(rect(tr.x, tr.y + 3.0, tr.w, tr.h), 10.0, black_alpha(if pal.dark { 0.24 } else { 0.10 }));
            p.fill(tr, 10.0, fill);
            p.stroke(tr, 10.0, 1.0, border);
            p.fill(rect(tr.x + 12.0, tr.y + tr.h / 2.0 - 3.0, 6.0, 6.0), 3.0, pal.accent);
            text!(&toast.text, rect(tr.x + 26.0, tr.y, (tr.w - 38.0).max(0.0), tr.h), 12.0, 500, pal.text, Align::Left);
        }
        if let Some(ql) = &self.quicklook {
            crate::quicklook_ui::paint_quicklook(p, ql, w, h, pal, self.high_contrast);
        }
        if let Some(sheet) = &self.settings {
            crate::settings_ui::paint_settings_sheet(p, sheet, w, h, pal, self.high_contrast);
        }
        if let Some(sheet) = &self.transfer.sheet {
            crate::transfer_ui::paint_conflict_sheet(p, sheet, w, h, pal, self.high_contrast);
        }
    }

    /// Calm contextual command bar (38dp) inside Layer1 elevated canvas.
    /// Shows: + New (New Folder), Cut, Copy, Paste, Rename, Delete, Sort, Split toggle, Quick-Look toggle.
    /// Selection-dependent commands disabled when nothing selected.
    /// Collapses secondary labels to icon-only on narrow widths (640px) or long locales.
    fn paint_command_bar(&self, p: &mut Painter, w: f32, _h: f32, pal: &Palette, skin: &Skin) {
        let sidebar = Self::sidebar_width(w);
        let cmd_y = HEADER + TOOLBAR;
        let cmd_h = COMMAND_BAR_H;
        let content_left = sidebar + 12.0;
        let _content_width = (w - content_left - 12.0).max(0.0);

        // Command bar background: Layer1 elevated surface
        let cmd_bg = rect(0.0, cmd_y, w, cmd_h);
        p.fill(cmd_bg, 0.0, skin.layer1);
        p.fill(rect(0.0, cmd_y + cmd_h - 1.0, w, 1.0), 0.0, skin.line);

        let has_selection = !self.browser.selected().is_empty();
        let narrow = self.command_bar_hits(w).first().is_some_and(|h| h.compact);

        let mut x = content_left;
        let btn_h = cmd_h - 8.0;
        let btn_y = cmd_y + 4.0;
        let icon_size = 16.0;
        let gap = 4.0;

        // Track hover for each button
        let (mx, my) = self.hover.unwrap_or((-10000.0, -10000.0));
        let clipboard_has_files = self.clipboard_has_files;

        // + New (New Folder)
        {
            let label = tr("New folder");
            let btn_w = 36.0 + if !narrow { 8.0 + p.measure(label, 12.0, 400) } else { 0.0 };
            let btn_rect = rect(x, btn_y, btn_w, btn_h);
            let hot = mx >= btn_rect.x && mx < btn_rect.x + btn_rect.w && my >= btn_rect.y && my < btn_rect.y + btn_rect.h;
            if hot {
                p.fill(btn_rect, 6.0, skin.hover);
            }
            p.icon(g::NEW_FOLDER, rect(x + 12.0, btn_y + (btn_h - icon_size) / 2.0, icon_size, icon_size), icon_size, pal.text);
            if !narrow {
                p.text(
                    label,
                    rect(x + 12.0 + icon_size + 8.0, btn_y, btn_w - 12.0 - icon_size - 8.0 - 4.0, btn_h),
                    TextStyle { size: 12.0, weight: 500, align: Align::Left, color: pal.text, wrap: false },
                );
            }
            x += btn_w + gap;
        }

        // Divider
        p.fill(rect(x, btn_y + 6.0, 1.0, btn_h - 12.0), 0.0, skin.line);
        x += 8.0;

        // Cut
        {
            let label = tr("Cut");
            let btn_w = 36.0 + if !narrow { 8.0 + p.measure(label, 12.0, 400) } else { 0.0 };
            let btn_rect = rect(x, btn_y, btn_w, btn_h);
            let hot = mx >= btn_rect.x && mx < btn_rect.x + btn_rect.w && my >= btn_rect.y && my < btn_rect.y + btn_rect.h;
            let enabled = has_selection;
            if enabled && hot {
                p.fill(btn_rect, 6.0, skin.hover);
            }
            let icon_color = if enabled {
                if hot {
                    pal.text
                } else {
                    pal.dim
                }
            } else {
                if self.high_contrast {
                    pal.faint
                } else {
                    pal.faint.alpha(0.5)
                }
            };
            let label_color = if enabled {
                if hot {
                    pal.text
                } else {
                    pal.dim
                }
            } else {
                if self.high_contrast {
                    pal.faint
                } else {
                    pal.faint.alpha(0.5)
                }
            };
            p.icon(g::CUT, rect(x + 12.0, btn_y + (btn_h - icon_size) / 2.0, icon_size, icon_size), icon_size, icon_color);
            if !narrow {
                p.text(
                    label,
                    rect(x + 12.0 + icon_size + 8.0, btn_y, btn_w - 12.0 - icon_size - 8.0 - 4.0, btn_h),
                    TextStyle { size: 12.0, weight: 400, align: Align::Left, color: label_color, wrap: false },
                );
            }
            x += btn_w + gap;
        }

        // Copy
        {
            let label = tr("Copy");
            let btn_w = 36.0 + if !narrow { 8.0 + p.measure(label, 12.0, 400) } else { 0.0 };
            let btn_rect = rect(x, btn_y, btn_w, btn_h);
            let hot = mx >= btn_rect.x && mx < btn_rect.x + btn_rect.w && my >= btn_rect.y && my < btn_rect.y + btn_rect.h;
            let enabled = has_selection;
            if enabled && hot {
                p.fill(btn_rect, 6.0, skin.hover);
            }
            let icon_color = if enabled {
                if hot {
                    pal.text
                } else {
                    pal.dim
                }
            } else {
                if self.high_contrast {
                    pal.faint
                } else {
                    pal.faint.alpha(0.5)
                }
            };
            let label_color = if enabled {
                if hot {
                    pal.text
                } else {
                    pal.dim
                }
            } else {
                if self.high_contrast {
                    pal.faint
                } else {
                    pal.faint.alpha(0.5)
                }
            };
            p.icon(g::COPY, rect(x + 12.0, btn_y + (btn_h - icon_size) / 2.0, icon_size, icon_size), icon_size, icon_color);
            if !narrow {
                p.text(
                    label,
                    rect(x + 12.0 + icon_size + 8.0, btn_y, btn_w - 12.0 - icon_size - 8.0 - 4.0, btn_h),
                    TextStyle { size: 12.0, weight: 400, align: Align::Left, color: label_color, wrap: false },
                );
            }
            x += btn_w + gap;
        }

        // Paste
        {
            let label = tr("Paste");
            let btn_w = 36.0 + if !narrow { 8.0 + p.measure(label, 12.0, 400) } else { 0.0 };
            let btn_rect = rect(x, btn_y, btn_w, btn_h);
            let hot = mx >= btn_rect.x && mx < btn_rect.x + btn_rect.w && my >= btn_rect.y && my < btn_rect.y + btn_rect.h;
            let enabled = clipboard_has_files;
            if enabled && hot {
                p.fill(btn_rect, 6.0, skin.hover);
            }
            let icon_color = if enabled {
                if hot {
                    pal.text
                } else {
                    pal.dim
                }
            } else {
                if self.high_contrast {
                    pal.faint
                } else {
                    pal.faint.alpha(0.5)
                }
            };
            let label_color = if enabled {
                if hot {
                    pal.text
                } else {
                    pal.dim
                }
            } else {
                if self.high_contrast {
                    pal.faint
                } else {
                    pal.faint.alpha(0.5)
                }
            };
            p.icon(g::PASTE, rect(x + 12.0, btn_y + (btn_h - icon_size) / 2.0, icon_size, icon_size), icon_size, icon_color);
            if !narrow {
                p.text(
                    label,
                    rect(x + 12.0 + icon_size + 8.0, btn_y, btn_w - 12.0 - icon_size - 8.0 - 4.0, btn_h),
                    TextStyle { size: 12.0, weight: 400, align: Align::Left, color: label_color, wrap: false },
                );
            }
            x += btn_w + gap;
        }

        // Divider
        p.fill(rect(x, btn_y + 6.0, 1.0, btn_h - 12.0), 0.0, skin.line);
        x += 8.0;

        // Rename
        {
            let label = tr("Rename");
            let btn_w = 36.0 + if !narrow { 8.0 + p.measure(label, 12.0, 400) } else { 0.0 };
            let btn_rect = rect(x, btn_y, btn_w, btn_h);
            let hot = mx >= btn_rect.x && mx < btn_rect.x + btn_rect.w && my >= btn_rect.y && my < btn_rect.y + btn_rect.h;
            let enabled = has_selection && self.browser.selected().len() == 1;
            if enabled && hot {
                p.fill(btn_rect, 6.0, skin.hover);
            }
            let icon_color = if enabled {
                if hot {
                    pal.text
                } else {
                    pal.dim
                }
            } else {
                if self.high_contrast {
                    pal.faint
                } else {
                    pal.faint.alpha(0.5)
                }
            };
            let label_color = if enabled {
                if hot {
                    pal.text
                } else {
                    pal.dim
                }
            } else {
                if self.high_contrast {
                    pal.faint
                } else {
                    pal.faint.alpha(0.5)
                }
            };
            p.icon(g::RENAME, rect(x + 12.0, btn_y + (btn_h - icon_size) / 2.0, icon_size, icon_size), icon_size, icon_color);
            if !narrow {
                p.text(
                    label,
                    rect(x + 12.0 + icon_size + 8.0, btn_y, btn_w - 12.0 - icon_size - 8.0 - 4.0, btn_h),
                    TextStyle { size: 12.0, weight: 400, align: Align::Left, color: label_color, wrap: false },
                );
            }
            x += btn_w + gap;
        }

        // Delete
        {
            let label = tr("Delete");
            let btn_w = 36.0 + if !narrow { 8.0 + p.measure(label, 12.0, 400) } else { 0.0 };
            let btn_rect = rect(x, btn_y, btn_w, btn_h);
            let hot = mx >= btn_rect.x && mx < btn_rect.x + btn_rect.w && my >= btn_rect.y && my < btn_rect.y + btn_rect.h;
            let enabled = has_selection;
            if enabled && hot {
                p.fill(btn_rect, 6.0, skin.hover);
            }
            let icon_color = if enabled {
                if hot {
                    pal.text
                } else {
                    pal.dim
                }
            } else {
                if self.high_contrast {
                    pal.faint
                } else {
                    pal.faint.alpha(0.5)
                }
            };
            let label_color = if enabled {
                if hot {
                    pal.text
                } else {
                    pal.dim
                }
            } else {
                if self.high_contrast {
                    pal.faint
                } else {
                    pal.faint.alpha(0.5)
                }
            };
            p.icon(g::DELETE, rect(x + 12.0, btn_y + (btn_h - icon_size) / 2.0, icon_size, icon_size), icon_size, icon_color);
            if !narrow {
                p.text(
                    label,
                    rect(x + 12.0 + icon_size + 8.0, btn_y, btn_w - 12.0 - icon_size - 8.0 - 4.0, btn_h),
                    TextStyle { size: 12.0, weight: 400, align: Align::Left, color: label_color, wrap: false },
                );
            }
            x += btn_w + gap;
        }

        // Divider
        p.fill(rect(x, btn_y + 6.0, 1.0, btn_h - 12.0), 0.0, skin.line);
        x += 8.0;

        // Sort
        {
            let label = tr("Sort");
            let btn_w = 36.0 + if !narrow { 8.0 + p.measure(label, 12.0, 400) } else { 0.0 };
            let btn_rect = rect(x, btn_y, btn_w, btn_h);
            let hot = mx >= btn_rect.x && mx < btn_rect.x + btn_rect.w && my >= btn_rect.y && my < btn_rect.y + btn_rect.h;
            if hot {
                p.fill(btn_rect, 6.0, skin.hover);
            }
            p.icon(g::SORT, rect(x + 12.0, btn_y + (btn_h - icon_size) / 2.0, icon_size, icon_size), icon_size, pal.text);
            if !narrow {
                p.text(
                    label,
                    rect(x + 12.0 + icon_size + 8.0, btn_y, btn_w - 12.0 - icon_size - 8.0 - 4.0, btn_h),
                    TextStyle { size: 12.0, weight: 400, align: Align::Left, color: pal.dim, wrap: false },
                );
            }
            x += btn_w + gap;
        }

        // Divider
        p.fill(rect(x, btn_y + 6.0, 1.0, btn_h - 12.0), 0.0, skin.line);
        x += 8.0;

        // Split toggle
        {
            let label = tr("Split");
            let btn_w = 36.0 + if !narrow { 8.0 + p.measure(label, 12.0, 400) } else { 0.0 };
            let btn_rect = rect(x, btn_y, btn_w, btn_h);
            let hot = mx >= btn_rect.x && mx < btn_rect.x + btn_rect.w && my >= btn_rect.y && my < btn_rect.y + btn_rect.h;
            let is_split = self.workspace.is_split();
            if hot {
                p.fill(btn_rect, 6.0, skin.hover);
            }
            let icon_color = if is_split { pal.accent } else { pal.dim };
            p.icon(g::SPLIT, rect(x + 12.0, btn_y + (btn_h - icon_size) / 2.0, icon_size, icon_size), icon_size, icon_color);
            if !narrow {
                p.text(
                    label,
                    rect(x + 12.0 + icon_size + 8.0, btn_y, btn_w - 12.0 - icon_size - 8.0 - 4.0, btn_h),
                    TextStyle { size: 12.0, weight: 400, align: Align::Left, color: icon_color, wrap: false },
                );
            }
            x += btn_w + gap;
        }

        // Quick-Look toggle
        {
            let label = tr("Quick Look");
            let btn_w = 36.0 + if !narrow { 8.0 + p.measure(label, 12.0, 400) } else { 0.0 };
            let btn_rect = rect(x, btn_y, btn_w, btn_h);
            let hot = mx >= btn_rect.x && mx < btn_rect.x + btn_rect.w && my >= btn_rect.y && my < btn_rect.y + btn_rect.h;
            let has_ql = self.quicklook.is_some();
            if hot {
                p.fill(btn_rect, 6.0, skin.hover);
            }
            let icon_color = if has_ql { pal.accent } else { pal.dim };
            p.icon(g::QUICK_LOOK, rect(x + 12.0, btn_y + (btn_h - icon_size) / 2.0, icon_size, icon_size), icon_size, icon_color);
            if !narrow {
                p.text(
                    label,
                    rect(x + 12.0 + icon_size + 8.0, btn_y, btn_w - 12.0 - icon_size - 8.0 - 4.0, btn_h),
                    TextStyle { size: 12.0, weight: 400, align: Align::Left, color: icon_color, wrap: false },
                );
            }
        }
    }

    fn paint_tab_strip(&self, p: &mut Painter, w: f32, h: f32, pal: &Palette, skin: &Skin) {
        let clip_right = (w - CAPTION_W - TAB_ZONE_CAPTION_GAP).max(TAB_START);
        let clip_rect = rect(0.0, 0.0, clip_right, HEADER.min(h));
        p.clip(clip_rect);

        // Draw Layer1 elevated canvas background for the tab strip area (merges into toolbar)
        let tab_strip_bg = rect(0.0, 0.0, clip_right, HEADER);
        p.fill(tab_strip_bg, 10.0, skin.layer1); // 10dp top-left radius

        // App icon (16x16) at left
        let icon_y = (HEADER - APP_ICON_SIZE) / 2.0;
        p.icon(g::FOLDER_FILLED, rect(APP_ICON_X, icon_y, APP_ICON_SIZE, APP_ICON_SIZE), 16.0, skin.folder_icon);

        let active = self.workspace.active_pane().active;
        for tab_box in self.tab_boxes(w) {
            let tab = &self.workspace.active_pane().tabs[tab_box.index];
            let is_active = tab_box.index == active;
            let hot = self.hover.is_some_and(|(mx, my)| tab_box.rect.contains(mx, my));
            let r = tab_box.rect;

            // Connected tabs: rounded top shoulders (10dp), merge into Layer1 surface
            let tab_radius = 10.0;
            let tab_bg = rect(r.x, r.y, r.w, r.h);

            if is_active {
                // Active tab: elevated Layer1 surface with specular rim
                p.fill(tab_bg, tab_radius, skin.layer1);
                p.stroke(tab_bg, tab_radius, 1.0, skin.border);
            } else if hot {
                // Hover pill
                let hover_rect = rect(r.x + 2.0, r.y + 2.0, r.w - 4.0, r.h - 4.0);
                p.fill(hover_rect, 8.0, skin.hover);
            }

            let title_color = if is_active {
                if self.high_contrast {
                    pal.on_accent
                } else {
                    pal.text
                }
            } else if hot {
                pal.text
            } else if self.high_contrast {
                pal.dim
            } else {
                pal.dim.alpha(0.84)
            };

            let mut text_x = r.x + 16.0;
            if tab.pinned {
                let pin_area = rect(r.x + 12.0, r.y + (r.h - 14.0) / 2.0, 14.0, 14.0);
                let pin_color = if is_active && self.high_contrast { pal.on_accent } else { pal.accent.alpha(0.92) };
                p.icon(g::PIN, pin_area, 9.0, pin_color);
                text_x = r.x + 30.0;
            }

            // Close button: hidden on pinned tabs
            let close_reserve = if tab.pinned { 12.0 } else { 36.0 };
            let max_w = (r.x + r.w - close_reserve - text_x).max(0.0);
            let label = fit_text(p, &tab.title, 12.5, if is_active { 600 } else { 450 }, max_w);
            p.text(&label, rect(text_x, r.y, max_w, r.h), TextStyle { size: 12.5, weight: if is_active { 600 } else { 450 }, align: Align::Left, color: title_color, wrap: false });

            // Active indicator: subtle accent line at bottom
            if is_active {
                let bar_w = (r.w - 32.0).max(0.0);
                p.fill(rect(r.x + 16.0, r.y + r.h - 2.0, bar_w, 2.0), 1.0, if self.high_contrast { pal.on_accent } else { pal.accent });
            }

            // Close button (hidden on pinned tabs)
            if !tab.pinned && (is_active || hot) {
                let c = tab_box.close;
                let close_hot = self.hover.is_some_and(|(mx, my)| c.contains(mx, my));
                if close_hot {
                    let hover_fill = if self.high_contrast {
                        pal.on_accent.alpha(0.22)
                    } else if pal.dark {
                        rgb(0xFFFFFF).alpha(0.12)
                    } else {
                        rgb(0x000000).alpha(0.08)
                    };
                    p.fill(c, 5.0, hover_fill);
                }
                let close_color = if close_hot {
                    if self.high_contrast {
                        pal.on_accent
                    } else {
                        pal.text
                    }
                } else if self.high_contrast {
                    pal.on_accent.alpha(0.82)
                } else if is_active {
                    pal.dim
                } else {
                    pal.dim.alpha(0.75)
                };
                p.text("×", rect(c.x, c.y - 1.0, c.w, c.h), TextStyle { size: 14.0, weight: 500, align: Align::Center, color: close_color, wrap: false });
            }

            // Focus ring for keyboard navigation
            if is_active && self.focus_visible && !self.high_contrast {
                let focus_rect = rect(r.x + 2.0, r.y + 2.0, r.w - 4.0, r.h - 4.0);
                p.stroke(focus_rect, 8.0, 2.0, pal.accent);
            }
        }

        // + button (new tab)
        let plus = self.tab_plus_rect(w);
        let plus_hot = self.hover.is_some_and(|(mx, my)| plus.contains(mx, my));
        let plus_bg = if plus_hot { skin.hover } else { skin.layer2 };
        p.fill(plus, 8.0, plus_bg);
        p.stroke(plus, 8.0, 1.0, if plus_hot { skin.border } else { skin.line });
        p.text("+", plus, TextStyle { size: 18.0, weight: 600, align: Align::Center, color: if plus_hot { pal.text } else { pal.dim }, wrap: false });

        // Focus ring for + button
        if plus_hot && self.focus_visible && !self.high_contrast {
            p.stroke(plus, 8.0, 2.0, pal.accent);
        }

        p.unclip();
    }

    fn paint_split(&self, p: &mut Painter, w: f32, h: f32, sidebar: f32, pal: &Palette, skin: &Skin) {
        let top = self.bars_top();
        let area = rect(sidebar, top, (w - sidebar).max(0.0), (h - STATUS - top).max(0.0));
        if area.w < 160.0 || area.h < 100.0 {
            return;
        }
        // Opaque split canvas: the detail table painted underneath must never ghost through.
        let split_bg = if self.high_contrast {
            pal.card
        } else if pal.dark {
            rgb(0x121418)
        } else {
            rgb(0xFAFAFB)
        };
        p.fill(area, 0.0, split_bg);
        p.clip(area);
        let divider_x = area.x + area.w * 0.5;
        let gap = 6.0;
        let pane_w = (area.w * 0.5 - gap).max(0.0);
        let left = rect(area.x, area.y, pane_w, area.h);
        let right = rect(divider_x + gap, area.y, pane_w, area.h);
        let active = self.workspace.active_pane_index();
        let left_selected = self.selected_paths().first().cloned();
        let right_selected = self.workspace.pane(1).and_then(|pane| pane.selection.first()).cloned();
        self.paint_split_pane(p, left, 0, active, self.browser.folder(), self.browser.entries(), left_selected.as_deref(), pal, skin);
        self.paint_split_pane(p, right, 1, active, &self.split_path, &self.split_entries, right_selected.as_deref(), pal, skin);

        p.fill(rect(divider_x - 0.5, area.y + 8.0, 1.0, (area.h - 16.0).max(0.0)), 0.0, if self.high_contrast { pal.line } else { pal.text.alpha(0.14) });
        if let Some((mx, my)) = self.hover {
            if (mx - divider_x).abs() <= 4.0 && my >= area.y && my <= area.y + area.h {
                p.fill(rect(divider_x - 1.5, area.y + 14.0, 3.0, (area.h - 28.0).max(0.0)), 1.5, pal.accent.alpha(0.42));
                p.fill(rect(divider_x - 1.0, area.y + 14.0, 1.0, (area.h - 28.0).max(0.0)), 0.0, pal.accent.alpha(0.80));
            }
        }
        p.unclip();
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_split_pane(&self, p: &mut Painter, pane: Rect, index: usize, active_pane: usize, path: &Path, entries: &[Entry], selected: Option<&Path>, pal: &Palette, skin: &Skin) {
        if pane.w < 80.0 {
            return;
        }
        let active = index == active_pane;
        if self.drop_highlight.as_deref() == Some(path) {
            p.stroke(rect(pane.x + 2.0, pane.y + 2.0, (pane.w - 4.0).max(0.0), (pane.h - 4.0).max(0.0)), 5.0, 2.0, pal.accent);
        }
        if active {
            // Single integrated 2px accent hairline attached to the active pane's top edge.
            p.fill(rect(pane.x + 10.0, pane.y, (pane.w - 20.0).max(0.0), 2.0), 1.0, if self.high_contrast { pal.accent } else { pal.accent.alpha(0.86) });
        }
        let header = rect(pane.x + 12.0, pane.y + 8.0, (pane.w - 24.0).max(0.0), 30.0);
        let crumb = breadcrumb_label(path);
        let path_text = fit_text(p, &crumb, 12.5, if active { 600 } else { 450 }, header.w);
        p.text(&path_text, header, TextStyle { size: 12.5, weight: if active { 600 } else { 450 }, align: Align::Left, color: if active { pal.text } else { pal.dim }, wrap: false });
        p.fill(rect(pane.x + 10.0, pane.y + 42.0, (pane.w - 20.0).max(0.0), 1.0), 0.0, skin.line);

        let col_y = pane.y + 52.0;
        let left = pane.x + 12.0;
        let total = (pane.w - 24.0).max(0.0);
        let size_w = 58.0;
        let modified_w = if pane.w < 360.0 { 84.0 } else { 96.0 };
        let gutter = 16.0;
        let column_gap = 14.0;
        let name_w = (total - size_w - modified_w - gutter - column_gap - 22.0).max(60.0);
        let size_x = left + 24.0 + name_w + gutter;
        let modified_x = size_x + size_w + column_gap;
        let header_color = if self.high_contrast { pal.dim } else { pal.dim.alpha(0.80) };
        p.text(&tr("Name").to_uppercase(), rect(left + 24.0, col_y, name_w, 22.0), TextStyle { size: 10.5, weight: 600, align: Align::Left, color: header_color, wrap: false });
        p.text(&tr("Size").to_uppercase(), rect(size_x, col_y, size_w, 22.0), TextStyle { size: 10.5, weight: 600, align: Align::Right, color: header_color, wrap: false });
        p.text(&tr("Modified").to_uppercase(), rect(modified_x, col_y, modified_w, 22.0), TextStyle { size: 10.5, weight: 600, align: Align::Left, color: header_color, wrap: false });
        p.fill(rect(pane.x + 10.0, col_y + 23.0, (pane.w - 20.0).max(0.0), 1.0), 0.0, skin.line);

        let rows_y = col_y + 26.0;
        let available_rows = (((pane.y + pane.h - rows_y - 6.0).max(0.0)) / ROW_H).floor() as usize;
        let visible: Vec<&Entry> = entries.iter().filter(|e| self.show_hidden || !e.hidden).take(available_rows).collect();
        for (line, entry) in visible.iter().enumerate() {
            let y = rows_y + line as f32 * ROW_H;
            let row = rect(pane.x + 7.0, y + 1.0, (pane.w - 14.0).max(0.0), ROW_H - 2.0);
            let is_selected = selected.is_some_and(|s| s == entry.path.as_path());
            let is_hover = self.hover.is_some_and(|(mx, my)| row.contains(mx, my));
            if is_selected {
                if active {
                    p.fill(row, 6.0, if self.high_contrast { pal.accent } else { skin.selected });
                    p.fill(rect(row.x + 3.0, y + 8.0, 3.0, ROW_H - 16.0), 1.5, if self.high_contrast { pal.on_accent } else { pal.accent });
                } else {
                    let (fill, marker) = if self.high_contrast {
                        (pal.raised, pal.line)
                    } else if pal.dark {
                        (rgb(0x2B2E34), rgb(0x8B919C))
                    } else {
                        (rgb(0xE8E9EC), rgb(0x7D838D))
                    };
                    p.fill(row, 6.0, fill);
                    p.fill(rect(row.x + 3.0, y + 8.0, 3.0, ROW_H - 16.0), 1.5, marker);
                }
            } else if is_hover {
                p.fill(row, 6.0, if self.high_contrast { pal.raised } else { skin.hover });
            }
            let on_selected = is_selected && self.high_contrast && active;
            let text_color = if on_selected {
                pal.on_accent
            } else if is_selected {
                pal.text
            } else {
                pal.text.alpha(0.94)
            };
            let secondary = if on_selected { pal.on_accent } else { pal.dim };
            let kind = semantic::icon_kind(entry);
            let (icon_color, ink) = icon_colors(kind, skin, pal, on_selected, self.high_contrast);
            semantic::paint_icon(p, kind, rect(pane.x + 17.0, y + 8.0, 18.0, 18.0), icon_color, ink);
            let name = fit_text(p, &entry.name, 12.0, if is_selected { 600 } else { 400 }, name_w);
            p.text(&name, rect(left + 24.0, y, name_w, ROW_H), TextStyle { size: 12.0, weight: if is_selected { 600 } else { 400 }, align: Align::Left, color: text_color, wrap: false });
            p.text(&size_text(entry), rect(size_x, y, size_w - 10.0, ROW_H), TextStyle { size: 11.0, weight: 400, align: Align::Right, color: secondary, wrap: false });
            p.text(&modified_text(entry.modified, self.utc_times), rect(modified_x, y, modified_w, ROW_H), TextStyle { size: 11.0, weight: 400, align: Align::Left, color: secondary, wrap: false });
        }
        if visible.is_empty() {
            p.text(tr("This folder is empty"), rect(left, rows_y + 24.0, (pane.w - 28.0).max(0.0), 26.0), TextStyle { size: 12.5, weight: 400, align: Align::Left, color: pal.dim, wrap: false });
        }
    }

    fn paint_palette(&self, p: &mut Painter, w: f32, h: f32, pal: &Palette, skin: &Skin) {
        let Some(palette) = &self.palette else {
            return;
        };
        let rows = palette.matches.len().clamp(1, 6);
        let card = Self::palette_card_rect(w, h, rows);
        p.fill(
            rect(0.0, 0.0, w, h),
            0.0,
            black_alpha(if self.high_contrast {
                0.58
            } else if pal.dark {
                0.44
            } else {
                0.30
            }),
        );
        if !self.high_contrast {
            p.fill(rect(card.x, card.y + 18.0, card.w, card.h), 18.0, black_alpha(0.28));
            p.fill(rect(card.x, card.y + 10.0, card.w, card.h), 18.0, black_alpha(0.16));
        }
        let surface = if self.high_contrast {
            pal.card
        } else if pal.dark {
            rgb(0x1C1F26)
        } else {
            rgb(0xFEFEFF)
        };
        p.fill(card, 18.0, surface);
        p.stroke(
            card,
            18.0,
            1.0,
            if self.high_contrast {
                pal.line
            } else if pal.dark {
                rgb(0xFFFFFF).alpha(0.13)
            } else {
                rgb(0x000000).alpha(0.10)
            },
        );

        let search = rect(card.x + 18.0, card.y + 14.0, card.w - 36.0, 48.0);
        p.fill(search, 12.0, if self.high_contrast { pal.card } else { skin.layer2 });
        p.stroke(search, 12.0, 1.0, if self.high_contrast { pal.line } else { skin.border });
        p.icon(g::SEARCH, rect(search.x + 14.0, search.y, 20.0, search.h), 15.0, pal.dim);
        if palette.query.is_empty() {
            p.text(tr("Search commands…"), rect(search.x + 44.0, search.y, search.w - 98.0, search.h), TextStyle { size: 15.0, weight: 450, align: Align::Left, color: pal.dim, wrap: false });
        } else {
            p.text(&palette.query, rect(search.x + 44.0, search.y, search.w - 98.0, search.h), TextStyle { size: 15.0, weight: 500, align: Align::Left, color: pal.text, wrap: false });
        }
        paint_keycap(p, rect(search.x + search.w - 46.0, search.y + 14.0, 34.0, 22.0), "Esc", pal.dim, pal, self.high_contrast);

        let focused_spec = palette.matches.get(palette.focus).and_then(|m| self.registry.get(m.command));
        let category = focused_spec.map(|spec| tr(spec.category.label()).to_uppercase()).unwrap_or_else(|| tr("Command palette").to_uppercase());
        p.text(
            &category,
            rect(card.x + 24.0, card.y + 70.0, card.w - 48.0, 20.0),
            TextStyle { size: 10.5, weight: 600, align: Align::Left, color: if self.high_contrast { pal.dim } else { pal.dim.alpha(0.82) }, wrap: false },
        );

        if palette.matches.is_empty() {
            p.text(tr("No matches"), rect(card.x + 24.0, card.y + 102.0, card.w - 48.0, 36.0), TextStyle { size: 13.0, weight: 400, align: Align::Left, color: pal.dim, wrap: false });
            return;
        }
        let list_y = card.y + 92.0;
        for (index, matched) in palette.matches.iter().take(6).enumerate() {
            let Some(spec) = self.registry.get(matched.command) else {
                continue;
            };
            let row = rect(card.x + 10.0, list_y + index as f32 * 46.0, card.w - 20.0, 42.0);
            let focused = index == palette.focus;
            if focused {
                let fill = if self.high_contrast {
                    pal.accent
                } else if pal.dark {
                    pal.accent.alpha(0.18)
                } else {
                    pal.accent.alpha(0.11)
                };
                p.fill(row, 9.0, fill);
                p.stroke(row, 9.0, 1.0, if self.high_contrast { pal.on_accent } else { pal.accent.alpha(if pal.dark { 0.30 } else { 0.22 }) });
                p.fill(rect(row.x + 3.0, row.y + 12.0, 3.0, row.h - 24.0), 1.5, if self.high_contrast { pal.on_accent } else { pal.accent });
            } else if self.hover.is_some_and(|(mx, my)| row.contains(mx, my)) {
                p.fill(row, 9.0, skin.hover);
            }
            let label = self.palette_label(spec.label);
            let keycap_w = if spec.shortcut.is_empty() { 0.0 } else { (p.measure(spec.shortcut, 10.5, 500).max(0.0) + 18.0).min(96.0) };
            let label_w = (row.w - 28.0 - if keycap_w > 0.0 { keycap_w + 14.0 } else { 0.0 }).max(0.0);
            let base = if focused && self.high_contrast { pal.on_accent } else { pal.text };
            let accent = if focused && self.high_contrast {
                pal.on_accent
            } else if focused {
                if pal.dark {
                    rgb(0xB4D3FF)
                } else {
                    rgb(0x1F5FDB)
                }
            } else if pal.dark {
                rgb(0x7CC4FA)
            } else {
                pal.accent
            };
            draw_highlighted(p, label, &matched.positions, rect(row.x + 16.0, row.y, label_w, row.h), 13.0, if focused { 600 } else { 500 }, base, accent);
            if !spec.shortcut.is_empty() {
                let x = row.x + row.w - 12.0 - keycap_w;
                paint_keycap(p, rect(x, row.y + 9.0, keycap_w, 24.0), spec.shortcut, if focused && self.high_contrast { pal.on_accent } else { pal.dim }, pal, self.high_contrast);
            }
        }
    }
}

fn breadcrumb_label(path: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => {
                let mut text = prefix.as_os_str().to_string_lossy().to_string();
                if !text.ends_with('\\') {
                    text.push('\\');
                }
                parts.push(text);
            }
            std::path::Component::RootDir => {
                if let Some(last) = parts.last_mut() {
                    if !last.ends_with('\\') {
                        last.push('\\');
                    }
                } else {
                    parts.push("\\".into());
                }
            }
            std::path::Component::ParentDir => parts.push("..".into()),
            std::path::Component::Normal(name) => parts.push(name.to_string_lossy().to_string()),
            std::path::Component::CurDir => {}
        }
    }
    if parts.is_empty() {
        path.display().to_string()
    } else {
        parts.join(" › ")
    }
}

fn text_message(p: &Painter, msg: &str, sidebar: f32, top: f32, w: f32, _h: f32, pal: &Palette) {
    let area = rect(sidebar + 22.0, top + 44.0, (w - sidebar - 44.0).max(0.0), 28.0);
    p.text(msg, area, TextStyle { size: 14.0, weight: 400, align: Align::Left, color: pal.dim, wrap: false });
}

/// Marks that continue the preceding base cluster. A line break before one of these splits a
/// consonant/vowel or emoji sequence; viramas also bind the following consonant into a cluster.
fn is_extending(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5 | 0x05C7
        | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06DC | 0x06DF..=0x06E4 | 0x06E7..=0x06E8 | 0x06EA..=0x06ED
        | 0x0711 | 0x0730..=0x074A | 0x07A6..=0x07B0 | 0x07EB..=0x07F3 | 0x0816..=0x0819 | 0x081B..=0x0823 | 0x0825..=0x0827
        | 0x0829..=0x082D | 0x0859..=0x085B | 0x08D3..=0x08E1 | 0x08E3..=0x0902 | 0x093A | 0x093C | 0x0941..=0x0948 | 0x094D
        | 0x0951..=0x0957 | 0x0962..=0x0963 | 0x0981..=0x0983 | 0x09BC | 0x09BE..=0x09C4 | 0x09C7..=0x09C8 | 0x09CB..=0x09CD | 0x09D7 | 0x09E2..=0x09E3 | 0x09FE
        | 0x0A01..=0x0A02 | 0x0A3C | 0x0A41..=0x0A42 | 0x0A47..=0x0A48 | 0x0A4B..=0x0A4D | 0x0A51 | 0x0A70..=0x0A71 | 0x0A75
        | 0x0A81..=0x0A82 | 0x0ABC | 0x0AC1..=0x0AC5 | 0x0AC7..=0x0AC8 | 0x0ACD | 0x0AE2..=0x0AE3 | 0x0AFA..=0x0AFF
        | 0x0B01 | 0x0B3C | 0x0B3F | 0x0B41..=0x0B44 | 0x0B4D | 0x0B56 | 0x0B62..=0x0B63 | 0x0B82 | 0x0BC0 | 0x0BCD
        | 0x0C00 | 0x0C04 | 0x0C3E..=0x0C40 | 0x0C46..=0x0C48 | 0x0C4A..=0x0C4D | 0x0C55..=0x0C56 | 0x0C62..=0x0C63
        | 0x0C81 | 0x0CBC | 0x0CBF | 0x0CC6 | 0x0CCC..=0x0CCD | 0x0CE2..=0x0CE3 | 0x0D00..=0x0D01 | 0x0D3B..=0x0D3C
        | 0x0D41..=0x0D44 | 0x0D4D | 0x0D62..=0x0D63 | 0x0D81 | 0x0DCA | 0x0DD2..=0x0DD4 | 0x0DD6 | 0x0E31 | 0x0E34..=0x0E3A
        | 0x0E47..=0x0E4E | 0x0EB1 | 0x0EB4..=0x0EBC | 0x0EC8..=0x0ECD | 0x0F18..=0x0F19 | 0x0F35 | 0x0F37 | 0x0F39
        | 0x0F71..=0x0F7E | 0x0F80..=0x0F84 | 0x0F86..=0x0F87 | 0x0F8D..=0x0F97 | 0x0F99..=0x0FBC | 0x0FC6
        | 0x102D..=0x1030 | 0x1032..=0x1037 | 0x1039..=0x103A | 0x103D..=0x103E | 0x1058..=0x1059 | 0x105E..=0x1060
        | 0x1071..=0x1074 | 0x1082 | 0x1085..=0x1086 | 0x108D | 0x109D | 0x135D..=0x135F | 0x1712..=0x1714 | 0x1732..=0x1734
        | 0x1752..=0x1753 | 0x1772..=0x1773 | 0x17B4..=0x17B5 | 0x17B7..=0x17BD | 0x17C6 | 0x17C9..=0x17D3 | 0x17DD
        | 0x180B..=0x180D | 0x1885..=0x1886 | 0x18A9 | 0x1920..=0x1922 | 0x1927..=0x1928 | 0x1932 | 0x1939..=0x193B
        | 0x1A17..=0x1A18 | 0x1A1B | 0x1A56 | 0x1A58..=0x1A5E | 0x1A60 | 0x1A62 | 0x1A65..=0x1A6C | 0x1A73..=0x1A7C | 0x1A7F
        | 0x1AB0..=0x1AFF | 0x1B00..=0x1B03 | 0x1B34 | 0x1B36..=0x1B3A | 0x1B3C | 0x1B42 | 0x1B6B..=0x1B73 | 0x1B80..=0x1B81
        | 0x1BA2..=0x1BA5 | 0x1BA8..=0x1BA9 | 0x1BAB..=0x1BAD | 0x1BE6 | 0x1BE8..=0x1BE9 | 0x1BED | 0x1BEF..=0x1BF1
        | 0x1C2C..=0x1C33 | 0x1C36..=0x1C37 | 0x1CD0..=0x1CD2 | 0x1CD4..=0x1CE0 | 0x1CE2..=0x1CE8 | 0x1CED | 0x1CF4
        | 0x1CF8..=0x1CF9 | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0x2CEF..=0x2CF1 | 0x2D7F | 0x2DE0..=0x2DFF | 0x302A..=0x302D
        | 0x3099..=0x309A | 0xA66F..=0xA672 | 0xA674..=0xA67D | 0xA69E..=0xA69F | 0xA6F0..=0xA6F1 | 0xA802 | 0xA806 | 0xA80B
        | 0xA825..=0xA826 | 0xA8C4..=0xA8C5 | 0xA8E0..=0xA8F1 | 0xA926..=0xA92D | 0xA947..=0xA951 | 0xA980..=0xA982 | 0xA9B3
        | 0xA9B6..=0xA9B9 | 0xA9BC..=0xA9BD | 0xA9C0 | 0xA9E5 | 0xAA29..=0xAA2E | 0xAA31..=0xAA32 | 0xAA35..=0xAA36 | 0xAA43
        | 0xAA4C | 0xAA7C | 0xAAB0 | 0xAAB2..=0xAAB4 | 0xAAB7..=0xAAB8 | 0xAABE..=0xAABF | 0xAAC1 | 0xAAEC..=0xAAED | 0xAAF6
        | 0xABE5 | 0xABE8 | 0xABED | 0xFB1E | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F | 0x101FD | 0x102E0 | 0x10376..=0x1037A
        | 0x10A01..=0x10A03 | 0x10A05..=0x10A06 | 0x10A0C..=0x10A0F | 0x10A38..=0x10A3A | 0x10A3F | 0x10AE5..=0x10AE6
        | 0x10D24..=0x10D27 | 0x10EAB..=0x10EAC | 0x10F46..=0x10F50 | 0x11001 | 0x11038..=0x11046 | 0x1107F..=0x11081
        | 0x110B3..=0x110B6 | 0x110B9..=0x110BA | 0x11100..=0x11102 | 0x11127..=0x1112B | 0x1112D..=0x11134 | 0x11173
        | 0x11180..=0x11181 | 0x111B6..=0x111BE | 0x111C9..=0x111CC | 0x111CF | 0x1122F..=0x11231 | 0x11234 | 0x11236..=0x11237
        | 0x1123E | 0x112DF | 0x112E3..=0x112EA | 0x11300..=0x11301 | 0x1133B..=0x1133C | 0x11340 | 0x11366..=0x1136C
        | 0x11370..=0x11374 | 0x11438..=0x1143F | 0x11442..=0x11444 | 0x11446 | 0x1145E | 0x114B3..=0x114B8 | 0x114BA
        | 0x114BF..=0x114C0 | 0x114C2..=0x114C3 | 0x115B2..=0x115B5 | 0x115BC..=0x115BD | 0x115BF..=0x115C0 | 0x115DC..=0x115DD
        | 0x11633..=0x1163A | 0x1163D | 0x1163F..=0x11640 | 0x116AB | 0x116AD | 0x116B0..=0x116B5 | 0x116B7 | 0x1171D..=0x1171F
        | 0x11722..=0x11725 | 0x11727..=0x1172B | 0x1182F..=0x11837 | 0x11839..=0x1183A | 0x1193B..=0x1193C | 0x1193E | 0x11943
        | 0x119D4..=0x119D7 | 0x119DA..=0x119DB | 0x119E0 | 0x11A01..=0x11A0A | 0x11A33..=0x11A38 | 0x11A3B..=0x11A3E
        | 0x11A47 | 0x11A51..=0x11A56 | 0x11A59..=0x11A5B | 0x11A8A..=0x11A96 | 0x11A98..=0x11A99 | 0x11C30..=0x11C36
        | 0x11C38..=0x11C3D | 0x11C3F | 0x11C92..=0x11CA7 | 0x11CAA..=0x11CB0 | 0x11CB2..=0x11CB3 | 0x11CB5..=0x11CB6
        | 0x11D31..=0x11D36 | 0x11D3A | 0x11D3C..=0x11D3D | 0x11D3F..=0x11D45 | 0x11D47 | 0x11D90..=0x11D91 | 0x11D95
        | 0x11D97 | 0x11EF3..=0x11EF4 | 0x11F00..=0x11F01 | 0x11F36..=0x11F3A | 0x11F40 | 0x11F42 | 0x1D167..=0x1D169
        | 0x1D17B..=0x1D182 | 0x1D185..=0x1D18B | 0x1D1AA..=0x1D1AD | 0x1D242..=0x1D244 | 0x1DA00..=0x1DA36
        | 0x1DA3B..=0x1DA6C | 0x1DA75 | 0x1DA84 | 0x1DA9B..=0x1DA9F | 0x1DAA1..=0x1DAAF | 0x1E000..=0x1E006
        | 0x1E008..=0x1E018 | 0x1E01B..=0x1E021 | 0x1E023..=0x1E024 | 0x1E026..=0x1E02A | 0x1E130..=0x1E136 | 0x1E2EC..=0x1E2EF
        | 0x1E8D0..=0x1E8D6 | 0x1E944..=0x1E94A | 0xE0100..=0xE01EF | 0x200D | 0x1F3FB..=0x1F3FF)
}

fn is_virama(c: char) -> bool {
    matches!(
        c as u32,
        0x094D
            | 0x09CD
            | 0x0A4D
            | 0x0ACD
            | 0x0B4D
            | 0x0BCD
            | 0x0C4D
            | 0x0CCD
            | 0x0D3B
            | 0x0D3C
            | 0x0D4D
            | 0x0DCA
            | 0x0E3A
            | 0x0EBA
            | 0x0F84
            | 0x1039
            | 0x103A
            | 0x1714
            | 0x1734
            | 0x17D2
            | 0x1A60
            | 0x1B44
            | 0x1BAA
            | 0x1BF2
            | 0x1BF3
            | 0xA806
            | 0xA8C4
            | 0xA953
            | 0xA9C0
            | 0xAAF6
            | 0xABED
            | 0x10A3F
            | 0x11046
            | 0x1107F
            | 0x110B9
            | 0x11133
            | 0x111C0
            | 0x11235
            | 0x112EA
            | 0x1134D
            | 0x11442
            | 0x114C2
            | 0x115BF
            | 0x1163F
            | 0x116B6
            | 0x1172B
            | 0x11839
            | 0x1193D
            | 0x1193E
            | 0x119E0
            | 0x11A34
            | 0x11A47
            | 0x11A99
            | 0x11C3F
            | 0x11D44
            | 0x11D45
            | 0x11D97
            | 0x11F41
            | 0x11F42
    )
}

fn cluster_starts(chars: &[char]) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (i, ch) in chars.iter().enumerate().skip(1) {
        let prev = chars[i - 1];
        if !is_extending(*ch) && !is_virama(prev) && prev != '\u{200D}' {
            starts.push(i);
        }
    }
    starts
}

/// Measured two-line clamp for a tile caption: line one uses as much as fits, line two has the
/// single trailing ellipsis. Breaks only at cluster boundaries and prefers a word boundary.
fn grid_two_lines(p: &Painter, name: &str, max_width: f32) -> (String, String) {
    if p.measure(name, 12.0, 500) <= max_width {
        return (name.to_string(), String::new());
    }
    let chars: Vec<char> = name.chars().collect();
    let starts = cluster_starts(&chars);
    let mut split = starts.get(1).copied().unwrap_or(chars.len());
    for &at in starts.iter().skip(1) {
        let prefix: String = chars[..at].iter().collect();
        if p.measure(&prefix, 12.0, 500) <= max_width {
            split = at;
        } else {
            break;
        }
    }
    if let Some(space) = chars.iter().enumerate().take(split).rev().find(|(_, c)| c.is_whitespace()).map(|(i, _)| i) {
        if space > 0 {
            split = space;
        }
    }
    let first: String = chars[..split].iter().collect::<String>().trim_end().to_string();
    let rest: String = chars[split..].iter().collect::<String>().trim_start().to_string();
    (first, fit_text(p, &rest, 11.5, 400, max_width))
}

fn fit_text(p: &Painter, text: &str, size: f32, weight: u16, max_width: f32) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    if p.measure(text, size, weight) <= max_width {
        return text.to_owned();
    }
    let ellipsis = "…";
    if p.measure(ellipsis, size, weight) > max_width {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    let starts = cluster_starts(&chars);
    let mut out = String::new();
    for (index, &start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(chars.len());
        let candidate: String = chars[start..end].iter().collect();
        let mut trial = out.clone();
        trial.push_str(&candidate);
        trial.push('…');
        if p.measure(&trial, size, weight) > max_width {
            break;
        }
        out.push_str(&candidate);
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out.push('…');
    out
}

fn paint_keycap(p: &mut Painter, area: Rect, label: &str, color: Color, pal: &Palette, high_contrast: bool) {
    let fill = if high_contrast {
        pal.card
    } else if pal.dark {
        rgb(0xFFFFFF).alpha(0.06)
    } else {
        rgb(0x000000).alpha(0.045)
    };
    p.fill(area, 6.0, fill);
    p.stroke(
        area,
        6.0,
        1.0,
        if high_contrast {
            pal.line
        } else if pal.dark {
            rgb(0xFFFFFF).alpha(0.10)
        } else {
            rgb(0x000000).alpha(0.09)
        },
    );
    p.text(label, area, TextStyle { size: 10.5, weight: 500, align: Align::Center, color, wrap: false });
}

#[allow(clippy::too_many_arguments)]
fn draw_highlighted_fitted(p: &mut Painter, text: &str, positions: &[usize], area: Rect, size: f32, weight: u16, base: Color, accent: Color) {
    let fitted = fit_text(p, text, size, weight, area.w);
    if fitted == text {
        draw_highlighted(p, text, positions, area, size, weight, base, accent);
    } else {
        let keep = fitted.chars().count().saturating_sub(1);
        let clipped: Vec<usize> = positions.iter().copied().filter(|&i| i < keep).collect();
        draw_highlighted(p, &fitted, &clipped, area, size, weight, base, accent);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_highlighted(p: &mut Painter, text: &str, positions: &[usize], area: Rect, size: f32, weight: u16, base: Color, accent: Color) {
    if positions.is_empty() || text.is_empty() {
        p.text(text, area, TextStyle { size, weight, align: Align::Left, color: base, wrap: false });
        return;
    }
    let mut sorted = positions.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let chars: Vec<char> = text.chars().collect();
    if sorted.iter().any(|&pos| pos >= chars.len()) {
        p.text(text, area, TextStyle { size, weight, align: Align::Left, color: base, wrap: false });
        return;
    }
    // Split into plain/matched runs only where glyph shaping stays intact. ASCII and most
    // Bengali matches (query on a whole word) take this path; an unsafe boundary (e.g. in the
    // middle of a conjunct) falls back to a single shaped run plus an underline.
    let mut highlighted_flags = vec![false; chars.len()];
    for &pos in &sorted {
        highlighted_flags[pos] = true;
    }
    // Extend a match across following combining marks (e.g. ট্যাব + ে in ট্যাবের) so the accent
    // run ends at a legal shaping boundary.
    for index in 0..chars.len() {
        if highlighted_flags[index] {
            let mut next = index + 1;
            while next < chars.len() && bengali_combining(chars[next]) {
                highlighted_flags[next] = true;
                next += 1;
            }
        }
    }
    let mut segments: Vec<(usize, usize, bool)> = Vec::new();
    let mut start = 0usize;
    let mut current = highlighted_flags[0];
    for (index, &highlighted) in highlighted_flags.iter().enumerate().skip(1) {
        if highlighted != current {
            segments.push((start, index, current));
            start = index;
            current = highlighted;
        }
    }
    segments.push((start, chars.len(), current));
    let safe = segments.iter().all(|&(from, to, _)| grapheme_boundary_safe(&chars, from) && grapheme_boundary_safe(&chars, to));
    if safe {
        p.clip(area);
        let mut x = area.x;
        for (from, to, highlighted) in segments {
            if from >= to {
                continue;
            }
            let segment: String = chars[from..to].iter().collect();
            let width = p.measure(&segment, size, weight);
            p.text(&segment, rect(x, area.y, width.max(0.0), area.h), TextStyle { size, weight, align: Align::Left, color: if highlighted { accent } else { base }, wrap: false });
            x += width;
        }
        p.unclip();
        return;
    }
    p.text(text, area, TextStyle { size, weight, align: Align::Left, color: base, wrap: false });
    let first = sorted[0];
    let last = *sorted.last().unwrap_or(&first);
    let prefix: String = chars[..first].iter().collect();
    let matched: String = chars[first..=last].iter().collect();
    let prefix_w = p.measure(&prefix, size, weight);
    let matched_w = p.measure(&matched, size, weight);
    let underline_w = matched_w.min((area.w - prefix_w).max(0.0));
    if underline_w > 0.0 {
        p.fill(rect(area.x + prefix_w, area.y + area.h * 0.72, underline_w, 2.0), 1.0, accent.alpha(0.72));
    }
}

fn grapheme_boundary_safe(chars: &[char], index: usize) -> bool {
    if index == 0 || index >= chars.len() {
        return true;
    }
    // Safe before a new base letter, unsafe before a combining mark or after a virama
    // (which joins the following consonant into the preceding cluster).
    !bengali_combining(chars[index]) && chars[index - 1] != '\u{09CD}'
}

/// Bengali vowel signs, virama, nukta, anusvara/candrabindu and length marks must stay attached
/// to their consonant cluster so DirectWrite shapes the conjunct correctly.
fn bengali_combining(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0981..=0x0983 | 0x09BC | 0x09BE..=0x09C4 | 0x09C7..=0x09C8 | 0x09CB..=0x09CE | 0x09D7 | 0x09E2..=0x09E3 | 0x09FE
    )
}

fn black_alpha(alpha: f32) -> smooth_core::color::Color {
    smooth_core::color::Color::BLACK.alpha(alpha)
}

#[derive(Clone, Copy)]
struct Skin {
    // 3-tier Fluent 2 semantic layers
    layer0: Color, // glass chrome / sidebar
    layer1: Color, // elevated rounded chrome / cards
    canvas: Color, // content canvas under live host backdrop
    layer2: Color, // recessed wells / cards
    // Additional semantic tokens
    line: Color,     // hairlines, dividers
    hover: Color,    // hover states
    selected: Color, // selection bg
    border: Color,   // 1px specular rim on Layer1
    folder_icon: Color,
    doc_icon: Color,
    code_icon: Color,
    media_icon: Color,
    close_hover: Color,
    on_close: Color,
    // Accent for drive bars
    accent_amber: Color,
    accent_red: Color,
}

impl Skin {
    fn new(pal: &Palette, high_contrast: bool, glass: bool) -> Self {
        if high_contrast {
            // Opaque fail-closed HC — no alpha, system colours only
            return Skin {
                layer0: pal.card,
                layer1: pal.card,
                canvas: pal.card,
                layer2: pal.card,
                line: pal.line,
                hover: pal.raised,
                selected: pal.accent,
                border: pal.line,
                folder_icon: pal.text,
                doc_icon: pal.text,
                code_icon: pal.text,
                media_icon: pal.text,
                close_hover: pal.accent,
                on_close: pal.on_accent,
                accent_amber: pal.warn,
                accent_red: pal.bad,
            };
        }
        if pal.dark {
            Skin {
                // Layer0: glass chrome/sidebar — 80% opaque dark glass
                layer0: rgb(0x181A1F).alpha(0.80),
                // Layer1: elevated chrome / cards
                layer1: rgb(0x1C1F26).alpha(0.95),
                // Content canvas: translucent over live host backdrop, otherwise nearly opaque
                canvas: rgb(0x1C1F26).alpha(if glass { 0.42 } else { 0.95 }),
                // Layer2: recessed wells/cards
                layer2: rgb(0x0D0F13).alpha(0.60),
                line: rgb(0xFFFFFF).alpha(0.06),
                hover: rgb(0xFFFFFF).alpha(0.08),
                selected: rgb(0xFFFFFF).alpha(0.075),
                border: rgb(0xFFFFFF).alpha(0.12), // specular rim
                folder_icon: rgb(0xE8B84B),
                doc_icon: rgb(0xB9BFC9),
                code_icon: rgb(0x9BB7DA),
                media_icon: rgb(0xA79BEA),
                close_hover: rgb(0xC42B1C),
                on_close: rgb(0xFFFFFF),
                accent_amber: rgb(0xF0A500),
                accent_red: rgb(0xE81123),
            }
        } else {
            Skin {
                // Light theme
                layer0: rgb(0xFFFFFF).alpha(0.86),
                layer1: rgb(0xF3F3F3).alpha(0.98),
                canvas: rgb(0xF3F3F3).alpha(if glass { 0.42 } else { 0.98 }),
                layer2: rgb(0xE8E8E8).alpha(0.70),
                line: rgb(0x000000).alpha(0.06),
                hover: rgb(0x000000).alpha(0.06),
                selected: rgb(0x0060C0).alpha(0.12),
                border: rgb(0x000000).alpha(0.10),
                folder_icon: rgb(0xBF8C00),
                doc_icon: rgb(0x323130),
                code_icon: rgb(0x0060C0),
                media_icon: rgb(0x881798),
                close_hover: rgb(0xA4262C),
                on_close: rgb(0xFFFFFF),
                accent_amber: rgb(0xBF8C00),
                accent_red: rgb(0xA4262C),
            }
        }
    }
}

fn place_glyph(kind: &PlaceKind) -> char {
    match kind {
        PlaceKind::Known(Known::Home) => g::HOME,
        PlaceKind::Known(Known::Desktop) => g::DESKTOP,
        PlaceKind::Known(Known::Downloads) => g::DOWNLOAD,
        PlaceKind::Known(Known::Documents) => g::FILE,
        PlaceKind::Known(Known::Pictures) => g::PICTURE,
        PlaceKind::Drive(_) => g::DISK,
    }
}

fn icon_colors(kind: IconKind, skin: &Skin, pal: &Palette, on_accent: bool, high_contrast: bool) -> (Color, Color) {
    if on_accent {
        return (pal.on_accent, pal.on_accent);
    }
    let tint = if high_contrast {
        pal.text
    } else {
        match kind {
            IconKind::Folder | IconKind::Archive => skin.folder_icon,
            IconKind::Image | IconKind::Audio | IconKind::Video => skin.media_icon,
            IconKind::Code => skin.code_icon,
            _ => skin.doc_icon,
        }
    };
    (tint, if pal.dark { tint.alpha(0.62) } else { tint.alpha(0.72) })
}

struct Columns {
    name_x: f32,
    name_w: f32,
    size_x: f32,
    size_w: f32,
    type_x: f32,
    type_w: f32,
    modified_x: f32,
    modified_w: f32,
}

impl Columns {
    fn new(w: f32, sidebar: f32) -> Self {
        let left = sidebar + 14.0;
        let total = (w - left - 12.0).max(0.0);
        let narrow = w < 760.0;
        let type_w = if narrow { 0.0 } else { 104.0 };
        let modified_w = if narrow { 108.0 } else { 128.0 };
        let size_w = 78.0;
        let gutter = 18.0;
        let name_w = (total - size_w - type_w - modified_w - gutter).max(60.0);
        let size_x = left + name_w + gutter;
        let type_x = size_x + size_w;
        let modified_x = type_x + type_w;
        Columns { name_x: left + 26.0, name_w: name_w - 26.0, size_x, size_w, type_x, type_w, modified_x, modified_w }
    }
}

fn confirm_modal_rect(w: f32, h: f32) -> Rect {
    let width = 420.0_f32.min((w - 32.0).max(280.0));
    let height = 176.0_f32.min((h - 32.0).max(150.0));
    rect((w - width) / 2.0, (h - height) / 2.0, width, height)
}
fn confirm_buttons(w: f32, h: f32) -> (Rect, Rect) {
    let m = confirm_modal_rect(w, h);
    let by = m.y + m.h - 48.0;
    let bw = (m.w - 52.0) / 2.0;
    (rect(m.x + 20.0, by, bw, 34.0), rect(m.x + 32.0 + bw, by, bw, 34.0))
}
fn properties_modal_rect(w: f32, h: f32) -> Rect {
    let width = 430.0_f32.min((w - 32.0).max(280.0));
    let height = 270.0_f32.min((h - 32.0).max(200.0));
    rect((w - width) / 2.0, (h - height) / 2.0, width, height)
}
fn properties_close_rect(w: f32, h: f32) -> Rect {
    let m = properties_modal_rect(w, h);
    rect(m.x + m.w - 42.0, m.y + 8.0, 34.0, 34.0)
}
fn human_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}
fn size_text(entry: &Entry) -> String {
    if entry.folder {
        "—".into()
    } else {
        entry.size.map(human_size).unwrap_or_else(|| "—".into())
    }
}
fn type_text(entry: &Entry) -> String {
    semantic::type_label(entry)
}
fn modified_text(modified: Option<i64>, utc: bool) -> String {
    let Some(raw) = modified else {
        return "—".into();
    };
    let seconds = if utc { raw } else { to_local(raw) };
    let day = Date::of(seconds);
    let minutes = seconds.rem_euclid(86_400) / 60;
    format!("{} {:02}:{:02}", day.key(), minutes / 60, minutes % 60)
}

/// `Row` and `Entry` are both foreign to this crate, so this is a free function rather than a `From` impl.
pub fn entry_from_row(row: Row) -> Entry {
    Entry { name: row.name, path: row.path, folder: row.folder, hidden: row.hidden, size: row.size, modified: row.modified }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smooth_platform::folder::{ListError, Row};
    use std::path::{Path, PathBuf};

    #[test]
    fn entry_from_row_preserves_unicode_path_folder_size_and_modified() {
        let row =
            Row { name: "প্রকল্প".into(), path: PathBuf::from(r"C:\Users\Ada\প্রকল্প & notes"), folder: true, hidden: false, size: None, modified: Some(1_700_000_000) };
        let entry = entry_from_row(row.clone());
        assert_eq!(entry.name, "প্রকল্প");
        assert_eq!(entry.path, row.path);
        assert!(entry.folder);
        assert!(!entry.hidden);
        assert_eq!(entry.size, None);
        assert_eq!(entry.modified, Some(1_700_000_000));
        let file = entry_from_row(Row { name: "নোট.txt".into(), path: PathBuf::from(r"C:\Users\Ada\নোট.txt"), folder: false, hidden: true, size: Some(42), modified: None });
        assert_eq!(file.path, Path::new(r"C:\Users\Ada\নোট.txt"));
        assert!(!file.folder);
        assert!(file.hidden);
        assert_eq!(file.size, Some(42));
        assert_eq!(file.modified, None);
    }

    #[test]
    fn two_views_have_different_sessions() {
        let a = FilesView::fixture();
        let b = FilesView::fixture();
        assert_ne!(a.session(), b.session());
    }

    #[test]
    fn breadcrumb_layout_handles_wide_narrow_two_part_and_tiny_widths() {
        let crumbs: Vec<(String, PathBuf)> = ["C:\\", "Users", "Ada", "Projects", "smooth"].into_iter().map(|label| (label.to_string(), PathBuf::from(label))).collect();
        let widths = [20.0, 34.0, 26.0, 46.0, 42.0];
        let ellipsis = 28.0;
        let wide = FilesView::crumb_pieces(&crumbs, &widths, ellipsis, 122.0, 420.0);
        assert_eq!(wide.len(), crumbs.len());
        assert!(wide.windows(2).all(|pair| pair[0].x + pair[0].width <= pair[1].x + 0.001));
        let narrow = FilesView::crumb_pieces(&crumbs, &widths, ellipsis, 122.0, 240.0);
        assert_eq!(narrow.iter().map(|piece| piece.index).collect::<Vec<_>>(), vec![Some(0), None, Some(4)]);
        assert!(narrow.last().is_some_and(|piece| piece.current));
        assert!(narrow.iter().all(|piece| piece.x >= 122.0 && piece.x + piece.width <= 240.001));

        let two = crumbs[..2].to_vec();
        let exact = FilesView::crumb_pieces(&two, &widths[..2], ellipsis, 122.0, 194.0);
        assert_eq!(exact.len(), 2);
        assert!(exact.last().is_some_and(|piece| piece.x + piece.width <= 194.001));
        let two_narrow = FilesView::crumb_pieces(&two, &widths[..2], ellipsis, 122.0, 192.0);
        assert_eq!(two_narrow.len(), 1);
        assert_eq!(two_narrow[0].index, Some(1));

        let root = vec![("C:\\".to_string(), PathBuf::from("C:\\"))];
        let tiny = FilesView::crumb_pieces(&root, &[20.0], ellipsis, 122.0, 132.0);
        assert_eq!(tiny.len(), 1);
        assert_eq!(tiny[0].index, Some(0));
        assert!(tiny[0].current && tiny[0].width <= 10.001);
        let long_current = vec![("Release Candidate".to_string(), PathBuf::from("C:\\Release Candidate"))];
        let clipped = FilesView::crumb_pieces(&long_current, &[120.0], ellipsis, 122.0, 172.0);
        assert_eq!(clipped.len(), 1);
        assert!(clipped[0].current && clipped[0].width <= 50.001);
    }

    #[test]
    fn geometry_keeps_size_and_breadcrumb_padding() {
        let columns = Columns::new(1000.0, 190.0);
        let size_right = columns.size_x + columns.size_w - SIZE_RIGHT_PAD;
        assert!(size_right <= columns.type_x - 16.0);
        assert!(size_right >= columns.type_x - 18.001);
        const {
            assert!(CRUMB_TEXT_X >= CRUMB_PILL_X + 10.0);
            assert!(CRUMB_TEXT_X <= CRUMB_PILL_X + 12.0);
        }
    }

    #[test]
    fn filter_clear_rect_stays_inside_the_field_and_clears_query() {
        let mut view = FilesView::fixture();
        view.browser.set_query("alpha");
        let filter = FilesView::filter_rect(640.0);
        let clear = FilesView::filter_clear_rect(640.0);
        assert!(filter.contains(clear.x + clear.w / 2.0, clear.y + clear.h / 2.0));
        let _ = view.clear_filter();
        assert_eq!(view.browser.query(), "");
        assert!(view.filter_focus);
    }

    fn over_color(fg: smooth_core::color::Color, bg: smooth_core::color::Color) -> smooth_core::color::Color {
        let a = fg.a;
        smooth_core::color::Color { r: fg.r * a + bg.r * (1.0 - a), g: fg.g * a + bg.g * (1.0 - a), b: fg.b * a + bg.b * (1.0 - a), a: 1.0 }
    }

    #[test]
    fn glass_surface_keeps_text_readable_over_extreme_wallpapers() {
        for dark in [true, false] {
            let pal = Palette::new(dark, smooth_core::color::rgb(0x4f7cff), 0.72);
            let solid = glass_surface(&pal, false);
            assert_eq!(solid.a, 1.0);
            let glass = glass_surface(&pal, true);
            assert!(glass.a > 0.75 && glass.a < 0.95);
            for background in [smooth_core::color::Color::WHITE, smooth_core::color::Color::BLACK] {
                let scene = over_color(glass, background);
                let body = over_color(pal.text, scene);
                let hint = over_color(pal.dim, scene);
                assert!(body.contrast(scene) >= 4.5, "text contrast dark={dark}: {}", body.contrast(scene));
                assert!(hint.contrast(scene) >= 4.5, "hint contrast dark={dark}: {}", hint.contrast(scene));
            }
        }
    }

    #[test]
    fn live_glass_content_layer_keeps_backdrop_transmission() {
        for dark in [true, false] {
            let pal = Palette::new(dark, smooth_core::color::rgb(0x4f7cff), 0.72);
            let solid = Skin::new(&pal, false, false);
            let live = Skin::new(&pal, false, true);
            let hc = Skin::new(&high_contrast_palette(), true, true);
            assert!(solid.canvas.a > 0.90, "solid canvas must stay nearly opaque");
            assert!(live.canvas.a < 0.50, "live glass canvas must transmit the host backdrop");
            assert!(solid.layer1.a > 0.90 && live.layer1.a > 0.90, "chrome must keep its solidity");
            assert_eq!(hc.canvas.a, 1.0, "High Contrast must remain opaque");
        }
    }

    fn visible_pos(view: &FilesView, name: &str) -> usize {
        let entries = view.browser.entries();
        let index = entries.iter().position(|e| e.name == name).expect("fixture row");
        view.browser.visible_indices().iter().position(|&i| i == index).expect("visible row")
    }

    #[test]
    fn right_click_preserves_multi_selection_and_collapses_on_other_row() {
        let mut v = FilesView::fixture();
        let readme = v.folder().join("README.md");
        let cargo = v.folder().join("Cargo.toml");
        v.browser.select_path(&cargo, smooth_core::files::browse::SelectionMode::Add);
        assert_eq!(v.selected_paths().len(), 2);
        let pos = visible_pos(&v, "README.md");
        v.item_menu_from_row(pos, 300.0, 200.0, 1000.0, 680.0);
        assert_eq!(v.selected_paths().len(), 2);
        assert!(matches!(v.menu, Some(Menu { kind: MenuKind::Item, .. })));
        assert!(v.menu.as_ref().is_some_and(|m| m.entries.iter().find(|e| e.action == context_menu::MenuAction::Open).is_some_and(|e| !e.enabled)));
        assert!(v.menu.as_ref().is_some_and(|m| m.entries.iter().find(|e| e.action == context_menu::MenuAction::Rename).is_some_and(|e| !e.enabled)));

        let other = visible_pos(&v, "design");
        v.item_menu_from_row(other, 300.0, 200.0, 1000.0, 680.0);
        assert_eq!(v.selected_paths(), vec![readme.parent().unwrap().join("design")]);
        assert!(v.menu.as_ref().is_some_and(|m| m.entries.iter().find(|e| e.action == context_menu::MenuAction::Open).is_some_and(|e| e.enabled)));
    }

    #[test]
    fn context_menu_keyboard_opens_navigates_skips_disabled_and_closes() {
        let mut v = FilesView::fixture();
        v.viewport.set((1000.0, 680.0));
        assert_eq!(v.key(0x79, false, true, false, FilesView::rows_for(680.0)), Outcome::Changed);
        let m = v.menu.as_ref().expect("Shift+F10 menu");
        assert_eq!(m.kind, MenuKind::Item);
        let focus0 = m.focus;
        assert_eq!(m.entries[focus0].action, context_menu::MenuAction::Open);
        // Open(0) → Copy(1) → Cut(2) → Rename(4), skipping disabled Paste(3).
        assert_eq!(v.key(0x28, false, false, false, FilesView::rows_for(680.0)), Outcome::Changed);
        assert_eq!(v.menu.as_ref().unwrap().focus, 1);
        assert_eq!(v.key(0x28, false, false, false, FilesView::rows_for(680.0)), Outcome::Changed);
        assert_eq!(v.menu.as_ref().unwrap().entries[v.menu.as_ref().unwrap().focus].action, context_menu::MenuAction::Cut);
        assert_eq!(v.key(0x28, false, false, false, FilesView::rows_for(680.0)), Outcome::Changed);
        assert_eq!(v.menu.as_ref().unwrap().entries[v.menu.as_ref().unwrap().focus].action, context_menu::MenuAction::Rename);
        // Clicking a disabled entry leaves the menu open and returns None.
        assert_eq!(v.activate_menu_index(3), Outcome::None);
        assert!(v.menu.is_some());
        // Esc closes without touching the selection.
        assert_eq!(v.key(0x1B, false, false, false, FilesView::rows_for(680.0)), Outcome::Changed);
        assert!(v.menu.is_none());
        // VK_APPS also opens; clipboard capability refresh enables Paste in place.
        assert_eq!(v.key(0x5D, false, false, false, FilesView::rows_for(680.0)), Outcome::Changed);
        assert!(v.set_clipboard_has_files(true));
        assert!(v.menu.as_ref().is_some_and(|m| m.entries.iter().find(|e| e.action == context_menu::MenuAction::Paste).is_some_and(|e| e.enabled)));
        assert!(v.focus_lost());
        assert!(v.menu.is_none());
    }

    #[test]
    fn dnd_drop_zones_prefer_folder_rows_and_highlight_tracks_changes() {
        let mut v = FilesView::fixture();
        let zones = v.drop_zones(960.0, 680.0);
        assert!(!zones.is_empty());
        if let Some(row) = zones.iter().find(|z| v.browser.entries().iter().any(|e| e.folder && e.path == z.folder)) {
            let (x, y, w, h) = row.rect;
            assert!(row.contains(x + w * 0.5, y + h * 0.5));
        }
        let canvas = zones.last().unwrap();
        assert!(canvas.contains(canvas.rect.0 + 4.0, canvas.rect.1 + 4.0));
        assert!(v.set_drop_highlight(Some(canvas.folder.clone())));
        assert!(!v.set_drop_highlight(Some(canvas.folder.clone())));
        assert_eq!(v.drop_highlight.as_deref(), Some(canvas.folder.as_path()));
        assert!(v.set_drop_highlight(None));
        assert_eq!(v.drop_highlight.as_deref(), None);
    }

    #[test]
    fn canvas_menu_has_no_item_actions_and_opens_on_centered_keyboard_request() {
        let mut v = FilesView::fixture();
        v.viewport.set((640.0, 420.0));
        v.browser.clear_selection();
        v.menu = None;
        let out = v.key(0x5D, false, false, false, FilesView::rows_for(420.0));
        assert_eq!(out, Outcome::Changed);
        let m = v.menu.as_ref().expect("canvas menu");
        assert_eq!(m.kind, MenuKind::Canvas);
        assert_eq!(
            m.entries.iter().map(|e| e.action).collect::<Vec<_>>(),
            vec![
                context_menu::MenuAction::Paste,
                context_menu::MenuAction::NewFolder,
                context_menu::MenuAction::Refresh,
                context_menu::MenuAction::OpenTerminal,
                context_menu::MenuAction::OpenExplorer,
                context_menu::MenuAction::PinToSidebar,
                context_menu::MenuAction::MoreOptions,
            ]
        );
        assert!(m.layout.rect.x >= 0.0 && m.layout.rect.y >= 0.0);
        assert!(m.layout.rect.x + m.layout.rect.w <= 640.0 && m.layout.rect.y + m.layout.rect.h <= 420.0);
    }

    #[test]
    fn copy_path_shortcut_joins_multi_selection_with_crlf() {
        let mut v = FilesView::fixture();
        let one = v.dispatch_command(FileCommand::CopyPath);
        assert!(matches!(one, Outcome::CopyPath(p) if p.ends_with("README.md")));
        let cargo = v.folder().join("Cargo.toml");
        v.browser.select_path(&cargo, smooth_core::files::browse::SelectionMode::Add);
        let many = v.dispatch_command(FileCommand::CopyPath);
        match many {
            Outcome::CopyPathText(text) => {
                let lines: Vec<&str> = text.split("\r\n").collect();
                assert_eq!(lines.len(), 2);
                assert!(lines.iter().any(|l| l.ends_with("README.md")));
                assert!(lines.iter().any(|l| l.ends_with("Cargo.toml")));
            }
            other => panic!("expected CopyPathText, got {other:?}"),
        }
    }

    #[test]
    fn delete_permanently_opens_cancel_default_modal() {
        let mut v = FilesView::fixture();
        v.clipboard_has_files = false;
        v.menu = None;
        v.open_menu_at(MenuKind::Item, 200.0, 200.0, 1000.0, 680.0);
        let idx = v.menu.as_ref().unwrap().entries.iter().position(|e| e.action == context_menu::MenuAction::DeletePermanently).unwrap();
        assert_eq!(v.activate_menu_index(idx), Outcome::Changed);
        let confirm = v.confirm_delete.as_ref().expect("permanent delete confirmation");
        assert!(!confirm.delete_focus, "Cancel must be the default button");
        assert!(v.menu.is_none());
    }

    #[test]
    fn open_acts_on_single_selection_and_folders_navigate() {
        let mut v = FilesView::fixture();
        let out = v.dispatch_command(FileCommand::Open);
        assert!(matches!(out, Outcome::OpenPath(p) if p.ends_with("README.md")));
        let design = v.folder().join("design");
        v.browser.select_path(&design, smooth_core::files::browse::SelectionMode::Replace);
        let nav = v.dispatch_command(FileCommand::Open);
        assert!(matches!(nav, Outcome::Navigate(p) if p == design));
        assert_eq!(v.folder(), design);
    }

    #[test]
    fn fixture_has_the_render_rows_and_readme_selected() {
        let v = FilesView::fixture();
        let names: Vec<&str> = v.browser().entries().iter().map(|e| e.name.as_str()).collect();
        for want in ["design", "docs", "src", "tests", "README.md", "Cargo.toml", "notes-2026-12-29.md", "স্ক্রিনশট.png"] {
            assert!(names.contains(&want), "missing fixture row {want}");
        }
        let readme = v.folder().join("README.md");
        assert_eq!(v.browser().selected(), vec![readme]);
    }

    #[test]
    fn stale_listing_is_ignored_and_native_path_is_kept() {
        let mut v = FilesView::fixture();
        let displayed = v.folder().to_path_buf();
        let old = v.begin_listing(displayed.clone());
        let new = v.begin_listing(PathBuf::from(r"C:\Users\Ada"));
        assert!(!v.apply_listing(old, displayed.clone(), Ok(vec![])));
        assert_eq!(v.folder(), displayed);
        assert!(!v.apply_listing(new, displayed.clone(), Ok(vec![])));
        assert_eq!(v.folder(), displayed);
    }

    #[test]
    fn stale_listing_with_same_folder_is_ignored() {
        let mut other = FilesView::fixture();
        let same_folder = other.folder().to_path_buf();
        let old_other = other.begin_listing(same_folder.clone());
        let _latest = other.begin_listing(same_folder.clone());
        assert!(!other.apply_listing(old_other, same_folder, Ok(vec![])));
    }

    #[test]
    fn active_listing_applies_rows_and_errors_do_not_replace_them() {
        let mut v = FilesView::fixture();
        let folder = PathBuf::from(r"C:\Projects");
        let id = v.begin_listing(folder.clone());
        assert_ne!(v.folder(), folder);
        let row = Row { name: "new.txt".into(), path: folder.join("new.txt"), folder: false, hidden: false, size: Some(1), modified: Some(2) };
        assert!(v.apply_listing(id, folder.clone(), Ok(vec![row.clone()])));
        assert!(!v.loading());
        assert!(v.error().is_none());
        assert_eq!(v.folder(), folder);
        assert_eq!(v.browser().entries().len(), 1);
        assert_eq!(v.browser().entries()[0].name, "new.txt");
        let id2 = v.begin_listing(folder.clone());
        assert!(v.loading());
        assert!(!v.apply_listing(id2, folder.clone(), Err(ListError::Cancelled)));
        assert!(!v.loading());
        assert_eq!(v.browser().entries()[0].name, "new.txt");
        let id3 = v.begin_listing(folder.clone());
        assert!(!v.apply_listing(id3, folder.clone(), Err(ListError::Unreadable("denied".into()))));
        assert!(!v.loading());
        assert!(v.error().is_some());
        assert_eq!(v.browser().entries()[0].name, "new.txt");
    }

    #[test]
    fn wrong_folder_result_does_not_consume_the_active_request() {
        let mut v = FilesView::fixture();
        let old = v.folder().to_path_buf();
        let new = PathBuf::from(r"C:\Users\Ada");
        let id = v.begin_listing(new.clone());
        assert!(!v.apply_listing(id, old, Ok(vec![])));
        assert!(v.apply_listing(id, new.clone(), Ok(vec![])));
        assert_eq!(v.folder(), new);
    }

    #[test]
    fn session_accepts_only_its_own_window_messages() {
        let a = FilesView::fixture();
        let b = FilesView::fixture();
        assert!(a.accepts(a.session()));
        assert!(!a.accepts(b.session()));
        assert!(!a.accepts(0));
    }

    #[test]
    fn status_reports_multi_selection_and_known_file_bytes_without_counting_folders() {
        let mut v = FilesView::fixture();
        v.browser = Browser::new(PathBuf::from(r"C:\d"));
        v.browser.set_entries(vec![
            Entry { name: "dir".into(), path: PathBuf::from(r"C:\d\dir"), folder: true, hidden: false, size: None, modified: None },
            Entry { name: "a.bin".into(), path: PathBuf::from(r"C:\d\a.bin"), folder: false, hidden: false, size: Some(1024), modified: None },
            Entry { name: "b.bin".into(), path: PathBuf::from(r"C:\d\b.bin"), folder: false, hidden: false, size: Some(512), modified: None },
            Entry { name: "sub".into(), path: PathBuf::from(r"C:\d\sub"), folder: true, hidden: false, size: None, modified: None },
        ]);
        assert_eq!(v.status_text(), "4 items");
        v.browser.select_all();
        assert_eq!(v.status_text(), "4 items · 4 selected · 1.5 KB");
        v.browser.clear_selection();
        let folder_only = PathBuf::from(r"C:\d\dir");
        assert!(v.browser.select_path(&folder_only, smooth_core::files::browse::SelectionMode::Replace));
        assert_eq!(v.status_text(), "4 items · 1 selected");
    }

    #[test]
    fn status_marks_unknown_sizes_as_a_lower_bound() {
        let mut v = FilesView::fixture();
        v.browser = Browser::new(PathBuf::from(r"C:\d"));
        v.browser.set_entries(vec![
            Entry { name: "a.bin".into(), path: PathBuf::from(r"C:\d\a.bin"), folder: false, hidden: false, size: Some(1024), modified: None },
            Entry { name: "mystery.bin".into(), path: PathBuf::from(r"C:\d\mystery.bin"), folder: false, hidden: false, size: None, modified: None },
        ]);
        v.browser.select_all();
        assert_eq!(v.status_text(), "2 items · 2 selected · ≥1.0 KB");
    }

    #[test]
    fn phase_two_key_commands_route_to_real_outcomes_without_mutating_selection() {
        let mut v = FilesView::fixture();
        let before = v.browser().selected();
        let folder = v.folder().to_path_buf();
        assert_eq!(v.key(0x43, true, false, false, 10), Outcome::CopyFiles(before.clone()));
        assert_eq!(v.browser().selected(), before);
        assert_eq!(v.key(0x58, true, false, false, 10), Outcome::CutFiles(before.clone()));
        assert_eq!(v.key(0x56, true, false, false, 10), Outcome::Paste { destination: folder.clone() });
        assert_eq!(v.key(0x4E, true, true, false, 10), Outcome::NewFolder { folder: folder.clone(), base: "New folder".into() });
        assert_eq!(v.key(0x2E, false, false, false, 10), Outcome::Delete { paths: before.clone(), permanent: false });
        assert_eq!(v.key(0x2E, false, true, false, 10), Outcome::Changed);
        assert!(v.confirm_delete.is_some());
        assert_eq!(v.key(0x1B, false, false, false, 10), Outcome::Changed);
        assert_eq!(v.key(0x71, false, false, false, 10), Outcome::Changed);
        assert!(v.editor.is_some());
        assert_eq!(v.browser().selected(), before);
    }

    #[test]
    fn ctrl_a_selects_visible_rows_but_not_while_filter_owns_text_input() {
        let mut v = FilesView::fixture();
        assert_eq!(v.key(0x41, true, false, false, 10), Outcome::Changed);
        assert_eq!(v.browser().selected_count(), v.browser().visible_indices().len());
        v.browser.clear_selection();
        assert_eq!(v.key(0x46, true, false, false, 10), Outcome::Changed);
        assert!(v.filter_focus);
        assert_eq!(v.key(0x41, true, false, false, 10), Outcome::None);
        assert_eq!(v.browser().selected_count(), 0);
    }

    #[test]
    fn ctrl_l_edits_a_location_and_enter_navigates_or_escape_cancels() {
        let mut v = FilesView::fixture();
        assert_eq!(v.key(0x4C, true, false, false, 10), Outcome::Changed);
        assert!(v.location_focus);
        assert_eq!(v.char_input('x'), Outcome::Changed);
        assert_eq!(v.location_text, "x");
        assert_eq!(v.key(0x1B, false, false, false, 10), Outcome::Changed);
        assert!(!v.location_focus);
        assert_eq!(v.key(0x4C, true, false, false, 10), Outcome::Changed);
        let target = PathBuf::from(r"C:\Users\Ada\Desktop");
        for c in target.to_string_lossy().chars() {
            assert_eq!(v.char_input(c), Outcome::Changed);
        }
        assert_eq!(v.location_text, target.to_string_lossy());
        assert_eq!(v.key(0x0D, false, false, false, 10), Outcome::Navigate(target.clone()));
        assert_eq!(v.folder(), target.as_path());
        assert!(!v.location_focus);
    }
    fn entry_path(v: &FilesView, name: &str) -> PathBuf {
        v.browser.entries().iter().find(|e| e.name == name).expect("fixture entry").path.clone()
    }
    fn select_entry(v: &mut FilesView, name: &str) {
        let target = entry_path(v, name);
        let pos = v.browser.visible_indices().iter().position(|&i| v.browser.entries()[i].path == target).expect("visible fixture entry");
        v.browser.click(pos, false, false);
    }

    #[test]
    fn inline_rename_preselects_stem_and_full_folder_name() {
        let mut v = FilesView::fixture();
        assert_eq!(v.key(0x71, false, false, false, 10), Outcome::Changed);
        let edit = v.editor.as_ref().unwrap();
        assert_eq!(edit.selected().as_deref(), Some("README"));
        assert_eq!(v.char_input('x'), Outcome::Changed);
        assert_eq!(v.editor.as_ref().unwrap().name(), "x.md");
        assert_eq!(v.key(0x1B, false, false, false, 10), Outcome::Changed);
        assert!(v.editor.is_none());

        select_entry(&mut v, "design");
        assert_eq!(v.key(0x71, false, false, false, 10), Outcome::Changed);
        assert_eq!(v.editor.as_ref().unwrap().selected().as_deref(), Some("design"));
    }

    #[test]
    fn rename_rejects_forbidden_name_and_commits_corrected_name() {
        let mut v = FilesView::fixture();
        let source = entry_path(&v, "README.md");
        assert_eq!(v.key(0x71, false, false, false, 10), Outcome::Changed);
        {
            let edit = v.editor.as_mut().unwrap();
            edit.replace_selection("bad/name");
        }
        assert_eq!(v.key(0x0D, false, false, false, 10), Outcome::Changed);
        assert!(v.editor.as_ref().unwrap().error.is_some());
        {
            let edit = v.editor.as_mut().unwrap();
            edit.text = "good.txt".chars().collect();
            edit.start = 0;
            edit.end = edit.text.len();
        }
        assert_eq!(v.key(0x0D, false, false, false, 10), Outcome::Rename { source, name: "good.txt".into() });
        assert!(v.editor.is_none());
    }

    #[test]
    fn permanent_delete_confirmation_defaults_to_cancel_and_requires_deliberate_confirm() {
        let mut v = FilesView::fixture();
        let target = entry_path(&v, "README.md");
        assert_eq!(v.key(0x2E, false, true, false, 10), Outcome::Changed);
        let confirm = v.confirm_delete.as_ref().unwrap();
        assert!(!confirm.delete_focus, "Cancel must be the default focus");
        assert_eq!(v.key(0x0D, false, false, false, 10), Outcome::Changed);
        assert!(v.confirm_delete.is_none(), "Enter on default Cancel must not delete");

        assert_eq!(v.key(0x2E, false, true, false, 10), Outcome::Changed);
        assert_eq!(v.key(0x09, false, false, false, 10), Outcome::Changed);
        assert!(v.confirm_delete.as_ref().unwrap().delete_focus);
        assert_eq!(v.key(0x0D, false, false, false, 10), Outcome::Delete { paths: vec![target], permanent: true });
        assert!(v.confirm_delete.is_none());
    }

    #[test]
    fn focus_loss_and_modal_char_guard_keep_background_unchanged() {
        let mut v = FilesView::fixture();
        assert_eq!(v.key(0x71, false, false, false, 10), Outcome::Changed);
        assert!(v.editor.is_some());
        assert!(v.focus_lost());
        assert!(v.editor.is_none());

        assert_eq!(v.key(0x2E, false, true, false, 10), Outcome::Changed);
        assert_eq!(v.char_input('x'), Outcome::None);
        assert!(v.confirm_delete.is_some());
        assert!(v.focus_lost());
        assert!(v.confirm_delete.is_none());
    }

    #[test]
    fn undo_redo_shortcuts_palette_and_text_precedence() {
        let mut view = FilesView::fixture();
        assert!(matches!(view.key(0x5A, true, false, false, 20), Outcome::Undo));
        assert!(matches!(view.key(0x59, true, false, false, 20), Outcome::Redo));

        view.filter_focus = true;
        assert!(matches!(view.key(0x5A, true, false, false, 20), Outcome::None));
        view.filter_focus = false;
        view.location_focus = true;
        assert!(matches!(view.key(0x5A, true, false, false, 20), Outcome::None));
        view.location_focus = false;

        let rename_path = view.browser.folder().join("README.md");
        view.begin_rename_path(&rename_path);
        assert!(view.editor.is_some());
        assert!(matches!(view.key(0x5A, true, false, false, 20), Outcome::None));
        view.editor = None;

        view.open_palette();
        view.refresh_palette();
        assert!(matches!(view.key(0x5A, true, false, false, 20), Outcome::None), "palette query must keep Ctrl+Z");
        assert!(view.palette.is_some());
        let command = CommandRef::Workspace(WorkspaceCommand::Undo);
        let index = view.palette.as_ref().unwrap().matches.iter().position(|m| m.command == command).expect("Undo palette entry");
        view.palette.as_mut().unwrap().focus = index;
        assert!(matches!(view.key(0x0D, false, false, false, 20), Outcome::Undo));
        assert!(view.palette.is_none());

        view.open_palette();
        view.refresh_palette();
        let command = CommandRef::Workspace(WorkspaceCommand::Redo);
        let index = view.palette.as_ref().unwrap().matches.iter().position(|m| m.command == command).expect("Redo palette entry");
        view.palette.as_mut().unwrap().focus = index;
        assert!(matches!(view.key(0x0D, false, false, false, 20), Outcome::Redo));
    }

    #[test]
    fn toast_has_its_own_timer_without_transfer_card() {
        let mut view = FilesView::fixture();
        assert!(!view.transfer_timer_needed());
        view.show_toast("Undone: Copy".into(), 1_000);
        assert!(view.transfer_timer_needed());
        assert!(!view.transfer_tick(2_000));
        assert!(view.transfer_timer_needed());
        assert!(view.transfer_tick(1_000 + TOAST_MS));
        assert!(!view.transfer_timer_needed());
    }

    #[test]
    fn split_refresh_targets_only_a_different_affected_pane() {
        let mut view = FilesView::fixture();
        let current = view.browser.folder().to_path_buf();
        assert!(view.split_folder_for_refresh(Some(std::slice::from_ref(&current))).is_none());
        view.workspace.toggle_split();
        assert!(view.split_folder_for_refresh(Some(std::slice::from_ref(&current))).is_none());
        let other = PathBuf::from(r"C:\Projects\other");
        view.split_path = other.clone();
        assert!(view.split_folder_for_refresh(Some(std::slice::from_ref(&other))).is_some());
        assert!(view.split_folder_for_refresh(Some(&[PathBuf::from(r"C:\Elsewhere")])).is_none());
        assert!(view.split_folder_for_refresh(None).is_some());
        let row = Row { name: "note.txt".into(), path: other.join("note.txt"), folder: false, hidden: false, size: Some(4), modified: None };
        assert!(view.apply_split_listing(&other, vec![row]));
        assert_eq!(view.split_entries.len(), 1);
    }

    #[test]
    fn bookmarks_section_is_hidden_when_empty_and_placed_between_quick_access_and_drives() {
        let mut view = FilesView::fixture();
        let empty = view.sidebar_layout(1000.0, 680.0);
        assert!(empty.bookmarks_header.is_none());
        assert_eq!(empty.dividers.len(), 1);
        assert!(empty.rows.iter().all(|r| matches!(r.entry, SidebarEntry::Place(_))));

        view.preview_workspace(WorkspacePreview::Bookmarks, 1000.0, 680.0);
        let filled = view.sidebar_layout(1000.0, 680.0);
        assert!(filled.bookmarks_header.is_some());
        assert_eq!(filled.dividers.len(), 2);
        let first_bm = filled.rows.iter().position(|r| matches!(r.entry, SidebarEntry::Bookmark(_))).unwrap();
        let last_bm = filled.rows.iter().rposition(|r| matches!(r.entry, SidebarEntry::Bookmark(_))).unwrap();
        assert!(first_bm > 0);
        assert!(last_bm + 1 < filled.rows.len());
        assert!(matches!(filled.rows[last_bm + 1].entry, SidebarEntry::Place(i) if matches!(view.places[i].kind, PlaceKind::Drive(_))));
    }

    #[test]
    fn bookmark_menus_pin_unpin_reorder_open_and_palette_toggle_work() {
        let mut view = FilesView::fixture();
        // Right-click folder item ("design") -> Pin to sidebar.
        select_entry(&mut view, "design");
        view.open_menu_at(MenuKind::Item, 300.0, 200.0, 1000.0, 680.0);
        let pin_idx = view.menu.as_ref().unwrap().entries.iter().position(|e| e.action == MenuAction::PinToSidebar).expect("folder item has Pin to sidebar");
        assert_eq!(view.activate_menu_index(pin_idx), Outcome::Changed);
        assert!(view.take_bookmarks_dirty());
        let design = entry_path(&view, "design");
        assert!(view.bookmarks.contains(&design));

        // Re-opening folder item menu now offers Remove from sidebar.
        view.open_menu_at(MenuKind::Item, 300.0, 200.0, 1000.0, 680.0);
        assert!(view.menu.as_ref().unwrap().entries.iter().any(|e| e.action == MenuAction::UnpinFromSidebar));
        view.menu = None;

        // Canvas menu pins current folder.
        view.open_menu_at(MenuKind::Canvas, 400.0, 260.0, 1000.0, 680.0);
        let canvas_pin = view.menu.as_ref().unwrap().entries.iter().position(|e| e.action == MenuAction::PinToSidebar).expect("canvas has Pin to sidebar");
        assert_eq!(view.activate_menu_index(canvas_pin), Outcome::Changed);
        assert!(view.take_bookmarks_dirty());
        assert_eq!(view.bookmarks.len(), 2);

        // Bookmark context menu: Move up on index 1, Open in new tab, Remove.
        view.open_bookmark_menu_at(1, 80.0, 320.0, 1000.0, 680.0);
        let move_up = view.menu.as_ref().unwrap().entries.iter().position(|e| e.action == MenuAction::BookmarkMoveUp).unwrap();
        assert_eq!(view.activate_menu_index(move_up), Outcome::Changed);
        assert!(view.take_bookmarks_dirty());
        assert_eq!(view.bookmarks.items()[0].path, view.folder());

        view.open_bookmark_menu_at(1, 80.0, 354.0, 1000.0, 680.0);
        let open_new = view.menu.as_ref().unwrap().entries.iter().position(|e| e.action == MenuAction::BookmarkOpenNewTab).unwrap();
        assert_eq!(view.activate_menu_index(open_new), Outcome::Navigate(design.clone()));
        assert!(view.take_session_dirty());
        assert_eq!(view.workspace.active_pane().tabs.len(), 2);
        assert_eq!(view.folder(), design.as_path());

        // Command palette toggles current folder ("design") out of bookmarks.
        assert_eq!(view.palette_label("Pin to sidebar"), tr("Remove from sidebar"));
        assert_eq!(view.dispatch_workspace_command(WorkspaceCommand::ToggleBookmark), Outcome::Changed);
        assert!(view.take_bookmarks_dirty());
        assert!(!view.bookmarks.contains(&design));
        assert_eq!(view.palette_label("Pin to sidebar"), tr("Pin to sidebar"));
    }

    #[test]
    fn restore_session_applies_tabs_sort_split_and_bookmarks() {
        let mut ws = Workspace::new(PathBuf::from(r"C:\Projects\smooth"));
        ws.pin_tab(0, true);
        ws.open_tab(PathBuf::from(r"C:\Projects\design"));
        ws.set_sort(Sort { key: SortKey::Size, ascending: false });
        ws.toggle_split();
        ws.pane_mut(1).unwrap().set_active_path(&PathBuf::from(r"C:\Projects\right"));
        let mut bm = BookmarkList::new();
        bm.add(PathBuf::from(r"C:\Users\Ada\প্রকল্প নথি"), None);

        let mut view = FilesView::new(PathBuf::from(r"C:\Fallback"));
        view.restore_session(ws, bm);
        assert_eq!(view.folder(), Path::new(r"C:\Projects\design"));
        assert_eq!(view.browser.sort(), Sort { key: SortKey::Size, ascending: false });
        assert!(view.is_split());
        assert_eq!(view.split_path(), Path::new(r"C:\Projects\right"));
        assert_eq!(view.bookmarks.len(), 1);
        assert!(!view.take_session_dirty());
        assert!(!view.take_bookmarks_dirty());
    }

    #[test]
    fn settings_sheet_opens_via_shortcut_and_toolbar_and_toggles_hidden_files() {
        let mut view = FilesView::fixture();
        assert!(!view.settings_open());
        assert_eq!(view.key(0xBC, true, false, false, 10), Outcome::OpenSettings);
        assert_eq!(view.key(0x48, true, false, false, 10), Outcome::ToggleHiddenFiles);

        view.open_settings(AppConfig::default());
        assert!(view.settings_open());
        // Keyboard navigation inside open sheet emits typed SettingsChanged action.
        assert_eq!(view.key(0x27, false, false, false, 10), Outcome::SettingsChanged(SettingsAction::SetTheme(smooth_core::config::ThemePreference::Dark)));
        // Escape closes instantaneously.
        assert_eq!(view.key(0x1B, false, false, false, 10), Outcome::Changed);
        assert!(!view.settings_open());

        // Show hidden files propagates cleanly through FilesView.
        assert!(!view.show_hidden());
        view.set_show_hidden(true);
        assert!(view.show_hidden());
        assert!(view.browser().show_hidden());

        // Deterministic preview opens Settings sheet.
        view.preview_workspace(WorkspacePreview::Settings, 1000.0, 680.0);
        assert!(view.settings_open());
    }

    #[test]
    fn fuzzy_filter_live_count_and_deep_search_lifecycle() {
        smooth_core::i18n::set_language("en");
        let mut view = FilesView::fixture();
        // Focus search and type a fuzzy query ("rmd" matches README.md).
        assert_eq!(view.key(0x46, true, false, false, 15), Outcome::Changed);
        assert!(view.filter_focus);
        for c in "rmd".chars() {
            assert_eq!(view.char_input(c), Outcome::Changed);
        }
        assert_eq!(view.filtered_count_text(), "1 of 9 items");
        assert!(view.status_text().starts_with("1 of 9 items"));

        // Pressing Enter in search box launches recursive deep search.
        let started = view.key(0x0D, false, false, false, 15);
        let search_id = match started {
            Outcome::StartDeepSearch { id, query, show_hidden, .. } => {
                assert_eq!(query, "rmd");
                assert!(!show_hidden);
                id
            }
            other => panic!("expected StartDeepSearch, got {other:?}"),
        };
        assert!(view.is_deep_results_view());
        assert!(view.deep_searching);

        // Stale batch id is ignored; active batch populates and ranks deep results.
        let batch = smooth_platform::search::SearchBatch {
            hits: vec![
                smooth_platform::search::SearchHit {
                    name: "README.md".into(),
                    path: PathBuf::from(r"C:\Projects\smooth\docs\README.md"),
                    rel_dir: "docs".into(),
                    folder: false,
                    hidden: false,
                    size: Some(128),
                    modified: None,
                    score: 900,
                    positions: vec![0, 7, 8],
                },
                smooth_platform::search::SearchHit {
                    name: "render-mod.rs".into(),
                    path: PathBuf::from(r"C:\Projects\smooth\src\render-mod.rs"),
                    rel_dir: "src".into(),
                    folder: false,
                    hidden: false,
                    size: Some(256),
                    modified: None,
                    score: 500,
                    positions: vec![0, 7, 9],
                },
            ],
            scanned_dirs: 3,
            scanned_items: 20,
        };
        assert!(!view.on_search_batch(view.session(), search_id + 99, batch.clone()));
        assert!(view.on_search_batch(view.session(), search_id, batch));
        assert_eq!(view.deep_results.len(), 2);
        assert_eq!(view.deep_results[0].name, "README.md");
        assert!(view.on_search_done(view.session(), search_id, smooth_platform::search::SearchDone { cancelled: false, total_hits: 2, scanned_dirs: 3, scanned_items: 20, capped: false },));
        assert!(!view.deep_searching);

        // Deep search result context menu: Reveal in folder, Copy path, Open in new tab.
        view.open_search_menu_at(0, 300.0, 200.0, 1000.0, 680.0);
        let copy_idx = view.menu.as_ref().unwrap().entries.iter().position(|e| e.action == MenuAction::SearchCopyPath).unwrap();
        assert_eq!(view.activate_menu_index(copy_idx), Outcome::CopyPath(PathBuf::from(r"C:\Projects\smooth\docs\README.md")));

        view.open_search_menu_at(0, 300.0, 200.0, 1000.0, 680.0);
        let reveal_idx = view.menu.as_ref().unwrap().entries.iter().position(|e| e.action == MenuAction::SearchRevealInFolder).unwrap();
        assert_eq!(view.activate_menu_index(reveal_idx), Outcome::RevealInFolder { folder: PathBuf::from(r"C:\Projects\smooth\docs"), item: PathBuf::from(r"C:\Projects\smooth\docs\README.md") });
        assert!(!view.is_deep_results_view());

        // Ctrl+Shift+F switches straight to Subfolders scope and Esc cancels cleanly.
        assert_eq!(view.key(0x46, true, true, false, 15), Outcome::Changed);
        assert_eq!(view.search_scope, SearchScope::Subfolders);
        assert!(matches!(view.char_input('a'), Outcome::StartDeepSearch { .. }));
        assert_eq!(view.key(0x1B, false, false, false, 15), Outcome::CancelDeepSearch);
        assert_eq!(view.search_scope, SearchScope::ThisFolder);
        assert_eq!(view.browser.query(), "");
    }

    #[test]
    fn quicklook_space_opens_steps_disposes_and_closes_without_stealing_text_input() {
        let mut view = FilesView::fixture();
        // While filter box has focus, Space must NOT open Quick-Look.
        view.filter_focus = true;
        assert_eq!(view.key(0x20, false, false, false, 15), Outcome::None);
        assert!(!view.quicklook_open());
        view.filter_focus = false;

        // Space on selected item opens Quick-Look and emits QuickLookLoad.
        let first_id = match view.key(0x20, false, false, false, 15) {
            Outcome::QuickLookLoad { id, .. } => id,
            other => panic!("expected QuickLookLoad, got {other:?}"),
        };
        assert!(view.quicklook_open());

        // Down arrow steps to next visible item cleanly with a new request id.
        let second_id = match view.key(0x28, false, false, false, 15) {
            Outcome::QuickLookLoad { id, .. } => id,
            other => panic!("expected QuickLookLoad on step, got {other:?}"),
        };
        assert_ne!(first_id, second_id);
        assert!(view.quicklook_open());

        // Stale result from first_id is ignored cleanly.
        let stale = smooth_platform::quicklook::QuickLookResult {
            path: PathBuf::from(r"C:\stale.txt"),
            name: "stale.txt".into(),
            is_folder: false,
            file_size: Some(1),
            modified: None,
            payload: smooth_platform::quicklook::QuickLookPayload::BinarySummary { file_size: 1 },
        };
        assert!(!view.on_quicklook_ready(view.session(), first_id, stale));

        // Space or Escape closes cleanly and emits QuickLookClose.
        assert_eq!(view.key(0x20, false, false, false, 15), Outcome::QuickLookClose);
        assert!(!view.quicklook_open());
    }

    #[test]
    fn command_bar_enablement_tracks_selection_and_clipboard() {
        let mut v = FilesView::fixture();
        let enabled = |v: &FilesView, a: CommandAction| v.command_bar_hits(1000.0).into_iter().find(|h| h.action == a).unwrap().enabled;
        assert!(enabled(&v, CommandAction::New));
        assert!(enabled(&v, CommandAction::Cut));
        assert!(enabled(&v, CommandAction::Copy));
        assert!(enabled(&v, CommandAction::Rename));
        assert!(enabled(&v, CommandAction::Delete));
        assert!(!enabled(&v, CommandAction::Paste));
        v.set_clipboard_has_files(true);
        assert!(enabled(&v, CommandAction::Paste));
        v.browser.clear_selection();
        assert!(!enabled(&v, CommandAction::Cut));
        assert!(!enabled(&v, CommandAction::Copy));
        assert!(!enabled(&v, CommandAction::Rename));
        assert!(!enabled(&v, CommandAction::Delete));
        assert!(enabled(&v, CommandAction::New));
    }

    #[test]
    fn command_bar_click_dispatch_ignores_disabled_and_routes_host_commands() {
        let mut v = FilesView::fixture();
        let center = |r: Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let paste = v.command_bar_hits(1000.0).into_iter().find(|h| h.action == CommandAction::Paste).unwrap();
        assert!(!paste.enabled);
        let (x, y) = center(paste.rect);
        assert_eq!(v.press_command_bar(1000.0, x, y), Outcome::None);
        v.set_clipboard_has_files(true);
        let paste = v.command_bar_hits(1000.0).into_iter().find(|h| h.action == CommandAction::Paste).unwrap();
        let (x, y) = center(paste.rect);
        assert!(matches!(v.press_command_bar(1000.0, x, y), Outcome::Paste { .. }));
        let new_folder = v.command_bar_hits(1000.0).into_iter().find(|h| h.action == CommandAction::New).unwrap();
        let (x, y) = center(new_folder.rect);
        assert!(matches!(v.press_command_bar(1000.0, x, y), Outcome::NewFolder { .. }));
        v.browser.clear_selection();
        let copy = v.command_bar_hits(1000.0).into_iter().find(|h| h.action == CommandAction::Copy).unwrap();
        let (x, y) = center(copy.rect);
        assert_eq!(v.press_command_bar(1000.0, x, y), Outcome::None);
    }

    #[test]
    fn status_bar_click_toggles_view_split_and_quicklook() {
        let mut v = FilesView::fixture();
        let w = 1000.0;
        let h = 680.0;
        let controls = v.status_controls(w, h);
        let (x, y) = (controls.grid.x + controls.grid.w / 2.0, controls.grid.y + controls.grid.h / 2.0);
        assert_eq!(v.press_status_bar(w, h, x, y), Outcome::Changed);
        assert_eq!(v.view_mode, ViewMode::Grid);
        let (x, y) = (controls.details.x + controls.details.w / 2.0, controls.details.y + controls.details.h / 2.0);
        assert_eq!(v.press_status_bar(w, h, x, y), Outcome::Changed);
        assert_eq!(v.view_mode, ViewMode::Details);
        let (x, y) = (controls.split.x + controls.split.w / 2.0, controls.split.y + controls.split.h / 2.0);
        let _ = v.press_status_bar(w, h, x, y);
        assert!(v.workspace.is_split());
        let _ = v.press_status_bar(w, h, x, y);
        assert!(!v.workspace.is_split());
        let (x, y) = (controls.quicklook.x + controls.quicklook.w / 2.0, controls.quicklook.y + controls.quicklook.h / 2.0);
        let _ = v.press_status_bar(w, h, x, y);
        assert!(v.quicklook_open());
    }

    #[test]
    fn view_mode_shortcuts_route_ctrl_shift_one_and_two() {
        let mut v = FilesView::fixture();
        assert_eq!(v.set_view_mode(ViewMode::Grid), Outcome::Changed);
        assert_eq!(v.key(0x31, true, true, false, 15), Outcome::Changed);
        assert_eq!(v.view_mode, ViewMode::Details);
        assert_eq!(v.key(0x32, true, true, false, 15), Outcome::Changed);
        assert_eq!(v.view_mode, ViewMode::Grid);
        assert_eq!(v.key(0x31, true, false, false, 15), Outcome::None);
        assert_eq!(v.key(0x32, true, true, true, 15), Outcome::None);
        assert_eq!(v.key(0x33, true, true, false, 15), Outcome::None);
    }

    #[test]
    fn drive_space_updates_track_new_same_and_removed_entries() {
        let mut v = FilesView::fixture();
        let old = *v.drive_space.get(&'C').unwrap();
        assert!(!v.set_drive_space(&[('C', Some(old))]));
        let fresh = DriveSpace { available: 107_374_182_400, total: old.total };
        assert!(v.set_drive_space(&[('c', Some(fresh))]));
        assert_eq!(v.active_drive_free_space(), "100.0 GB free");
        assert!(v.set_drive_space(&[('D', None)]));
        assert!(!v.drive_space.contains_key(&'D'));
        assert!(!v.set_drive_space(&[('D', None)]));
    }
}

#[cfg(test)]
mod m2_tests {
    use super::*;

    fn grid_ready() -> FilesView {
        let mut v = FilesView::fixture();
        v.viewport.set((1000.0, 680.0));
        assert_eq!(v.set_view_mode(ViewMode::Grid), Outcome::Changed);
        v
    }

    fn pos_of(v: &FilesView, name: &str) -> usize {
        let entries = v.browser.entries();
        let index = entries.iter().position(|e| e.name == name).expect("fixture row");
        v.browser.visible_indices().iter().position(|&i| i == index).expect("visible row")
    }

    #[test]
    fn grid_keyboard_uses_two_dimensional_layout_and_shift_extends_selection() {
        let mut v = grid_ready();
        let count = v.browser.visible_indices().len();
        let cols = v.grid_layout(1000.0, 680.0, count).cols;
        v.browser.click(0, false, false);
        assert_eq!(v.key(0x27, false, false, false, 10), Outcome::Changed);
        assert_eq!(v.browser.cursor_position(), Some(1));
        assert_eq!(v.key(0x26, false, false, false, 10), Outcome::None);
        assert_eq!(v.key(0x28, false, false, false, 10), Outcome::Changed);
        assert_eq!(v.browser.cursor_position(), Some(1 + cols));
        assert_eq!(v.key(0x26, false, false, false, 10), Outcome::Changed);
        assert_eq!(v.browser.cursor_position(), Some(1));
        v.browser.click(0, false, false);
        assert_eq!(v.key(0x27, false, true, false, 10), Outcome::Changed);
        assert_eq!(v.browser.cursor_position(), Some(1));
        assert!(v.selected_paths().len() >= 2);
        assert_eq!(v.key(0x25, false, false, false, 10), Outcome::Changed);
        assert_eq!(v.browser.cursor_position(), Some(0));
        assert_eq!(v.key(0x25, false, false, false, 10), Outcome::None);
    }

    #[test]
    fn grid_keyboard_reveals_scrolled_row_and_space_opens_quick_look() {
        let mut v = grid_ready();
        v.viewport.set((1000.0, 420.0));
        let count = v.browser.visible_indices().len();
        let layout = v.grid_layout(1000.0, 420.0, count);
        assert!(layout.max_top() > 0);
        v.browser.click(0, false, false);
        assert_eq!(v.key(0x28, false, false, false, 10), Outcome::Changed);
        assert_eq!(v.browser.cursor_position(), Some(layout.cols));
        assert_eq!(v.grid_scroll, 1);
        let readme = pos_of(&v, "README.md");
        v.browser.click(readme, false, false);
        match v.key(0x20, false, false, false, 10) {
            Outcome::QuickLookLoad { path, is_folder, .. } => {
                assert_eq!(path, v.browser.folder().join("README.md"));
                assert!(!is_folder);
            }
            other => panic!("expected QuickLookLoad, got {other:?}"),
        }
        assert!(v.quicklook_open());
        assert!(matches!(v.key(0x1B, false, false, false, 10), Outcome::QuickLookClose));
        assert!(!v.quicklook_open());
    }

    #[test]
    fn grid_uia_bounds_drag_start_and_context_target_match_tiles() {
        let mut v = grid_ready();
        let count = v.browser.visible_indices().len();
        let layout = v.grid_layout(1000.0, 680.0, count);
        let (_, rows) = v.uia_rows(1000.0, 680.0);
        assert_eq!(rows.len(), layout.visible_range().count());
        for (row, pos) in rows.iter().zip(layout.visible_range()) {
            assert_eq!(row.rect, layout.tile(pos));
        }
        let readme = pos_of(&v, "README.md");
        let tile = layout.tile(readme);
        assert!(v.drag_candidates(tile.x + tile.w / 2.0, tile.y + tile.h / 2.0, 1000.0, 680.0).is_some());
        // An actual gutter click next to the selected tile is not a drag start.
        assert!(v.drag_candidates(tile.x - crate::grid::GRID_GAP / 2.0, tile.y + tile.h / 2.0, 1000.0, 680.0).is_none());
        v.item_menu_from_row(readme, tile.x + 10.0, tile.y + 10.0, 1000.0, 680.0);
        assert!(matches!(v.menu, Some(Menu { kind: MenuKind::Item, .. })));
    }

    #[test]
    fn thumbnail_cache_is_bounded_lru_and_clears_gpu_entries() {
        let mut cache = ThumbCache::new(128);
        let bitmap = || Bitmap::new(1, 1, vec![0, 0, 0, 255]);
        for i in 0..128 {
            cache.insert(PathBuf::from(format!("p{i}")), bitmap());
        }
        assert_eq!(cache.len(), 128);
        assert!(cache.get(Path::new("p0")).is_some());
        cache.insert(PathBuf::from("p128"), bitmap());
        assert_eq!(cache.len(), 128);
        assert!(cache.contains(Path::new("p0")), "recently touched entry must stay");
        assert!(!cache.contains(Path::new("p1")), "oldest untouched entry must be evicted");
        cache.insert(PathBuf::from("p0"), bitmap());
        assert_eq!(cache.len(), 128);
        cache.clear();
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn thumbnail_requests_cap_batches_invalidate_generations_and_negative_cache() {
        let mut v = FilesView::fixture();
        let folder = v.browser.folder().to_path_buf();
        v.browser.set_entries((0..12).map(|i| Entry { name: format!("img{i}.png"), path: folder.join(format!("img{i}.png")), folder: false, hidden: false, size: Some(1), modified: None }).collect());
        v.viewport.set((1400.0, 900.0));
        v.set_view_mode(ViewMode::Grid);
        let (old_gen, first) = v.thumbnail_requests(1400.0, 900.0);
        assert_eq!(first.len(), MAX_THUMBNAIL_BATCH);
        let (_, rest) = v.thumbnail_requests(1400.0, 900.0);
        assert_eq!(rest.len(), 12 - MAX_THUMBNAIL_BATCH);
        assert!(first.iter().all(|p| !rest.contains(p)), "batches must be disjoint");
        assert!(v.thumbnail_requests(1400.0, 900.0).1.is_empty(), "all pending paths are now admitted");
        v.clear_thumbnails();
        assert_ne!(old_gen, v.thumb_generation());
        assert!(!v.apply_thumbnail(old_gen, first[0].clone(), Ok(Some(smooth_platform::image::Pixels { w: 1, h: 1, bgra: vec![0, 0, 0, 255] }))));
        let (gen, fresh) = v.thumbnail_requests(1400.0, 900.0);
        assert_eq!(fresh.len(), MAX_THUMBNAIL_BATCH);
        assert!(!v.apply_thumbnail(gen, fresh[0].clone(), Err("unsupported".into())));
        // Fresh view: one failure is negatively cached and not retried.
        let mut one = FilesView::fixture();
        one.browser.set_entries(vec![Entry { name: "a.png".into(), path: folder.join("a.png"), folder: false, hidden: false, size: None, modified: None }]);
        one.set_view_mode(ViewMode::Grid);
        let (g1, req) = one.thumbnail_requests(1000.0, 680.0);
        assert_eq!(req.len(), 1);
        assert!(!one.apply_thumbnail(g1, req[0].clone(), Err("bad".into())));
        assert!(one.thumbnail_requests(1000.0, 680.0).1.is_empty());
        // Duplicate completion for a consumed admission is rejected.
        assert!(!one.apply_thumbnail(g1, req[0].clone(), Err("bad".into())));
    }

    #[test]
    fn caption_clusters_do_not_break_before_combining_marks_or_after_viramas() {
        let chars: Vec<char> = "অনেক স্ক্রিন".chars().collect();
        let starts = cluster_starts(&chars);
        assert!(starts.contains(&1), "Bengali letters start clusters");
        for &at in starts.iter().skip(1) {
            assert!(!is_extending(chars[at]), "line break before combining mark at {at}");
            assert!(!is_virama(chars[at - 1]), "line break after virama at {at}");
            assert_ne!(chars[at - 1], '\u{200D}', "line break after ZWJ at {at}");
        }
        assert!(!starts.contains(&2), "the vowel sign after ন must stay with it");
        let joined: Vec<char> = "ক্ষ".chars().collect();
        assert_eq!(cluster_starts(&joined), vec![0], "virama keeps the following consonant in the cluster");
    }

    #[test]
    fn thumbnail_success_inserts_bitmap_and_clears_on_leave_or_close() {
        let mut v = FilesView::fixture();
        let folder = v.browser.folder().to_path_buf();
        v.browser.set_entries(vec![Entry { name: "a.png".into(), path: folder.join("a.png"), folder: false, hidden: false, size: None, modified: None }]);
        v.set_view_mode(ViewMode::Grid);
        let (gen, req) = v.thumbnail_requests(1000.0, 680.0);
        assert!(v.apply_thumbnail(gen, req[0].clone(), Ok(Some(smooth_platform::image::Pixels { w: 2, h: 1, bgra: vec![255; 8] }))));
        assert_eq!(v.thumbs.borrow().len(), 1);
        assert!(v.thumbnail_requests(1000.0, 680.0).1.is_empty());
        let _ = v.set_view_mode(ViewMode::Details);
        assert_eq!(v.thumbs.borrow().len(), 0);
        let _ = v.set_view_mode(ViewMode::Grid);
        assert!(v.grid_active());
    }
}
