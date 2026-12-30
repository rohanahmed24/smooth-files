//! Pure Fluent context-menu model: entries, enablement, placement and keyboard stepping.
//! No Win32 calls; the view owns timing and the host supplies clipboard capability.

use smooth_core::files::command::FileCommand;
use smooth_core::i18n::tr;
use smooth_core::rect;
use smooth_core::Rect;

pub const WIDTH: f32 = 280.0;
pub const ITEM_H: f32 = 32.0;
pub const SEP_H: f32 = 9.0;
pub const PAD_Y: f32 = 6.0;
pub const MARGIN: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuKind {
    Item,
    Canvas,
    Bookmark,
    SearchResult,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    Open,
    Copy,
    Cut,
    Paste,
    Rename,
    Delete,
    DeletePermanently,
    CopyPath,
    OpenTerminal,
    RevealExplorer,
    NewFolder,
    Refresh,
    OpenExplorer,
    PinToSidebar,
    UnpinFromSidebar,
    BookmarkOpen,
    BookmarkOpenNewTab,
    BookmarkMoveUp,
    BookmarkMoveDown,
    BookmarkRemove,
    SearchOpen,
    SearchRevealInFolder,
    SearchOpenNewTab,
    SearchCopyPath,
    MoreOptions,
    ExtractHere,
    ExtractToFolder,
    CompressZip,
}

