//! Atomic local persistence for Smooth Files workspace sessions and sidebar bookmarks.
//!
//! Files live under `%LOCALAPPDATA%\SmoothFiles\` by default, overridable via
//! `SMOOTH_FILES_DATA_DIR`. Explicit `&Path` helpers keep all automated tests isolated inside
//! `target\`.

use smooth_core::bookmarks::BookmarkList;
use smooth_core::config::{AppConfig, StartupMode};
use smooth_core::workspace::Workspace;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use windows::core::HSTRING;
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};

pub const SESSION_FILE: &str = "session.txt";
pub const BOOKMARKS_FILE: &str = "bookmarks.txt";
pub const CONFIG_FILE: &str = "config.toml";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Resolve the persistence directory: `SMOOTH_FILES_DATA_DIR` if set and non-empty, otherwise
/// `%LOCALAPPDATA%\SmoothFiles`.
pub fn data_dir() -> Option<PathBuf> {
    if let Some(over) = std::env::var_os("SMOOTH_FILES_DATA_DIR") {
        if !over.is_empty() {
            return Some(PathBuf::from(over));
        }
    }
    let local = std::env::var_os("LOCALAPPDATA")?;
    if local.is_empty() {
        return None;
    }
    Some(PathBuf::from(local).join("SmoothFiles"))
}

/// Write UTF-8 text atomically via a unique sibling temp file + `MoveFileExW` replace.
pub fn write_atomic(path: &Path, content: &str) -> io::Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "target path has no parent directory"))?;
    fs::create_dir_all(parent)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("data");
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp = parent.join(format!(".{name}.tmp.{pid}.{seq}"));

    let write_res = (|| -> io::Result<()> {
        let mut file = File::create(&tmp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    let src = HSTRING::from(tmp.as_os_str());
    let dst = HSTRING::from(path.as_os_str());
    let replaced = unsafe { MoveFileExW(&src, &dst, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) };
    if let Err(err) = replaced {
        let _ = fs::remove_file(&tmp);
        return Err(io::Error::from_raw_os_error(err.code().0));
    }
    Ok(())
}

pub fn save_session_to(dir: &Path, workspace: &Workspace) -> io::Result<()> {
    write_atomic(&dir.join(SESSION_FILE), &workspace.to_session_text())
}

pub fn load_session_from(dir: &Path) -> Option<Workspace> {
    let text = fs::read_to_string(dir.join(SESSION_FILE)).ok()?;
    Workspace::from_session_text(&text).ok()
}

pub fn save_bookmarks_to(dir: &Path, bookmarks: &BookmarkList) -> io::Result<()> {
    write_atomic(&dir.join(BOOKMARKS_FILE), &bookmarks.to_text())
}

pub fn load_bookmarks_from(dir: &Path) -> BookmarkList {
    let Ok(text) = fs::read_to_string(dir.join(BOOKMARKS_FILE)) else {
        return BookmarkList::new();
    };
    BookmarkList::from_text(&text).unwrap_or_default()
}

pub fn save_config_to(dir: &Path, config: &AppConfig) -> io::Result<()> {
    write_atomic(&dir.join(CONFIG_FILE), &config.to_toml())
}

pub fn load_config_from(dir: &Path) -> AppConfig {
    let Ok(text) = fs::read_to_string(dir.join(CONFIG_FILE)) else {
        return AppConfig::default();
    };
    AppConfig::from_toml(&text)
}

pub fn save_session(workspace: &Workspace) -> io::Result<()> {
    let Some(dir) = data_dir() else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no data directory"));
    };
    save_session_to(&dir, workspace)
}

pub fn save_bookmarks(bookmarks: &BookmarkList) -> io::Result<()> {
    let Some(dir) = data_dir() else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no data directory"));
    };
    save_bookmarks_to(&dir, bookmarks)
}

pub fn load_bookmarks() -> BookmarkList {
    data_dir().map(|dir| load_bookmarks_from(&dir)).unwrap_or_default()
}

pub fn save_config(config: &AppConfig) -> io::Result<()> {
    let Some(dir) = data_dir() else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no data directory"));
    };
    save_config_to(&dir, config)
}

pub fn load_config() -> AppConfig {
    data_dir().map(|dir| load_config_from(&dir)).unwrap_or_default()
}

/// Restore the startup workspace from `dir`, dropping missing/deleted folders while keeping at
/// least one valid tab per pane. When `explicit_folder` is supplied, saved tabs are preserved and
/// the requested folder is activated (if already open) or appended as a new tab.
///
/// Returns `(workspace, modified)` where `modified` indicates the restored session changed on load
/// and should be persisted.
pub fn resolve_startup_workspace_in(dir: &Path, explicit_folder: Option<PathBuf>, fallback_home: &Path) -> (Workspace, bool) {
    resolve_startup_workspace_with(dir, explicit_folder, fallback_home, |p| p.is_dir())
}

