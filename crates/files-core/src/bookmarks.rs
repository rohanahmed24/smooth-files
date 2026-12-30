//! Pure sidebar bookmark model and deterministic versioned text codec.
//! No Win32 calls and no filesystem I/O here.

use crate::workspace::title_from_path;
use std::fmt;
use std::path::{Path, PathBuf};

pub const BOOKMARKS_VERSION: u32 = 1;
const BOOKMARKS_HEADER: &str = "smooth-files-bookmarks";

/// Normalize a Windows path into a case-insensitive comparison key.
/// Normalizes `/` to `\`, strips redundant trailing backslashes except for drive roots
/// (`C:\`) and bare root (`\`), and lowercases for Windows case-insensitive matching.
pub fn normalize_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('/', "\\");
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let bytes = trimmed.as_bytes();
    let mut s = trimmed.to_owned();
    // Preserve drive root `C:\` and bare `\`.
    while s.len() > 1 && s.ends_with('\\') {
        if s.len() == 3 && bytes.get(1) == Some(&b':') {
            break;
        }
        // Preserve UNC share root `\\server\share\`? Strip trailing slash so `\\server\share\`
        // and `\\server\share` normalize to the same key.
        s.pop();
    }
    // Canonicalize bare drive `C:` to `C:\` only if it had a trailing slash? Leave `C:` distinct
    // from `C:\` or canonicalize `C:\` consistently; Windows drive roots have trailing `\`.
    s.to_lowercase()
}

/// Windows case-insensitive path equality used for bookmark deduplication and selection matching.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let ka = normalize_path_key(a);
    let kb = normalize_path_key(b);
    !ka.is_empty() && ka == kb
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bookmark {
    pub path: PathBuf,
    pub label: Option<String>,
}

impl Bookmark {
    pub fn new(path: PathBuf) -> Self {
        Self { path, label: None }
    }

    pub fn with_label(path: PathBuf, label: impl Into<String>) -> Self {
        Self { path, label: clean_label(Some(label.into())) }
    }

    /// Display label for the sidebar: custom label when set, otherwise the folder name via
    /// `workspace::title_from_path`. Never empty.
    pub fn display_title(&self) -> String {
        if let Some(label) = self.label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            label.to_owned()
        } else {
            title_from_path(&self.path)
        }
    }
}