impl MenuAction {
    /// Actions that map onto the shared command dispatcher. Open, terminal launch and Explorer
    /// reveal use the menu anchor directly in the view so a right-click on a non-selected row
    /// never acts on a stale selection.
    pub fn command(self) -> Option<FileCommand> {
        Some(match self {
            Self::Open => FileCommand::Open,
            Self::Copy => FileCommand::Copy,
            Self::Cut => FileCommand::Cut,
            Self::Paste => FileCommand::Paste,
            Self::Rename => FileCommand::Rename,
            Self::Delete => FileCommand::Delete,
            Self::DeletePermanently => FileCommand::DeletePermanently,
            Self::CopyPath => FileCommand::CopyPath,
            Self::OpenTerminal => FileCommand::OpenInTerminal,
            Self::RevealExplorer => FileCommand::RevealInExplorer,
            Self::OpenExplorer => FileCommand::OpenInExplorer,
            Self::ExtractHere => FileCommand::ExtractHere,
            Self::ExtractToFolder => FileCommand::ExtractToFolder,
            Self::CompressZip => FileCommand::CompressZip,
            Self::NewFolder => FileCommand::NewFolder,
            Self::Refresh => FileCommand::Refresh,
            Self::PinToSidebar
            | Self::UnpinFromSidebar
            | Self::BookmarkOpen
            | Self::BookmarkOpenNewTab
            | Self::BookmarkMoveUp
            | Self::BookmarkMoveDown
            | Self::BookmarkRemove
            | Self::SearchOpen
            | Self::SearchRevealInFolder
            | Self::SearchOpenNewTab
            | Self::SearchCopyPath
            | Self::MoreOptions => return None,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuContext {
    pub selected: usize,
    pub clipboard_has_files: bool,
    pub single_folder: bool,
    pub bookmarked: bool,
    pub can_move_up: bool,
    pub can_move_down: bool,
    pub all_archives: bool,
    pub can_compress: bool,
    pub archive_stem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    pub action: MenuAction,
    pub label: String,
    pub shortcut: &'static str,
    pub enabled: bool,
    pub separator_before: bool,
}

fn entry(action: MenuAction, label: impl Into<String>, shortcut: &'static str, enabled: bool, separator_before: bool) -> MenuEntry {
    MenuEntry { action, label: label.into(), shortcut, enabled, separator_before }
}

/// Build the required item, empty-canvas or bookmark menu. Enablement is capability-only here;
/// callers refresh clipboard capability before opening and during hover/input.
pub fn entries_for(kind: MenuKind, ctx: MenuContext) -> Vec<MenuEntry> {
    match kind {
        MenuKind::Item => {
            let mut out = vec![
                entry(MenuAction::Open, tr("Open"), "Enter", ctx.selected == 1, false),
                entry(MenuAction::Copy, tr("Copy"), "Ctrl+C", ctx.selected > 0, true),
                entry(MenuAction::Cut, tr("Cut"), "Ctrl+X", ctx.selected > 0, false),
                entry(MenuAction::Paste, tr("Paste"), "Ctrl+V", ctx.clipboard_has_files, false),
                entry(MenuAction::Rename, tr("Rename"), "F2", ctx.selected == 1, true),
                entry(MenuAction::Delete, tr("Delete"), "Del", ctx.selected > 0, false),
                entry(MenuAction::DeletePermanently, tr("Delete permanently"), "Shift+Del", ctx.selected > 0, false),
                entry(MenuAction::CopyPath, tr("Copy path"), "Ctrl+Shift+C", ctx.selected > 0, true),
                entry(MenuAction::OpenTerminal, tr("Open in Terminal"), "", true, false),
                entry(MenuAction::RevealExplorer, tr("Reveal in Explorer"), "", true, false),
            ];
            if ctx.selected == 1 && ctx.single_folder {
                if ctx.bookmarked {
                    out.push(entry(MenuAction::UnpinFromSidebar, tr("Remove from sidebar"), "", true, false));
                } else {
                    out.push(entry(MenuAction::PinToSidebar, tr("Pin to sidebar"), "", true, false));
                }
            }
            if ctx.selected > 0 && ctx.all_archives {
                out.push(entry(MenuAction::ExtractHere, tr("Extract here"), "", true, true));
                if ctx.selected == 1 {
                    let label = match ctx.archive_stem.as_deref() {
                        Some(stem) => tr("Extract to {}\\").replace("{}", stem),
                        None => tr("Extract to folder").to_string(),
                    };
                    out.push(entry(MenuAction::ExtractToFolder, label, "", true, false));
                }
            }
            if ctx.selected > 0 && ctx.can_compress {
                out.push(entry(MenuAction::CompressZip, tr("Compress to ZIP"), "", true, true));
            }
            out.push(entry(MenuAction::MoreOptions, tr("More options"), "", ctx.selected > 0, true));
            out
        }
        MenuKind::Canvas => {
            let pin =
                if ctx.bookmarked { entry(MenuAction::UnpinFromSidebar, tr("Remove from sidebar"), "", true, false) } else { entry(MenuAction::PinToSidebar, tr("Pin to sidebar"), "", true, false) };
            vec![
                entry(MenuAction::Paste, tr("Paste"), "Ctrl+V", ctx.clipboard_has_files, false),
                entry(MenuAction::NewFolder, tr("New folder"), "Ctrl+Shift+N", true, false),
                entry(MenuAction::Refresh, tr("Refresh"), "F5", true, false),
                entry(MenuAction::OpenTerminal, tr("Open in Terminal"), "", true, true),
                entry(MenuAction::OpenExplorer, tr("Open in Explorer"), "", true, false),
                pin,
                entry(MenuAction::MoreOptions, tr("More options"), "", true, true),
            ]
        }
        MenuKind::Bookmark => vec![
            entry(MenuAction::BookmarkOpen, tr("Open"), "", true, false),
            entry(MenuAction::BookmarkOpenNewTab, tr("Open in new tab"), "", true, false),
            entry(MenuAction::BookmarkMoveUp, tr("Move up"), "", ctx.can_move_up, true),
            entry(MenuAction::BookmarkMoveDown, tr("Move down"), "", ctx.can_move_down, false),
            entry(MenuAction::BookmarkRemove, tr("Remove bookmark"), "", true, true),
        ],
        MenuKind::SearchResult => vec![
            entry(MenuAction::SearchOpen, tr("Open"), "Enter", true, false),
            entry(MenuAction::SearchRevealInFolder, tr("Reveal in folder"), "", true, false),
            entry(MenuAction::SearchOpenNewTab, tr("Open in new tab"), "", true, false),
            entry(MenuAction::SearchCopyPath, tr("Copy path"), "Ctrl+Shift+C", true, true),
        ],
    }
}

#[allow(dead_code)]
pub fn entries(kind: MenuKind, selected: usize, clipboard_has_files: bool) -> Vec<MenuEntry> {
    entries_for(kind, MenuContext { selected, clipboard_has_files, ..Default::default() })
}

pub fn height(entries: &[MenuEntry]) -> f32 {
    PAD_Y * 2.0 + entries.len() as f32 * ITEM_H + entries.iter().filter(|e| e.separator_before).count() as f32 * SEP_H
}

#[derive(Clone, Debug, PartialEq)]
pub struct MenuLayout {
    pub rect: Rect,
    pub items: Vec<Rect>,
    pub separators: Vec<f32>,
}

/// Place the card near the pointer, flipping left/up when it would cross the viewport edge and
/// clamping again so it never leaves the client area. Tiny viewports shrink the card to fit width.
pub fn layout(anchor_x: f32, anchor_y: f32, viewport_w: f32, viewport_h: f32, entries: &[MenuEntry]) -> MenuLayout {
    let vw = viewport_w.max(0.0);
    let vh = viewport_h.max(0.0);
    let total_h = height(entries);
    let w = WIDTH.min((vw - MARGIN * 2.0).max(0.0));
    let min_x = if vw >= w + MARGIN * 2.0 { MARGIN } else { 0.0 };
    let max_x = (vw - w - MARGIN).max(min_x);
    let mut x = if anchor_x + w > vw - MARGIN { anchor_x - w } else { anchor_x };
    x = x.clamp(min_x, max_x);

    let min_y = if vh >= total_h + MARGIN * 2.0 { MARGIN } else { 0.0 };
    let max_y = (vh - total_h - MARGIN).max(min_y);
    let mut y = if anchor_y + total_h > vh - MARGIN { anchor_y - total_h } else { anchor_y };
    y = y.clamp(min_y, max_y);

    let card = rect(x, y, w, total_h);
    let mut items = Vec::with_capacity(entries.len());
    let mut separators = Vec::new();
    let mut cursor = card.y + PAD_Y;
    for e in entries {
        if e.separator_before {
            separators.push(cursor + SEP_H * 0.5);
            cursor += SEP_H;
        }
        items.push(rect(card.x + 4.0, cursor, (card.w - 8.0).max(0.0), ITEM_H));
        cursor += ITEM_H;
    }
    MenuLayout { rect: card, items, separators }
}

impl MenuLayout {
    /// Hit-test a row (including disabled rows so the caller can distinguish a padding click).
    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        self.items.iter().position(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
    }
}

pub fn first_enabled(entries: &[MenuEntry]) -> Option<usize> {
    entries.iter().position(|e| e.enabled)
}

/// Move focus up/down, wrapping and skipping disabled rows and dividers.
pub fn step(entries: &[MenuEntry], current: usize, dir: i32) -> Option<usize> {
    let n = entries.len();
    if n == 0 || entries.iter().all(|e| !e.enabled) {
        return None;
    }
    let mut i = current.min(n - 1) as isize;
    for _ in 0..n {
        i = (i + dir as isize).rem_euclid(n as isize);
        if entries[i as usize].enabled {
            return Some(i as usize);
        }
    }
    None
}

pub fn first(entries: &[MenuEntry]) -> Option<usize> {
    (0..entries.len()).find(|&i| entries[i].enabled)
}

pub fn last(entries: &[MenuEntry]) -> Option<usize> {
    (0..entries.len()).rev().find(|&i| entries[i].enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_lang_english() {
        smooth_core::i18n::set_language("en");
    }

    #[test]
    fn item_enablement_matrix() {
        set_lang_english();
        let none = entries(MenuKind::Item, 0, false);
        assert_eq!(none.len(), 11);
        assert!(none.iter().all(|e| !e.enabled || matches!(e.action, MenuAction::OpenTerminal | MenuAction::RevealExplorer)));
        let canvas_none = entries(MenuKind::Canvas, 0, false);
        assert!(canvas_none.last().unwrap().action == MenuAction::MoreOptions && canvas_none.last().unwrap().separator_before);
        let one = entries(MenuKind::Item, 1, false);
        assert!(one.iter().find(|e| e.action == MenuAction::Open).unwrap().enabled);
        assert!(one.iter().find(|e| e.action == MenuAction::Rename).unwrap().enabled);
        assert!(one.iter().find(|e| e.action == MenuAction::Delete).unwrap().enabled);
        assert!(!one.iter().find(|e| e.action == MenuAction::Paste).unwrap().enabled);
        let many = entries(MenuKind::Item, 3, true);
        assert!(!many.iter().find(|e| e.action == MenuAction::Open).unwrap().enabled);
        assert!(!many.iter().find(|e| e.action == MenuAction::Rename).unwrap().enabled);
        assert!(many.iter().find(|e| e.action == MenuAction::Delete).unwrap().enabled);
        assert!(many.iter().find(|e| e.action == MenuAction::Paste).unwrap().enabled);
        assert!(many.iter().find(|e| e.action == MenuAction::Copy).unwrap().enabled);
    }

    #[test]
    fn canvas_enablement_matrix() {
        set_lang_english();
        let no = entries(MenuKind::Canvas, 0, false);
        assert_eq!(no.len(), 7);
        assert!(!no[0].enabled);
        assert!(!no[0].separator_before);
        assert!(no[3].separator_before);
        assert_eq!(no[5].action, MenuAction::PinToSidebar);
        assert!(no[5].enabled);
        let pinned = entries_for(MenuKind::Canvas, MenuContext { bookmarked: true, ..Default::default() });
        assert_eq!(pinned[5].action, MenuAction::UnpinFromSidebar);
        let yes = entries(MenuKind::Canvas, 2, true);
        assert!(yes[0].enabled);
        assert!(yes.iter().filter(|e| e.action != MenuAction::Paste).all(|e| e.enabled));
    }

    #[test]
    fn folder_item_and_bookmark_menus_reflect_pin_and_order_state() {
        set_lang_english();
        let folder_unpinned = entries_for(MenuKind::Item, MenuContext { selected: 1, clipboard_has_files: false, single_folder: true, bookmarked: false, ..Default::default() });
        assert!(folder_unpinned.iter().any(|e| e.action == MenuAction::PinToSidebar && e.enabled));
        let folder_pinned = entries_for(MenuKind::Item, MenuContext { selected: 1, clipboard_has_files: false, single_folder: true, bookmarked: true, ..Default::default() });
        assert!(folder_pinned.iter().any(|e| e.action == MenuAction::UnpinFromSidebar && e.enabled));
        let file_item = entries_for(MenuKind::Item, MenuContext { selected: 1, clipboard_has_files: false, single_folder: false, bookmarked: false, ..Default::default() });
        assert!(!file_item.iter().any(|e| matches!(e.action, MenuAction::PinToSidebar | MenuAction::UnpinFromSidebar)));

        let bm = entries_for(MenuKind::Bookmark, MenuContext { can_move_up: false, can_move_down: true, ..Default::default() });
        assert_eq!(
            bm.iter().map(|e| (e.action, e.enabled)).collect::<Vec<_>>(),
            vec![
                (MenuAction::BookmarkOpen, true),
                (MenuAction::BookmarkOpenNewTab, true),
                (MenuAction::BookmarkMoveUp, false),
                (MenuAction::BookmarkMoveDown, true),
                (MenuAction::BookmarkRemove, true),
            ]
        );
    }

    #[test]
    fn layout_clamps_at_all_edges_and_never_clips() {
        set_lang_english();
        let e = entries(MenuKind::Item, 1, true);
        let l = layout(990.0, 670.0, 1000.0, 680.0, &e);
        assert!(l.rect.x >= 0.0 && l.rect.y >= 0.0);
        assert!(l.rect.x + l.rect.w <= 1000.0 - MARGIN + 0.01);
        assert!(l.rect.y + l.rect.h <= 680.0 - MARGIN + 0.01);
        assert!(l.items.iter().all(|r| r.x >= l.rect.x && r.x + r.w <= l.rect.x + l.rect.w + 0.01));
        let top = layout(2.0, 2.0, 1000.0, 680.0, &e);
        assert!(top.rect.x >= MARGIN && top.rect.y >= MARGIN);
        let canvas = layout(2.0, 668.0, 1000.0, 680.0, &entries(MenuKind::Canvas, 0, true));
        assert!(canvas.rect.y + canvas.rect.h <= 672.0 + 0.01);
    }

    #[test]
    fn tiny_viewport_stays_inside() {
        set_lang_english();
        let e = entries(MenuKind::Canvas, 0, false);
        let l = layout(190.0, 140.0, 200.0, 150.0, &e);
        assert!(l.rect.x >= 0.0 && l.rect.w <= 200.0);
        assert!(l.rect.x + l.rect.w <= 200.0 + 0.01);
        assert_eq!(l.items.len(), 7);
    }

    #[test]
    fn navigation_skips_disabled_entries_and_wraps() {
        set_lang_english();
        let e = entries(MenuKind::Item, 1, false);
        // 0 Open, 1 Copy, 2 Cut, 3 Paste(disabled), 4 Rename, 5 Delete, 6 DeletePermanently, 7 CopyPath, 8 Terminal, 9 Reveal, 10 More options
        assert_eq!(first_enabled(&e), Some(0));
        assert_eq!(step(&e, 2, 1), Some(4));
        assert_eq!(step(&e, 4, -1), Some(2));
        assert_eq!(step(&e, 10, 1), Some(0));
        assert_eq!(step(&e, 0, -1), Some(10));
        assert_eq!(last(&e), Some(10));
        assert_eq!(entries(MenuKind::Item, 1, false).last().unwrap().action, MenuAction::MoreOptions);
        let all_off: Vec<MenuEntry> = vec![MenuEntry { action: MenuAction::Paste, label: "x".into(), shortcut: "", enabled: false, separator_before: false }];
        assert_eq!(first_enabled(&all_off), None);
        assert_eq!(step(&all_off, 0, 1), None);
    }

    #[test]
    fn hit_test_shared_by_paint_and_input() {
        set_lang_english();
        let e = entries(MenuKind::Canvas, 0, true);
        let l = layout(100.0, 100.0, 1000.0, 680.0, &e);
        for (i, r) in l.items.iter().enumerate() {
            assert_eq!(l.hit(r.x + 5.0, r.y + 5.0), Some(i));
        }
        assert_eq!(l.hit(l.rect.x + 1.0, l.rect.y + 1.0), None);
        assert_eq!(l.hit(999.0, 999.0), None);
    }
}