fn resolve_startup_workspace_with(dir: &Path, explicit_folder: Option<PathBuf>, fallback_home: &Path, exists: impl FnMut(&Path) -> bool) -> (Workspace, bool) {
    if let Some(mut restored) = load_session_from(dir) {
        let sanitized = restored.sanitize_paths(fallback_home, exists);
        if let Some(folder) = explicit_folder {
            restored.activate_or_open_tab(folder);
            (restored, true)
        } else {
            (restored, sanitized)
        }
    } else {
        let initial = explicit_folder.unwrap_or_else(|| fallback_home.to_path_buf());
        (Workspace::new(initial), false)
    }
}

#[allow(dead_code)]
pub fn resolve_startup_workspace(explicit_folder: Option<PathBuf>, fallback_home: &Path) -> (Workspace, bool) {
    match data_dir() {
        Some(dir) => resolve_startup_workspace_in(&dir, explicit_folder, fallback_home),
        None => {
            let initial = explicit_folder.unwrap_or_else(|| fallback_home.to_path_buf());
            (Workspace::new(initial), false)
        }
    }
}

/// Resolve startup workspace according to the configured `StartupMode`.
/// Explicit folder arguments always open that folder; when `RestoreSession` is selected,
/// saved tabs are preserved alongside the explicit folder.
pub fn resolve_startup_workspace_for_mode_in(dir: &Path, mode: &StartupMode, explicit_folder: Option<PathBuf>, fallback_home: &Path) -> (Workspace, bool) {
    match mode {
        StartupMode::RestoreSession => resolve_startup_workspace_in(dir, explicit_folder, fallback_home),
        StartupMode::Home => {
            let initial = explicit_folder.unwrap_or_else(|| fallback_home.to_path_buf());
            (Workspace::new(initial), false)
        }
        StartupMode::Custom(custom) => {
            let initial = explicit_folder.unwrap_or_else(|| if custom.is_dir() { custom.clone() } else { fallback_home.to_path_buf() });
            (Workspace::new(initial), false)
        }
    }
}