fn clean_label(label: Option<String>) -> Option<String> {
    label.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BookmarkList {
    items: Vec<Bookmark>,
}

impl BookmarkList {
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    pub fn items(&self) -> &[Bookmark] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn index_of(&self, path: &Path) -> Option<usize> {
        let key = normalize_path_key(path);
        if key.is_empty() {
            return None;
        }
        self.items.iter().position(|b| normalize_path_key(&b.path) == key)
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.index_of(path).is_some()
    }

    /// Add a bookmark with Windows case-insensitive deduplication.
    /// Returns `true` if added, `false` if the path is empty or already pinned.
    pub fn add(&mut self, path: PathBuf, label: Option<String>) -> bool {
        let key = normalize_path_key(&path);
        if key.is_empty() || self.items.iter().any(|b| normalize_path_key(&b.path) == key) {
            return false;
        }
        self.items.push(Bookmark { path, label: clean_label(label) });
        true
    }

    /// Remove a bookmark matching `path` case-insensitively. Returns `true` if removed.
    pub fn remove(&mut self, path: &Path) -> bool {
        let Some(index) = self.index_of(path) else {
            return false;
        };
        self.items.remove(index);
        true
    }

    pub fn remove_at(&mut self, index: usize) -> Option<Bookmark> {
        if index < self.items.len() {
            Some(self.items.remove(index))
        } else {
            None
        }
    }

    /// Toggle a folder bookmark. Returns `true` if now pinned, `false` if removed (or invalid).
    pub fn toggle(&mut self, path: PathBuf) -> bool {
        if self.remove(&path) {
            false
        } else {
            self.add(path, None)
        }
    }

    pub fn move_up(&mut self, index: usize) -> bool {
        if index == 0 || index >= self.items.len() {
            return false;
        }
        self.items.swap(index - 1, index);
        true
    }

    pub fn move_down(&mut self, index: usize) -> bool {
        if index + 1 >= self.items.len() {
            return false;
        }
        self.items.swap(index, index + 1);
        true
    }

    pub fn reorder(&mut self, from: usize, to: usize) -> bool {
        if from >= self.items.len() || to >= self.items.len() || from == to {
            return false;
        }
        let item = self.items.remove(from);
        self.items.insert(to, item);
        true
    }

    pub fn retain(&mut self, f: impl FnMut(&Bookmark) -> bool) {
        self.items.retain(f);
    }

    /// Deterministic, versioned text form matching `workspace.rs` escaping (`\\`, `\t`, `\n`, `\r`).
    pub fn to_text(&self) -> String {
        let mut out = format!("{BOOKMARKS_HEADER}\t{BOOKMARKS_VERSION}\n");
        for item in &self.items {
            let path = escape(&item.path.to_string_lossy());
            let label = item.label.as_deref().map(escape).unwrap_or_default();
            out.push_str(&format!("bookmark\t{path}\t{label}\n"));
        }
        out
    }

    pub fn from_text(text: &str) -> Result<Self, BookmarkError> {
        let mut lines = text.lines();
        let header = lines.next().ok_or(BookmarkError::BadHeader)?;
        let header_fields: Vec<&str> = header.split('\t').collect();
        if header_fields.len() != 2 || header_fields[0] != BOOKMARKS_HEADER {
            return Err(BookmarkError::BadHeader);
        }
        if header_fields[1] != "1" {
            let version = header_fields[1].parse::<u32>().map_err(|_| BookmarkError::BadNumber)?;
            return Err(BookmarkError::UnsupportedVersion(version));
        }
        let mut list = BookmarkList::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() != 3 || fields[0] != "bookmark" {
                return Err(BookmarkError::BadLine);
            }
            let raw_path = unescape(fields[1])?;
            if raw_path.trim().is_empty() {
                return Err(BookmarkError::EmptyPath);
            }
            let raw_label = unescape(fields[2])?;
            let label = clean_label(Some(raw_label));
            let _ = list.add(PathBuf::from(raw_path), label);
        }
        Ok(list)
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

fn unescape(text: &str) -> Result<String, BookmarkError> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                _ => return Err(BookmarkError::BadEscape),
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BookmarkError {
    BadHeader,
    UnsupportedVersion(u32),
    BadNumber,
    BadLine,
    BadEscape,
    EmptyPath,
}

impl fmt::Display for BookmarkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for BookmarkError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_dedups_case_insensitively_and_ignores_trailing_slash() {
        let mut list = BookmarkList::new();
        assert!(list.add(PathBuf::from(r"C:\Projects\Smooth"), None));
        assert!(!list.add(PathBuf::from(r"c:\projects\smooth"), None));
        assert!(!list.add(PathBuf::from(r"C:\PROJECTS\SMOOTH\"), None));
        assert!(!list.add(PathBuf::from("C:/Projects/Smooth/"), None));
        assert!(!list.add(PathBuf::from("   "), None));
        assert_eq!(list.len(), 1);
        assert!(list.contains(Path::new(r"c:\projects\smooth\")));
        assert!(list.remove(Path::new(r"C:\PROJECTS\smooth")));
        assert!(list.is_empty());
    }

    #[test]
    fn drive_root_and_display_title_fallback() {
        let root = Bookmark::new(PathBuf::from(r"C:\"));
        assert_eq!(root.display_title(), r"C:\");
        let named = Bookmark::new(PathBuf::from(r"C:\Users\Ada\প্রকল্প নথি"));
        assert_eq!(named.display_title(), "প্রকল্প নথি");
        let custom = Bookmark::with_label(PathBuf::from(r"C:\Projects\smooth"), "  Smooth App  ");
        assert_eq!(custom.display_title(), "Smooth App");
        let blank_label = Bookmark::with_label(PathBuf::from(r"C:\Projects\smooth"), "   ");
        assert_eq!(blank_label.label, None);
        assert_eq!(blank_label.display_title(), "smooth");
    }

    #[test]
    fn reorder_up_and_down_respect_bounds() {
        let mut list = BookmarkList::new();
        list.add(PathBuf::from(r"C:\A"), None);
        list.add(PathBuf::from(r"C:\B"), None);
        list.add(PathBuf::from(r"C:\C"), None);
        assert!(!list.move_up(0));
        assert!(!list.move_down(2));
        assert!(!list.move_up(9));
        assert!(!list.move_down(9));
        assert!(list.move_up(2));
        assert_eq!(list.items().iter().map(|b| b.display_title()).collect::<Vec<_>>(), vec!["A", "C", "B"]);
        assert!(list.move_down(0));
        assert_eq!(list.items().iter().map(|b| b.display_title()).collect::<Vec<_>>(), vec!["C", "A", "B"]);
        assert!(list.reorder(2, 0));
        assert_eq!(list.items().iter().map(|b| b.display_title()).collect::<Vec<_>>(), vec!["B", "C", "A"]);
        assert!(!list.reorder(1, 1));
    }

    #[test]
    fn toggle_adds_and_removes_case_insensitively() {
        let mut list = BookmarkList::new();
        assert!(list.toggle(PathBuf::from(r"D:\Work\Design")));
        assert!(list.contains(Path::new(r"d:\work\design")));
        assert!(!list.toggle(PathBuf::from(r"d:\work\design\")));
        assert!(list.is_empty());
    }

    #[test]
    fn roundtrip_unicode_bengali_and_escapes() {
        let mut list = BookmarkList::new();
        list.add(PathBuf::from(r"C:\Projects\smooth"), None);
        list.add(PathBuf::from(r"C:\Users\রহন\প্রকল্প নথি"), None);
        list.add(PathBuf::from(r"D:\Notes\tab\here"), Some("My\tLabel\nLine2\r\\End".into()));
        list.add(PathBuf::from(r"\\server\share\বাংলা"), Some("নেটওয়ার্ক ড্রাইভ".into()));

        let text = list.to_text();
        assert!(text.starts_with("smooth-files-bookmarks\t1\n"));
        let restored = BookmarkList::from_text(&text).expect("round-trip bookmarks");
        assert_eq!(restored, list);
        assert_eq!(restored.to_text(), text);
        assert_eq!(restored.items()[1].display_title(), "প্রকল্প নথি");
        assert_eq!(restored.items()[2].display_title(), "My\tLabel\nLine2\r\\End");
        assert_eq!(restored.items()[3].display_title(), "নেটওয়ার্ক ড্রাইভ");
    }

    #[test]
    fn empty_list_roundtrips() {
        let list = BookmarkList::new();
        let text = list.to_text();
        assert_eq!(text, "smooth-files-bookmarks\t1\n");
        assert_eq!(BookmarkList::from_text(&text).unwrap(), list);
    }

    #[test]
    fn from_text_dedups_and_rejects_malformed_input() {
        let dup = "smooth-files-bookmarks\t1\nbookmark\tC:\\\\A\tFirst\nbookmark\tc:\\\\a\\\\\tSecond\n";
        let loaded = BookmarkList::from_text(dup).expect("dedup on load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.items()[0].display_title(), "First");

        assert_eq!(BookmarkList::from_text("").unwrap_err(), BookmarkError::BadHeader);
        assert_eq!(BookmarkList::from_text("wrong\t1\n").unwrap_err(), BookmarkError::BadHeader);
        assert_eq!(BookmarkList::from_text("smooth-files-bookmarks\t2\n").unwrap_err(), BookmarkError::UnsupportedVersion(2));
        assert_eq!(BookmarkList::from_text("smooth-files-bookmarks\tx\n").unwrap_err(), BookmarkError::BadNumber);
        assert_eq!(BookmarkList::from_text("smooth-files-bookmarks\t1\nbadline\n").unwrap_err(), BookmarkError::BadLine);
        assert_eq!(BookmarkList::from_text("smooth-files-bookmarks\t1\nbookmark\tC:\\q\t\n").unwrap_err(), BookmarkError::BadEscape);
        assert_eq!(BookmarkList::from_text("smooth-files-bookmarks\t1\nbookmark\t   \tlabel\n").unwrap_err(), BookmarkError::EmptyPath);
    }
}
