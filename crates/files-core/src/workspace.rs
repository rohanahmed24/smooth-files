//! Pure Phase-1 workspace state for Smooth Files: multi-tab panes, session snapshots,
//! a typed command registry and an undo/redo history model. No Win32 and no I/O here.

use crate::files::browse::{Sort, SortKey};
use crate::files::command::FileCommand;
use std::fmt;
use std::path::{Path, PathBuf};

pub type TabId = u64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    pub id: TabId,
    pub title: String,
    pub path: PathBuf,
    pub pinned: bool,
    /// True after an explicit rename; navigation then keeps the chosen title.
    pub custom_title: bool,
}

impl Tab {
    pub fn new(id: TabId, path: PathBuf) -> Self {
        let title = title_from_path(&path);
        Self { id, title, path, pinned: false, custom_title: false }
    }
}

/// A tab title from the last path component, or the full path when there is no name
/// (for example a drive root). Never returns an empty title.
pub fn title_from_path(path: &Path) -> String {
    path.file_name().and_then(|name| name.to_str()).filter(|name| !name.trim().is_empty()).map(str::to_owned).unwrap_or_else(|| {
        let text = path.display().to_string();
        if text.trim().is_empty() {
            "Home".into()
        } else {
            text
        }
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneState {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub sort: Sort,
    pub selection: Vec<PathBuf>,
    pub cursor: Option<PathBuf>,
}

impl PaneState {
    pub fn with_tab(tab: Tab) -> Self {
        Self { tabs: vec![tab], active: 0, sort: Sort::default(), selection: Vec::new(), cursor: None }
    }
    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active]
    }
    pub fn active_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }
    pub fn active_path(&self) -> &Path {
        &self.tabs[self.active].path
    }
    pub fn set_sort(&mut self, sort: Sort) {
        self.sort = sort;
    }
    pub fn set_selection(&mut self, selection: Vec<PathBuf>) {
        self.selection = selection;
    }
    pub fn set_cursor(&mut self, cursor: Option<PathBuf>) {
        self.cursor = cursor;
    }
    pub fn open_tab(&mut self, id: TabId, path: PathBuf) -> usize {
        self.tabs.push(Tab::new(id, path));
        self.active = self.tabs.len() - 1;
        self.active
    }
    pub fn close_tab(&mut self, index: usize) -> Option<Tab> {
        if self.tabs.len() <= 1 || index >= self.tabs.len() || self.tabs[index].pinned {
            return None;
        }
        let removed = self.tabs.remove(index);
        if self.active > index {
            self.active -= 1;
        } else if self.active == index {
            self.active = index.min(self.tabs.len() - 1);
        }
        Some(removed)
    }
    pub fn activate(&mut self, index: usize) -> bool {
        if index < self.tabs.len() && self.active != index {
            self.active = index;
            true
        } else {
            false
        }
    }
    pub fn cycle(&mut self, forward: bool) -> Option<TabId> {
        if self.tabs.len() <= 1 {
            return None;
        }
        self.active = if forward { (self.active + 1) % self.tabs.len() } else { (self.active + self.tabs.len() - 1) % self.tabs.len() };
        Some(self.tabs[self.active].id)
    }
    pub fn reorder(&mut self, from: usize, to: usize) -> bool {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return false;
        }
        let active_id = self.tabs[self.active].id;
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = self.tabs.iter().position(|tab| tab.id == active_id).unwrap_or(0);
        true
    }
    pub fn toggle_pin(&mut self, index: usize) -> bool {
        let Some(tab) = self.tabs.get_mut(index) else {
            return false;
        };
        tab.pinned = !tab.pinned;
        true
    }
    pub fn rename(&mut self, index: usize, title: &str) -> bool {
        let title = title.trim();
        if title.is_empty() {
            return false;
        }
        let Some(tab) = self.tabs.get_mut(index) else {
            return false;
        };
        tab.title = title.to_owned();
        tab.custom_title = true;
        true
    }
    pub fn set_active_path(&mut self, path: &Path) {
        let tab = &mut self.tabs[self.active];
        tab.path = path.to_path_buf();
        if !tab.custom_title {
            tab.title = title_from_path(path);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SplitMode {
    #[default]
    Single,
    Horizontal,
}

impl SplitMode {
    pub fn is_split(self) -> bool {
        matches!(self, Self::Horizontal)
    }
    fn as_text(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Horizontal => "horizontal",
        }
    }
    fn parse(text: &str) -> Option<Self> {
        match text {
            "single" => Some(Self::Single),
            "horizontal" => Some(Self::Horizontal),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    split: SplitMode,
    active_pane: usize,
    panes: Vec<PaneState>,
    next_tab_id: TabId,
}

impl Workspace {
    pub fn new(path: PathBuf) -> Self {
        Self { split: SplitMode::Single, active_pane: 0, panes: vec![PaneState::with_tab(Tab::new(1, path))], next_tab_id: 2 }
    }

    pub fn split(&self) -> SplitMode {
        self.split
    }
    pub fn is_split(&self) -> bool {
        self.split.is_split()
    }
    pub fn pane_count(&self) -> usize {
        self.panes.len()
    }
    pub fn panes(&self) -> &[PaneState] {
        &self.panes
    }
    pub fn active_pane_index(&self) -> usize {
        self.active_pane
    }
    pub fn active_pane(&self) -> &PaneState {
        &self.panes[self.active_pane]
    }
    pub fn active_pane_mut(&mut self) -> &mut PaneState {
        &mut self.panes[self.active_pane]
    }
    pub fn pane(&self, index: usize) -> Option<&PaneState> {
        self.panes.get(index)
    }
    pub fn pane_mut(&mut self, index: usize) -> Option<&mut PaneState> {
        self.panes.get_mut(index)
    }
    pub fn active_tab(&self) -> &Tab {
        self.active_pane().active_tab()
    }
    pub fn active_path(&self) -> &Path {
        self.active_pane().active_path()
    }

    pub fn set_split(&mut self, mode: SplitMode) {
        if mode == self.split {
            return;
        }
        match (self.split, mode) {
            (SplitMode::Single, SplitMode::Horizontal) => {
                let path = self.panes[0].active_path().to_path_buf();
                let tab = Tab::new(self.take_id(), path);
                self.panes.push(PaneState::with_tab(tab));
                self.active_pane = 0;
                self.split = SplitMode::Horizontal;
            }
            (SplitMode::Horizontal, SplitMode::Single) => {
                self.panes.truncate(1);
                self.active_pane = 0;
                self.split = SplitMode::Single;
            }
            _ => {}
        }
    }
    pub fn toggle_split(&mut self) -> SplitMode {
        let next = if self.split.is_split() { SplitMode::Single } else { SplitMode::Horizontal };
        self.set_split(next);
        self.split
    }
    pub fn set_active_pane(&mut self, index: usize) -> bool {
        let valid = index < self.panes.len() && (self.split.is_split() || index == 0);
        if valid && self.active_pane != index {
            self.active_pane = index;
            true
        } else {
            false
        }
    }

    fn take_id(&mut self) -> TabId {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    pub fn open_tab(&mut self, path: PathBuf) -> TabId {
        let id = self.take_id();
        self.active_pane_mut().open_tab(id, path);
        id
    }
    pub fn close_tab(&mut self, index: usize) -> Option<Tab> {
        self.active_pane_mut().close_tab(index)
    }
    pub fn close_active_tab(&mut self) -> Option<Tab> {
        self.close_tab(self.active_pane().active)
    }
    pub fn close_tab_by_id(&mut self, id: TabId) -> Option<Tab> {
        let index = self.active_pane().tabs.iter().position(|tab| tab.id == id)?;
        self.close_tab(index)
    }
    pub fn activate_tab(&mut self, index: usize) -> bool {
        self.active_pane_mut().activate(index)
    }
    pub fn cycle_tab(&mut self, forward: bool) -> Option<TabId> {
        self.active_pane_mut().cycle(forward)
    }
    pub fn reorder_tab(&mut self, from: usize, to: usize) -> bool {
        self.active_pane_mut().reorder(from, to)
    }
    pub fn pin_tab(&mut self, index: usize, pinned: bool) -> bool {
        let Some(tab) = self.active_pane_mut().tabs.get_mut(index) else {
            return false;
        };
        tab.pinned = pinned;
        true
    }
    pub fn toggle_pin(&mut self, index: usize) -> bool {
        self.active_pane_mut().toggle_pin(index)
    }
    pub fn rename_tab(&mut self, index: usize, title: &str) -> bool {
        self.active_pane_mut().rename(index, title)
    }
    pub fn set_active_path(&mut self, path: &Path) {
        self.active_pane_mut().set_active_path(path);
    }
    pub fn set_sort(&mut self, sort: Sort) {
        self.active_pane_mut().set_sort(sort);
    }
    pub fn set_selection(&mut self, selection: Vec<PathBuf>) {
        self.active_pane_mut().set_selection(selection);
    }
    pub fn set_cursor(&mut self, cursor: Option<PathBuf>) {
        self.active_pane_mut().set_cursor(cursor);
    }

    /// Drop tabs whose folder no longer exists while preserving surviving tabs, pinned flags,
    /// custom titles, sort order and split panes. Guarantees at least one valid tab per pane by
    /// falling back to `fallback` when every tab in a pane is missing.
    pub fn sanitize_paths(&mut self, fallback: &Path, mut exists: impl FnMut(&Path) -> bool) -> bool {
        let mut changed = false;
        let mut next_id = self.next_tab_id;
        for pane in &mut self.panes {
            let old_active_id = pane.tabs.get(pane.active).map(|t| t.id);
            let old_active_index = pane.active;
            let before_len = pane.tabs.len();
            pane.tabs.retain(|tab| exists(&tab.path));
            if pane.tabs.len() != before_len {
                changed = true;
            }
            if pane.tabs.is_empty() {
                let id = next_id;
                next_id = next_id.saturating_add(1);
                pane.tabs.push(Tab::new(id, fallback.to_path_buf()));
                pane.active = 0;
                pane.selection.clear();
                pane.cursor = None;
                changed = true;
            } else if let Some(pos) = old_active_id.and_then(|id| pane.tabs.iter().position(|t| t.id == id)) {
                pane.active = pos;
            } else {
                pane.active = old_active_index.min(pane.tabs.len() - 1);
                pane.selection.clear();
                pane.cursor = None;
            }
        }
        self.next_tab_id = next_id;
        changed
    }

    /// Activate an existing tab in the active pane matching `path` (Windows case-insensitively),
    /// or open a new tab for `path` without disturbing saved tabs.
    pub fn activate_or_open_tab(&mut self, path: PathBuf) -> TabId {
        if let Some(index) = self.active_pane().tabs.iter().position(|tab| crate::bookmarks::same_path(&tab.path, &path)) {
            self.active_pane_mut().active = index;
            self.active_pane().tabs[index].id
        } else {
            self.open_tab(path)
        }
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            version: SESSION_VERSION,
            split: self.split,
            active_pane: self.active_pane,
            panes: self
                .panes
                .iter()
                .map(|pane| PaneSnapshot {
                    active: pane.active,
                    sort_key: pane.sort.key,
                    sort_ascending: pane.sort.ascending,
                    selection: pane.selection.clone(),
                    cursor: pane.cursor.clone(),
                    tabs: pane.tabs.iter().map(|tab| TabSnapshot { id: tab.id, title: tab.title.clone(), path: tab.path.clone(), pinned: tab.pinned, custom_title: tab.custom_title }).collect(),
                })
                .collect(),
        }
    }

    pub fn restore(snapshot: &SessionSnapshot) -> Result<Self, SessionError> {
        if snapshot.version != SESSION_VERSION {
            return Err(SessionError::UnsupportedVersion(snapshot.version));
        }
        if snapshot.panes.is_empty() || snapshot.panes.len() > 2 {
            return Err(SessionError::InvalidPaneCount(snapshot.panes.len()));
        }
        if snapshot.active_pane >= snapshot.panes.len() || (!snapshot.split.is_split() && snapshot.active_pane != 0) {
            return Err(SessionError::ActivePaneOutOfRange);
        }
        if snapshot.split.is_split() && snapshot.panes.len() != 2 {
            return Err(SessionError::SplitPaneMismatch);
        }
        let mut seen_ids = std::collections::HashSet::new();
        let mut panes = Vec::with_capacity(snapshot.panes.len());
        for (pane_index, pane) in snapshot.panes.iter().enumerate() {
            if pane.tabs.is_empty() {
                return Err(SessionError::EmptyPane(pane_index));
            }
            if pane.active >= pane.tabs.len() {
                return Err(SessionError::ActiveTabOutOfRange(pane_index));
            }
            let mut tabs = Vec::with_capacity(pane.tabs.len());
            for tab in &pane.tabs {
                if tab.id == 0 || tab.title.trim().is_empty() || tab.path.as_os_str().is_empty() {
                    return Err(SessionError::InvalidTab);
                }
                if !seen_ids.insert(tab.id) {
                    return Err(SessionError::DuplicateTabId(tab.id));
                }
                tabs.push(Tab { id: tab.id, title: tab.title.clone(), path: tab.path.clone(), pinned: tab.pinned, custom_title: tab.custom_title });
            }
            panes.push(PaneState { tabs, active: pane.active, sort: Sort { key: pane.sort_key, ascending: pane.sort_ascending }, selection: pane.selection.clone(), cursor: pane.cursor.clone() });
        }
        let next_tab_id = seen_ids.iter().copied().max().unwrap_or(0).saturating_add(1);
        Ok(Self { split: snapshot.split, active_pane: snapshot.active_pane, panes, next_tab_id })
    }

    /// Deterministic, versioned text form used for saved sessions. Paths and titles are escaped;
    /// no extra serialization crate is needed.
    pub fn to_session_text(&self) -> String {
        let snap = self.snapshot();
        let mut out = String::from("smooth-files-session\t1\n");
        out.push_str(&format!("split\t{}\n", snap.split.as_text()));
        out.push_str(&format!("active_pane\t{}\n", snap.active_pane));
        for (pane_index, pane) in snap.panes.iter().enumerate() {
            out.push_str(&format!(
                "pane\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                pane_index,
                pane.active,
                sort_key_text(pane.sort_key),
                pane.sort_ascending as u8,
                pane.cursor.is_some() as u8,
                pane.cursor.as_ref().map(|p| escape(&p.to_string_lossy())).unwrap_or_default(),
                pane.selection.len()
            ));
            for path in &pane.selection {
                out.push_str(&format!("selection\t{}\t{}\n", pane_index, escape(&path.to_string_lossy())));
            }
            for tab in &pane.tabs {
                out.push_str(&format!("tab\t{}\t{}\t{}\t{}\t{}\t{}\n", pane_index, tab.id, escape(&tab.title), escape(&tab.path.to_string_lossy()), tab.pinned as u8, tab.custom_title as u8));
            }
        }
        out
    }

    pub fn from_session_text(text: &str) -> Result<Self, SessionError> {
        let mut lines = text.lines();
        let header = lines.next().ok_or(SessionError::BadHeader)?;
        let header_fields: Vec<&str> = header.split('\t').collect();
        if header_fields.len() != 2 || header_fields[0] != "smooth-files-session" {
            return Err(SessionError::BadHeader);
        }
        if header_fields[1] != "1" {
            let version = header_fields[1].parse::<u32>().map_err(|_| SessionError::BadNumber)?;
            return Err(SessionError::UnsupportedVersion(version));
        }
        let mut split: Option<SplitMode> = None;
        let mut active_pane: Option<usize> = None;
        let mut panes: Vec<PaneSnapshot> = Vec::new();
        let mut tabs_by_pane: Vec<Vec<TabSnapshot>> = Vec::new();
        let mut selections: Vec<Vec<PathBuf>> = Vec::new();
        let mut pending_selection: Vec<(usize, PathBuf)> = Vec::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let f: Vec<&str> = line.split('\t').collect();
            match f.first().copied() {
                Some("split") if f.len() == 2 => {
                    split = Some(SplitMode::parse(f[1]).ok_or(SessionError::BadSplit)?);
                }
                Some("active_pane") if f.len() == 2 => {
                    active_pane = Some(f[1].parse::<usize>().map_err(|_| SessionError::BadNumber)?);
                }
                Some("pane") if f.len() == 8 => {
                    let index = f[1].parse::<usize>().map_err(|_| SessionError::BadNumber)?;
                    if index != panes.len() {
                        return Err(SessionError::InvalidPaneOrder);
                    }
                    let active = f[2].parse::<usize>().map_err(|_| SessionError::BadNumber)?;
                    let sort_key = parse_sort_key(f[3]).ok_or(SessionError::BadSort)?;
                    let sort_ascending = parse_bool(f[4])?;
                    let has_cursor = parse_bool(f[5])?;
                    let cursor = if has_cursor { Some(PathBuf::from(unescape(f[6])?)) } else { None };
                    let selection_len = f[7].parse::<usize>().map_err(|_| SessionError::BadNumber)?;
                    panes.push(PaneSnapshot { active, sort_key, sort_ascending, selection: Vec::new(), cursor, tabs: Vec::new() });
                    tabs_by_pane.push(Vec::new());
                    selections.push(Vec::with_capacity(selection_len));
                }
                Some("selection") if f.len() == 3 => {
                    let index = f[1].parse::<usize>().map_err(|_| SessionError::BadNumber)?;
                    if index >= selections.len() {
                        return Err(SessionError::InvalidPaneOrder);
                    }
                    pending_selection.push((index, PathBuf::from(unescape(f[2])?)));
                }
                Some("tab") if f.len() == 7 => {
                    let index = f[1].parse::<usize>().map_err(|_| SessionError::BadNumber)?;
                    if index >= panes.len() {
                        return Err(SessionError::InvalidPaneOrder);
                    }
                    let id = f[2].parse::<TabId>().map_err(|_| SessionError::BadNumber)?;
                    let title = unescape(f[3])?;
                    let path = PathBuf::from(unescape(f[4])?);
                    let pinned = parse_bool(f[5])?;
                    let custom_title = parse_bool(f[6])?;
                    if id == 0 || title.trim().is_empty() || path.as_os_str().is_empty() {
                        return Err(SessionError::InvalidTab);
                    }
                    tabs_by_pane[index].push(TabSnapshot { id, title, path, pinned, custom_title });
                }
                _ => return Err(SessionError::BadLine),
            }
        }
        let split = split.ok_or(SessionError::MissingField("split"))?;
        let active_pane = active_pane.ok_or(SessionError::MissingField("active_pane"))?;
        if panes.is_empty() {
            return Err(SessionError::InvalidPaneCount(0));
        }
        let mut restored_panes = Vec::with_capacity(panes.len());
        for (i, mut pane) in panes.into_iter().enumerate() {
            pane.selection = selections[i].clone();
            pane.tabs = tabs_by_pane[i].clone();
            restored_panes.push(pane);
        }
        for (index, path) in pending_selection {
            restored_panes[index].selection.push(path);
        }
        Self::restore(&SessionSnapshot { version: SESSION_VERSION, split, active_pane, panes: restored_panes })
    }
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

fn unescape(text: &str) -> Result<String, SessionError> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                _ => return Err(SessionError::BadEscape),
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn sort_key_text(key: SortKey) -> &'static str {
    match key {
        SortKey::Name => "name",
        SortKey::Size => "size",
        SortKey::Kind => "kind",
        SortKey::Modified => "modified",
    }
}
fn parse_sort_key(text: &str) -> Option<SortKey> {
    match text {
        "name" => Some(SortKey::Name),
        "size" => Some(SortKey::Size),
        "kind" => Some(SortKey::Kind),
        "modified" => Some(SortKey::Modified),
        _ => None,
    }
}
fn parse_bool(text: &str) -> Result<bool, SessionError> {
    match text {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(SessionError::BadNumber),
    }
}

pub const SESSION_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabSnapshot {
    pub id: TabId,
    pub title: String,
    pub path: PathBuf,
    pub pinned: bool,
    pub custom_title: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneSnapshot {
    pub active: usize,
    pub sort_key: SortKey,
    pub sort_ascending: bool,
    pub selection: Vec<PathBuf>,
    pub cursor: Option<PathBuf>,
    pub tabs: Vec<TabSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub version: u32,
    pub split: SplitMode,
    pub active_pane: usize,
    pub panes: Vec<PaneSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionError {
    BadHeader,
    BadLine,
    BadNumber,
    BadSort,
    BadSplit,
    BadEscape,
    MissingField(&'static str),
    UnsupportedVersion(u32),
    InvalidPaneCount(usize),
    SplitPaneMismatch,
    ActivePaneOutOfRange,
    ActiveTabOutOfRange(usize),
    EmptyPane(usize),
    InvalidPaneOrder,
    InvalidTab,
    DuplicateTabId(TabId),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for SessionError {}

// ---------------------------------------------------------------------------
// Typed command registry
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WorkspaceCommand {
    NewTab,
    CloseTab,
    NextTab,
    PrevTab,
    ActivateTab(usize),
    ToggleSplit,
    TogglePalette,
    Undo,
    Redo,
    PinTab,
    RenameTab,
    ToggleBookmark,
    OpenSettings,
    ToggleHiddenFiles,
    SearchSubfolders,
    QuickLook,
}

impl WorkspaceCommand {
    pub fn shortcut(vk: u16, ctrl: bool, shift: bool, alt: bool) -> Option<Self> {
        if alt {
            return None;
        }
        if ctrl && shift {
            return match vk {
                0x50 => Some(Self::TogglePalette),
                0x09 => Some(Self::PrevTab),
                0x46 => Some(Self::SearchSubfolders),
                _ => None,
            };
        }
        if ctrl {
            return match vk {
                0x54 => Some(Self::NewTab),
                0x57 => Some(Self::CloseTab),
                0x09 => Some(Self::NextTab),
                0x5A => Some(Self::Undo),
                0x59 => Some(Self::Redo),
                0xDC => Some(Self::ToggleSplit),
                0xBC => Some(Self::OpenSettings),
                0x48 => Some(Self::ToggleHiddenFiles),
                0x31..=0x39 => Some(Self::ActivateTab((vk - 0x30) as usize)),
                _ => None,
            };
        }
        if !shift && vk == 0x72 {
            Some(Self::ToggleSplit)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandRef {
    File(FileCommand),
    Workspace(WorkspaceCommand),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandCategory {
    Navigation,
    TabsPanes,
    FileActions,
    View,
}

impl CommandCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Navigation => "Navigation",
            Self::TabsPanes => "Tabs & panes",
            Self::FileActions => "File actions",
            Self::View => "View",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    pub command: CommandRef,
    pub label: &'static str,
    pub category: CommandCategory,
    pub shortcut: &'static str,
    pub keywords: &'static [&'static str],
    pub in_palette: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandMatch {
    pub command: CommandRef,
    pub score: u32,
    /// Character positions in the **localized label** that matched the query.
    pub positions: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRegistry {
    specs: Vec<CommandSpec>,
}

impl Default for CommandRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandRegistry {
    pub fn new() -> Self {
        use CommandCategory::*;
        let file = |command, label, category, shortcut, keywords| CommandSpec { command: CommandRef::File(command), label, category, shortcut, keywords, in_palette: true };
        let work = |command, label, category, shortcut, keywords| CommandSpec { command: CommandRef::Workspace(command), label, category, shortcut, keywords, in_palette: true };
        let specs = vec![
            work(WorkspaceCommand::NewTab, "New tab", TabsPanes, "Ctrl+T", &["open", "tab"]),
            work(WorkspaceCommand::CloseTab, "Close tab", TabsPanes, "Ctrl+W", &["close", "tab"]),
            work(WorkspaceCommand::NextTab, "Next tab", TabsPanes, "Ctrl+Tab", &["switch", "cycle"]),
            work(WorkspaceCommand::PrevTab, "Previous tab", TabsPanes, "Ctrl+Shift+Tab", &["switch", "cycle"]),
            work(WorkspaceCommand::ToggleSplit, "Toggle split view", TabsPanes, "F3", &["dual", "pane", "split"]),
            work(WorkspaceCommand::TogglePalette, "Command palette", View, "Ctrl+Shift+P", &["raycast", "search", "commands"]),
            work(WorkspaceCommand::Undo, "Undo", FileActions, "Ctrl+Z", &["revert", "history"]),
            work(WorkspaceCommand::Redo, "Redo", FileActions, "Ctrl+Y", &["repeat", "history"]),
            work(WorkspaceCommand::PinTab, "Pin tab", TabsPanes, "", &["pin", "unpin", "tab"]),
            work(WorkspaceCommand::RenameTab, "Rename tab", TabsPanes, "", &["title", "tab"]),
            work(WorkspaceCommand::ToggleBookmark, "Pin to sidebar", Navigation, "", &["bookmark", "pin", "unpin", "remove", "sidebar", "favorite"]),
            work(WorkspaceCommand::OpenSettings, "Open settings", View, "Ctrl+,", &["settings", "preferences", "theme", "glass", "config"]),
            work(WorkspaceCommand::ToggleHiddenFiles, "Toggle hidden files", View, "Ctrl+H", &["hidden", "dotfiles", "show", "visibility"]),
            work(WorkspaceCommand::SearchSubfolders, "Search subfolders", Navigation, "Ctrl+Shift+F", &["deep", "recursive", "find", "search", "subfolders"]),
            work(WorkspaceCommand::QuickLook, "Quick Look", View, "Space", &["quicklook", "preview", "space", "inspect"]),
            file(FileCommand::Open, "Open", Navigation, "Enter", &["enter", "item"]),
            file(FileCommand::NavigateBack, "Back", Navigation, "Alt+Left", &["history", "previous"]),
            file(FileCommand::NavigateForward, "Forward", Navigation, "Alt+Right", &["history", "next"]),
            file(FileCommand::NavigateUp, "Up", Navigation, "Alt+Up", &["parent", "folder"]),
            file(FileCommand::FocusLocation, "Go to folder", Navigation, "Ctrl+L", &["address", "path", "location"]),
            file(FileCommand::FocusFilter, "Search this folder", Navigation, "Ctrl+F", &["filter", "find"]),
            file(FileCommand::Refresh, "Refresh", View, "F5", &["reload"]),
            file(FileCommand::Properties, "Properties", FileActions, "", &["details", "info"]),
            file(FileCommand::Copy, "Copy", FileActions, "Ctrl+C", &["clipboard"]),
            file(FileCommand::Cut, "Cut", FileActions, "Ctrl+X", &["clipboard", "move"]),
            file(FileCommand::Paste, "Paste", FileActions, "Ctrl+V", &["clipboard"]),
            file(FileCommand::CopyPath, "Copy path", FileActions, "Ctrl+Shift+C", &["clipboard", "location"]),
            file(FileCommand::Rename, "Rename", FileActions, "F2", &["name"]),
            file(FileCommand::Delete, "Delete", FileActions, "Delete", &["trash", "remove"]),
            file(FileCommand::DeletePermanently, "Delete permanently", FileActions, "Shift+Delete", &["remove", "permanent"]),
            file(FileCommand::NewFolder, "New folder", FileActions, "Ctrl+Shift+N", &["create", "directory"]),
            file(FileCommand::SelectAll, "Select all", Navigation, "Ctrl+A", &["selection"]),
            file(FileCommand::OpenInTerminal, "Open in Terminal", FileActions, "", &["shell", "console", "command"]),
            file(FileCommand::RevealInExplorer, "Reveal in Explorer", FileActions, "", &["explorer", "folder"]),
            file(FileCommand::OpenInExplorer, "Open in Explorer", FileActions, "", &["explorer", "folder"]),
            file(FileCommand::ExtractHere, "Extract here", FileActions, "", &["archive", "unzip", "extract"]),
            file(FileCommand::ExtractToFolder, "Extract to folder", FileActions, "", &["archive", "unzip", "folder"]),
            file(FileCommand::CompressZip, "Compress to ZIP", FileActions, "", &["archive", "zip", "compress"]),
        ];
        Self { specs }
    }

    pub fn specs(&self) -> &[CommandSpec] {
        &self.specs
    }
    pub fn get(&self, command: CommandRef) -> Option<&CommandSpec> {
        self.specs.iter().find(|spec| spec.command == command)
    }
    pub fn palette_specs(&self) -> impl Iterator<Item = &CommandSpec> {
        self.specs.iter().filter(|spec| spec.in_palette)
    }

    /// One shortcut resolver for file commands and workspace commands.
    pub fn shortcut(&self, vk: u16, ctrl: bool, shift: bool, alt: bool) -> Option<CommandRef> {
        if let Some(command) = WorkspaceCommand::shortcut(vk, ctrl, shift, alt) {
            return Some(CommandRef::Workspace(command));
        }
        FileCommand::shortcut(vk, ctrl, shift, alt).map(CommandRef::File)
    }

    /// Fuzzy/substring search over localized labels and English keywords. Substring matches rank
    /// above subsequence matches; ties keep registry order. Empty query returns the palette in
    /// registry order with no highlighted positions.
    pub fn search(&self, query: &str, translate: impl Fn(&'static str) -> String) -> Vec<CommandMatch> {
        let query = query.trim();
        if query.is_empty() {
            return self.palette_specs().map(|spec| CommandMatch { command: spec.command, score: 0, positions: Vec::new() }).collect();
        }
        let mut out: Vec<CommandMatch> = Vec::new();
        for spec in self.palette_specs() {
            let label = translate(spec.label);
            let keyword_best = spec.keywords.iter().filter_map(|keyword| fuzzy_match(query, keyword).map(|(score, _)| score)).max();
            let best = match fuzzy_match(query, &label) {
                Some((label_score, positions)) => {
                    // A label match always keeps its label highlight; a matching keyword adds a
                    // small ranking bonus without erasing those positions.
                    let bonus = if keyword_best.is_some() { 35 } else { 0 };
                    Some((label_score.saturating_add(bonus), positions))
                }
                None => keyword_best.map(|score| (score.saturating_sub(60).max(1), Vec::new())),
            };
            if let Some((score, positions)) = best {
                out.push(CommandMatch { command: spec.command, score, positions });
            }
        }
        let mut indexed: Vec<(usize, CommandMatch)> = out.into_iter().enumerate().collect();
        indexed.sort_by(|(ai, a), (bi, b)| b.score.cmp(&a.score).then_with(|| ai.cmp(bi)));
        indexed.into_iter().map(|(_, m)| m).collect()
    }
}

/// Case-insensitive substring-first fuzzy match. `positions` are character indexes into `text`.
pub fn fuzzy_match(query: &str, text: &str) -> Option<(u32, Vec<usize>)> {
    let q: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if q.is_empty() {
        return Some((0, Vec::new()));
    }
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars.iter().flat_map(|c| c.to_lowercase()).collect();
    // Substring score: earliest and tightest contiguous match wins.
    if let Some(start) = lower.windows(q.len()).position(|window| window == q.as_slice()) {
        let positions: Vec<usize> = (start..start + q.len()).collect();
        let mut score = 1_000u32.saturating_sub(start as u32 * 8);
        if start == 0 {
            score += 60;
        }
        let boundary = start == 0 || chars.get(start - 1).is_some_and(|c| c.is_whitespace() || *c == '-' || *c == '_');
        if boundary {
            score += 40;
        }
        return Some((score, positions));
    }
    // Subsequence fallback with consecutive and word-boundary bonuses.
    let mut positions = Vec::with_capacity(q.len());
    let mut qi = 0usize;
    let mut text_index = 0usize;
    let mut last_match: Option<usize> = None;
    let mut score = 300u32;
    while qi < q.len() && text_index < lower.len() {
        if lower[text_index] == q[qi] {
            positions.push(text_index);
            if let Some(last) = last_match {
                let gap = text_index - last - 1;
                score = score.saturating_sub((gap as u32).min(120));
                if gap == 0 {
                    score += 18;
                }
            } else {
                score = score.saturating_sub((text_index as u32).min(80));
            }
            let boundary = text_index == 0 || chars.get(text_index - 1).is_some_and(|c| c.is_whitespace() || *c == '-' || *c == '_');
            if boundary {
                score += 14;
            }
            last_match = Some(text_index);
            qi += 1;
        }
        text_index += 1;
    }
    if qi == q.len() {
        Some((score.max(1), positions))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Undo / redo history model
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoOp {
    Copy { sources: Vec<PathBuf>, destination: PathBuf },
    Move { sources: Vec<PathBuf>, destination: PathBuf },
    Rename { from: PathBuf, to: PathBuf },
    NewFolder { path: PathBuf },
    Delete { paths: Vec<PathBuf>, permanent: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoEntry {
    pub id: u64,
    pub label: &'static str,
    pub op: UndoOp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoStack {
    entries: Vec<UndoEntry>,
    /// Number of entries currently applied = index of the next redo.
    cursor: usize,
    capacity: usize,
    next_id: u64,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self::with_capacity(64)
    }
}

impl UndoStack {
    pub fn with_capacity(capacity: usize) -> Self {
        Self { entries: Vec::new(), cursor: 0, capacity: capacity.max(1), next_id: 1 }
    }
    pub fn capacity(&self) -> usize {
        self.capacity
    }
    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }
    pub fn can_redo(&self) -> bool {
        self.cursor < self.entries.len()
    }
    pub fn undo_depth(&self) -> usize {
        self.cursor
    }
    pub fn redo_depth(&self) -> usize {
        self.entries.len() - self.cursor
    }
    pub fn entries(&self) -> &[UndoEntry] {
        &self.entries
    }
    pub fn clear(&mut self) {
        self.entries.clear();
        self.cursor = 0;
    }
    pub fn record(&mut self, label: &'static str, op: UndoOp) -> u64 {
        if self.cursor < self.entries.len() {
            self.entries.truncate(self.cursor);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push(UndoEntry { id, label, op });
        if self.entries.len() > self.capacity {
            let excess = self.entries.len() - self.capacity;
            self.entries.drain(0..excess);
        }
        self.cursor = self.entries.len();
        id
    }
    /// Look at the next undo entry without moving the cursor.
    pub fn peek_undo(&self) -> Option<&UndoEntry> {
        if self.cursor == 0 {
            None
        } else {
            self.entries.get(self.cursor - 1)
        }
    }
    /// Look at the next redo entry without moving the cursor.
    pub fn peek_redo(&self) -> Option<&UndoEntry> {
        self.entries.get(self.cursor)
    }
    /// Commit the pending undo after its filesystem replay succeeded.
    pub fn commit_undo(&mut self) -> Option<UndoEntry> {
        if self.cursor == 0 {
            return None;
        }
        self.cursor -= 1;
        Some(self.entries[self.cursor].clone())
    }
    /// Commit the pending redo after its filesystem replay succeeded.
    pub fn commit_redo(&mut self) -> Option<UndoEntry> {
        let entry = self.entries.get(self.cursor)?.clone();
        self.cursor += 1;
        Some(entry)
    }
    pub fn undo(&mut self) -> Option<UndoEntry> {
        self.commit_undo()
    }
    pub fn redo(&mut self) -> Option<UndoEntry> {
        self.commit_redo()
    }
    /// Drop the redo branch after a new successful mutation that is not itself undoable.
    pub fn invalidate_redo(&mut self) -> usize {
        let removed = self.entries.len().saturating_sub(self.cursor);
        self.entries.truncate(self.cursor);
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> PathBuf {
        PathBuf::from(text)
    }

    #[test]
    fn tabs_open_switch_reorder_pin_rename_and_close() {
        let mut ws = Workspace::new(path(r"C:\Projects\smooth"));
        assert_eq!(ws.active_tab().title, "smooth");
        let second = ws.open_tab(path(r"C:\Projects\design"));
        let third = ws.open_tab(path(r"C:\Projects\research"));
        assert!(second > 0 && third > second);
        assert_eq!(ws.active_pane().tabs.len(), 3);
        assert_eq!(ws.active_tab().title, "research");
        assert!(ws.activate_tab(0));
        assert!(!ws.activate_tab(0));
        assert_eq!(ws.cycle_tab(true), Some(second));
        assert_eq!(ws.cycle_tab(false), Some(1));

        assert!(ws.reorder_tab(2, 1));
        assert_eq!(ws.active_tab().id, 1, "reordering keeps the active tab");
        assert_eq!(ws.active_pane().tabs[1].id, third);

        assert!(ws.pin_tab(0, true));
        assert!(ws.active_pane().tabs[0].pinned);
        assert!(ws.toggle_pin(0));
        assert!(!ws.active_pane().tabs[0].pinned);

        assert!(ws.rename_tab(0, "  Launch  "));
        assert_eq!(ws.active_pane().tabs[0].title, "Launch");
        assert!(!ws.rename_tab(0, "   "));
        ws.set_active_path(&path(r"C:\Projects\other"));
        assert_eq!(ws.pane(0).unwrap().tabs[0].title, "Launch", "custom title survives navigation");

        let removed = ws.close_tab(1).expect("close middle tab");
        assert_eq!(removed.id, third);
        assert_eq!(ws.pane_count(), 1);
        assert_eq!(ws.active_pane().tabs.len(), 2);
    }

    #[test]
    fn last_tab_cannot_be_closed() {
        let mut ws = Workspace::new(path(r"C:\"));
        assert!(ws.close_tab(0).is_none());
        assert_eq!(ws.active_pane().tabs.len(), 1);
        assert_eq!(ws.active_tab().title, r"C:\");
    }

    #[test]
    fn pinned_tab_cannot_be_closed_until_unpinned() {
        let mut ws = Workspace::new(path(r"C:\Projects\smooth"));
        ws.open_tab(path(r"C:\Projects\design"));
        ws.pin_tab(0, true);
        ws.activate_tab(0);
        assert!(ws.close_tab(0).is_none(), "Ctrl+W / close hit must not close a pinned tab");
        assert_eq!(ws.active_pane().tabs.len(), 2);
        assert!(ws.toggle_pin(0));
        assert!(ws.close_tab(0).is_some());
        assert_eq!(ws.active_tab().title, "design");
    }

    #[test]
    fn split_creates_independent_panes_and_collapses_safely() {
        let mut ws = Workspace::new(path(r"C:\Projects\left"));
        ws.set_sort(Sort { key: SortKey::Size, ascending: false });
        ws.set_selection(vec![path(r"C:\Projects\left\a.txt")]);
        ws.set_cursor(Some(path(r"C:\Projects\left\a.txt")));
        assert_eq!(ws.toggle_split(), SplitMode::Horizontal);
        assert_eq!(ws.pane_count(), 2);
        assert_eq!(ws.active_pane().sort, Sort { key: SortKey::Size, ascending: false });
        let right = ws.pane_mut(1).unwrap();
        right.set_active_path(&path(r"C:\Projects\right"));
        right.set_sort(Sort { key: SortKey::Modified, ascending: true });
        right.set_selection(vec![path(r"C:\Projects\b.txt")]);
        right.set_cursor(Some(path(r"C:\Projects\b.txt")));
        assert!(ws.set_active_pane(1));
        assert_eq!(ws.active_pane_index(), 1);
        assert_eq!(ws.pane(0).unwrap().selection, vec![path(r"C:\Projects\left\a.txt")]);
        assert_eq!(ws.pane(1).unwrap().selection, vec![path(r"C:\Projects\b.txt")]);
        assert_ne!(ws.pane(0).unwrap().active_path(), ws.pane(1).unwrap().active_path());
        assert_eq!(ws.toggle_split(), SplitMode::Single);
        assert_eq!(ws.pane_count(), 1);
        assert_eq!(ws.active_pane_index(), 0);
        assert!(!ws.set_active_pane(1));
    }

    #[test]
    fn session_text_roundtrips_split_unicode_escapes_and_independent_panes() {
        let mut ws = Workspace::new(path(r"C:\Users\Ada\প্রকল্প & notes"));
        ws.rename_tab(0, "Launch\tplan\n2026");
        ws.pin_tab(0, true);
        ws.set_sort(Sort { key: SortKey::Modified, ascending: false });
        ws.set_selection(vec![path(r"C:\Users\Ada\প্রকল্প & notes\a.txt"), path(r"C:\Users\Ada\b.txt")]);
        ws.set_cursor(Some(path(r"C:\Users\Ada\প্রকল্প & notes\a.txt")));
        ws.toggle_split();
        assert!(ws.set_active_pane(1));
        ws.open_tab(path(r"C:\Users\Ada\right\নথি"));
        ws.rename_tab(1, "Right notes");
        ws.set_sort(Sort { key: SortKey::Kind, ascending: true });
        ws.set_selection(vec![path(r"C:\Users\Ada\right\নথি\১.md")]);
        let text = ws.to_session_text();
        assert!(text.starts_with("smooth-files-session\t1\n"));
        let restored = Workspace::from_session_text(&text).expect("restore session");
        assert_eq!(restored, ws);
        assert_eq!(restored.to_session_text(), text);
        assert_eq!(restored.pane(0).unwrap().active_tab().title, "Launch\tplan\n2026");
    }

    #[test]
    fn session_decode_rejects_bad_input() {
        assert_eq!(Workspace::from_session_text("").unwrap_err(), SessionError::BadHeader);
        assert_eq!(Workspace::from_session_text("smooth-files-session\t9\n").unwrap_err(), SessionError::UnsupportedVersion(9));
        let base = Workspace::new(path(r"C:\A")).to_session_text();
        let missing_split = base.replace("split\tsingle\n", "");
        assert_eq!(Workspace::from_session_text(&missing_split).unwrap_err(), SessionError::MissingField("split"));
        let bad_tab = format!("{base}tab\t0\tx\tbad\tC:/x\t0\t0\n");
        assert_eq!(Workspace::from_session_text(&bad_tab).unwrap_err(), SessionError::BadNumber);
    }

    #[test]
    fn registry_maps_shortcuts_for_workspace_and_file_commands() {
        let registry = CommandRegistry::new();
        assert_eq!(registry.shortcut(0x54, true, false, false), Some(CommandRef::Workspace(WorkspaceCommand::NewTab)));
        assert_eq!(registry.shortcut(0x57, true, false, false), Some(CommandRef::Workspace(WorkspaceCommand::CloseTab)));
        assert_eq!(registry.shortcut(0x09, true, false, false), Some(CommandRef::Workspace(WorkspaceCommand::NextTab)));
        assert_eq!(registry.shortcut(0x09, true, true, false), Some(CommandRef::Workspace(WorkspaceCommand::PrevTab)));
        assert_eq!(registry.shortcut(0x50, true, true, false), Some(CommandRef::Workspace(WorkspaceCommand::TogglePalette)));
        assert_eq!(registry.shortcut(0x72, false, false, false), Some(CommandRef::Workspace(WorkspaceCommand::ToggleSplit)));
        assert_eq!(registry.shortcut(0xDC, true, false, false), Some(CommandRef::Workspace(WorkspaceCommand::ToggleSplit)));
        assert_eq!(registry.shortcut(0x35, true, false, false), Some(CommandRef::Workspace(WorkspaceCommand::ActivateTab(5))));
        assert_eq!(registry.shortcut(0x43, true, false, false), Some(CommandRef::File(FileCommand::Copy)));
        assert_eq!(registry.shortcut(0x43, true, true, false), Some(CommandRef::File(FileCommand::CopyPath)));
        assert_eq!(registry.shortcut(0x54, false, false, true), None);
    }

    #[test]
    fn fuzzy_search_prefers_substrings_then_subsequences() {
        let registry = CommandRegistry::new();
        let identity = |s: &str| s.to_string();
        let results = registry.search("tab", identity);
        assert!(!results.is_empty());
        assert_eq!(results[0].command, CommandRef::Workspace(WorkspaceCommand::NewTab));
        assert_eq!(results[0].positions, vec![4, 5, 6], "keyword overlap must not erase label highlights");
        assert!(results.iter().any(|m| m.command == CommandRef::Workspace(WorkspaceCommand::RenameTab)));
        let rename = results.iter().find(|m| m.command == CommandRef::Workspace(WorkspaceCommand::RenameTab)).unwrap();
        assert_eq!(rename.positions, vec![7, 8, 9]);
        let (score, positions) = fuzzy_match("nt", "New tab").expect("subsequence");
        assert!(score > 0);
        assert_eq!(positions, vec![0, 4]);
        let (substring_score, substring_positions) = fuzzy_match("tab", "New tab").expect("substring");
        assert_eq!(substring_positions, vec![4, 5, 6]);
        assert!(substring_score > score);
        assert!(registry.search("zzzz", identity).is_empty());
    }

    #[test]
    fn undo_redo_history_branches_and_evicts_oldest() {
        let mut stack = UndoStack::with_capacity(3);
        assert!(!stack.can_undo() && !stack.can_redo());
        let a = path(r"C:\A");
        let b = path(r"C:\B");
        let e1 = stack.record("New folder", UndoOp::NewFolder { path: a.clone() });
        let e2 = stack.record("Rename", UndoOp::Rename { from: a.clone(), to: b.clone() });
        let e3 = stack.record("Delete", UndoOp::Delete { paths: vec![b.clone()], permanent: false });
        assert_eq!((e1, e2, e3), (1, 2, 3));
        assert!(stack.can_undo() && !stack.can_redo());
        assert_eq!(stack.undo().unwrap().id, 3);
        assert!(stack.can_redo());
        assert_eq!(stack.undo().unwrap().id, 2);
        let e4 = stack.record("Copy", UndoOp::Copy { sources: vec![a.clone()], destination: b.clone() });
        assert_eq!(e4, 4);
        assert!(!stack.can_redo(), "recording after undo drops the redo branch");
        assert_eq!(stack.undo_depth(), 2);

        let mut capped = UndoStack::with_capacity(2);
        capped.record("one", UndoOp::NewFolder { path: a.clone() });
        capped.record("two", UndoOp::NewFolder { path: b.clone() });
        capped.record("three", UndoOp::NewFolder { path: a.clone() });
        assert_eq!(capped.entries().len(), 2);
        assert_eq!(capped.entries()[0].label, "two");
        assert_eq!(capped.undo().unwrap().label, "three");
        assert_eq!(capped.undo().unwrap().label, "two");
        assert!(capped.undo().is_none());
        assert_eq!(capped.redo().unwrap().label, "two");
    }

    #[test]
    fn sanitize_paths_drops_missing_tabs_and_falls_back_per_pane() {
        let mut ws = Workspace::new(path(r"C:\Gone1"));
        ws.open_tab(path(r"C:\Keep1"));
        ws.pin_tab(1, true);
        ws.open_tab(path(r"C:\Gone2"));
        ws.activate_tab(1);
        ws.toggle_split();
        ws.pane_mut(1).unwrap().set_active_path(&path(r"C:\RightGone"));

        let fallback = path(r"C:\Home");
        let changed = ws.sanitize_paths(&fallback, |p| p == Path::new(r"C:\Keep1"));
        assert!(changed);
        assert_eq!(ws.pane(0).unwrap().tabs.len(), 1);
        assert_eq!(ws.pane(0).unwrap().active_path(), Path::new(r"C:\Keep1"));
        assert!(ws.pane(0).unwrap().active_tab().pinned);
        assert_eq!(ws.pane(1).unwrap().tabs.len(), 1);
        assert_eq!(ws.pane(1).unwrap().active_path(), fallback.as_path());
        assert_ne!(ws.pane(0).unwrap().active_tab().id, ws.pane(1).unwrap().active_tab().id);
    }

    #[test]
    fn activate_or_open_tab_reuses_case_insensitive_match_or_appends() {
        let mut ws = Workspace::new(path(r"C:\Projects\Smooth"));
        ws.open_tab(path(r"C:\Projects\Design"));
        ws.activate_tab(0);

        let reused = ws.activate_or_open_tab(path(r"c:\projects\design\"));
        assert_eq!(ws.active_pane().tabs.len(), 2);
        assert_eq!(ws.active_pane().active, 1);
        assert_eq!(ws.active_tab().id, reused);

        let opened = ws.activate_or_open_tab(path(r"C:\Projects\NewFolder"));
        assert_eq!(ws.active_pane().tabs.len(), 3);
        assert_eq!(ws.active_pane().active, 2);
        assert_eq!(ws.active_tab().id, opened);
        assert_eq!(ws.active_path(), Path::new(r"C:\Projects\NewFolder"));
    }

    #[test]
    fn settings_and_hidden_files_shortcuts_and_palette_entries_resolve() {
        let reg = CommandRegistry::new();
        assert_eq!(reg.shortcut(0xBC, true, false, false), Some(CommandRef::Workspace(WorkspaceCommand::OpenSettings)));
        assert_eq!(reg.shortcut(0x48, true, false, false), Some(CommandRef::Workspace(WorkspaceCommand::ToggleHiddenFiles)));
        assert_eq!(reg.shortcut(0xBC, true, true, false), None);
        assert_eq!(reg.shortcut(0x48, false, false, true), None);

        let settings = reg.search("settings", |s| s.to_string());
        assert!(settings.iter().any(|m| m.command == CommandRef::Workspace(WorkspaceCommand::OpenSettings)));
        let hidden = reg.search("hidden", |s| s.to_string());
        assert!(hidden.iter().any(|m| m.command == CommandRef::Workspace(WorkspaceCommand::ToggleHiddenFiles)));
    }
}