pub fn resolve_startup_workspace_for_mode(mode: &StartupMode, explicit_folder: Option<PathBuf>, fallback_home: &Path) -> (Workspace, bool) {
    match data_dir() {
        Some(dir) => resolve_startup_workspace_for_mode_in(&dir, mode, explicit_folder, fallback_home),
        None => match mode {
            StartupMode::Custom(custom) if explicit_folder.is_none() && custom.is_dir() => (Workspace::new(custom.clone()), false),
            _ => {
                let initial = explicit_folder.unwrap_or_else(|| fallback_home.to_path_buf());
                (Workspace::new(initial), false)
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smooth_core::files::browse::{Sort, SortKey};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("target").join("test-storage");
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = root.join(format!("{name}-{}-{seq}", std::process::id()));
            fs::create_dir_all(&dir).expect("create target test dir");
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn atomic_write_replaces_existing_and_leaves_no_temp_files() {
        let dir = TestDir::new("atomic");
        let target = dir.path().join("sample.txt");
        write_atomic(&target, "first\n").expect("first write");
        assert_eq!(fs::read_to_string(&target).unwrap(), "first\n");
        write_atomic(&target, "second-বাংলা\n").expect("replace write");
        assert_eq!(fs::read_to_string(&target).unwrap(), "second-বাংলা\n");
        let entries: Vec<String> = fs::read_dir(dir.path()).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(entries, vec!["sample.txt"]);
    }

    #[test]
    fn session_and_bookmarks_roundtrip_inside_target() {
        let dir = TestDir::new("roundtrip");
        let a = dir.path().join("alpha");
        let b = dir.path().join("বাংলা-নথি");
        let right = dir.path().join("right-pane");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::create_dir_all(&right).unwrap();

        let mut ws = Workspace::new(a.clone());
        ws.pin_tab(0, true);
        ws.rename_tab(0, "Alpha Home");
        ws.open_tab(b.clone());
        ws.set_sort(Sort { key: SortKey::Modified, ascending: false });
        ws.toggle_split();
        ws.pane_mut(1).unwrap().set_active_path(&right);
        ws.pane_mut(1).unwrap().set_sort(Sort { key: SortKey::Size, ascending: true });

        save_session_to(dir.path(), &ws).expect("save session");
        let loaded = load_session_from(dir.path()).expect("load session");
        assert_eq!(loaded, ws);

        let mut bm = BookmarkList::new();
        bm.add(a.clone(), None);
        bm.add(b.clone(), Some("প্রকল্প".into()));
        save_bookmarks_to(dir.path(), &bm).expect("save bookmarks");
        let loaded_bm = load_bookmarks_from(dir.path());
        assert_eq!(loaded_bm, bm);
    }

    #[test]
    fn corrupt_files_fall_back_gracefully() {
        let dir = TestDir::new("corrupt");
        fs::write(dir.path().join(SESSION_FILE), "not-a-session\n").unwrap();
        fs::write(dir.path().join(BOOKMARKS_FILE), "smooth-files-bookmarks\t99\n").unwrap();
        assert!(load_session_from(dir.path()).is_none());
        assert!(load_bookmarks_from(dir.path()).is_empty());

        let fallback = dir.path().join("home");
        fs::create_dir_all(&fallback).unwrap();
        let (ws, modified) = resolve_startup_workspace_in(dir.path(), None, &fallback);
        assert!(!modified);
        assert_eq!(ws.active_path(), fallback.as_path());
    }

    #[test]
    fn startup_drops_deleted_folders_and_preserves_tabs_with_explicit_folder() {
        let dir = TestDir::new("startup");
        let home = dir.path().join("home");
        let keep = dir.path().join("keep");
        let deleted = dir.path().join("deleted");
        let explicit = dir.path().join("explicit-target");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&keep).unwrap();
        fs::create_dir_all(&explicit).unwrap();

        let mut ws = Workspace::new(keep.clone());
        ws.pin_tab(0, true);
        ws.open_tab(deleted.clone());
        ws.toggle_split();
        ws.pane_mut(1).unwrap().set_active_path(&deleted);
        save_session_to(dir.path(), &ws).unwrap();

        // No explicit folder: deleted tab dropped, right pane falls back to home.
        let (restored, modified) = resolve_startup_workspace_in(dir.path(), None, &home);
        assert!(modified);
        assert!(restored.is_split());
        assert_eq!(restored.pane(0).unwrap().tabs.len(), 1);
        assert_eq!(restored.pane(0).unwrap().active_path(), keep.as_path());
        assert!(restored.pane(0).unwrap().active_tab().pinned);
        assert_eq!(restored.pane(1).unwrap().tabs.len(), 1);
        assert_eq!(restored.pane(1).unwrap().active_path(), home.as_path());

        // Explicit folder not yet open: preserves surviving tabs and appends new active tab.
        let (with_explicit, modified) = resolve_startup_workspace_in(dir.path(), Some(explicit.clone()), &home);
        assert!(modified);
        assert_eq!(with_explicit.pane(0).unwrap().tabs.len(), 2);
        assert_eq!(with_explicit.pane(0).unwrap().tabs[0].path, keep);
        assert_eq!(with_explicit.pane(0).unwrap().active_path(), explicit.as_path());

        // Explicit folder already open (case-insensitive): activates without duplicating.
        let upper_keep = PathBuf::from(keep.to_string_lossy().to_uppercase());
        let (reused, modified) = resolve_startup_workspace_in(dir.path(), Some(upper_keep), &home);
        assert!(modified);
        assert_eq!(reused.pane(0).unwrap().tabs.len(), 1);
        assert_eq!(reused.pane(0).unwrap().active_path(), keep.as_path());
    }

    #[test]
    fn config_roundtrip_and_startup_modes_work_inside_target() {
        use smooth_core::config::{Glass, ThemePreference, TransferConcurrency, TransferVerify};

        let dir = TestDir::new("config");
        let home = dir.path().join("home");
        let saved = dir.path().join("saved");
        let custom = dir.path().join("custom-folder");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&saved).unwrap();
        fs::create_dir_all(&custom).unwrap();

        // Missing config returns defaults cleanly.
        assert_eq!(load_config_from(dir.path()), AppConfig::default());

        let cfg = AppConfig {
            theme: ThemePreference::Light,
            glass: Glass::Solid,
            startup: StartupMode::Custom(custom.clone()),
            show_hidden: true,
            transfer_verify: TransferVerify::Quick,
            transfer_concurrency: TransferConcurrency::High,
            win_e_background: false,
        };
        save_config_to(dir.path(), &cfg).expect("save config");
        assert_eq!(load_config_from(dir.path()), cfg);

        // Save a session and verify StartupMode behavior.
        let ws = Workspace::new(saved.clone());
        save_session_to(dir.path(), &ws).unwrap();

        let (restored, _) = resolve_startup_workspace_for_mode_in(dir.path(), &StartupMode::RestoreSession, None, &home);
        assert_eq!(restored.active_path(), saved.as_path());

        let (at_home, modified) = resolve_startup_workspace_for_mode_in(dir.path(), &StartupMode::Home, None, &home);
        assert!(!modified);
        assert_eq!(at_home.active_path(), home.as_path());

        let (at_custom, modified) = resolve_startup_workspace_for_mode_in(dir.path(), &StartupMode::Custom(custom.clone()), None, &home);
        assert!(!modified);
        assert_eq!(at_custom.active_path(), custom.as_path());

        let (missing_custom, _) = resolve_startup_workspace_for_mode_in(dir.path(), &StartupMode::Custom(dir.path().join("missing")), None, &home);
        assert_eq!(missing_custom.active_path(), home.as_path());
    }
}
