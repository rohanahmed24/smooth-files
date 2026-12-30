//! On-demand Explorer `IContextMenu` bridge for the "More options" entry.
//!
//! The native Fluent menu never touches the shell. Only this module parses paths, binds the
//! owning `IShellFolder`, queries `IContextMenu`, tracks the popup, and invokes the selected verb.
//! Every shell allocation has an RAII owner and no interactive API is called by tests.

use std::cell::RefCell;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::core::{Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::IBindCtx;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{IContextMenu, IContextMenu2, IContextMenu3, ILFree, IShellFolder, SHBindToParent, SHGetDesktopFolder, SHParseDisplayName, CMF_NORMAL, CMINVOKECOMMANDINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, TrackPopupMenuEx, HMENU, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR,
};

pub const ID_FIRST: u32 = 1;
pub const ID_LAST: u32 = 0x6FFF;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellMenuRequest {
    Items(Vec<PathBuf>),
    Background(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellMenuOutcome {
    Cancelled,
    Invoked(u32),
}

struct FullPidl(*mut ITEMIDLIST);
impl Drop for FullPidl {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0)) };
    }
}

struct HmenuGuard(HMENU);
impl Drop for HmenuGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.0);
        }
    }
}

fn err(prefix: &str, error: &windows::core::Error) -> String {
    format!("{prefix}: {}", error.message())
}

fn parse_pidl(path: &Path) -> Result<FullPidl, String> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut pidl = std::ptr::null_mut();
    unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>, &mut pidl, 0, None).map_err(|e| err("Shell path lookup failed", &e))? };
    if pidl.is_null() {
        return Err("Shell returned an empty item identifier".into());
    }
    Ok(FullPidl(pidl))
}

fn canonical_parent(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    std::fs::canonicalize(parent).ok().or_else(|| Some(parent.to_path_buf()))
}

fn same_parent(a: &Path, b: &Path) -> bool {
    match (canonical_parent(a), canonical_parent(b)) {
        (Some(x), Some(y)) => x.to_string_lossy().eq_ignore_ascii_case(&y.to_string_lossy()),
        _ => false,
    }
}

fn validate_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("Shell menu paths must be absolute".into());
    }
    if path.as_os_str().encode_wide().any(|c| c == 0) {
        return Err("Shell menu path contains an embedded NUL".into());
    }
    std::fs::symlink_metadata(path).map_err(|e| format!("Shell menu item is unavailable ({}): {e}", path.display()))?;
    Ok(())
}

/// Resolve and validate an owned menu request before any OLE/shell call.
pub fn request_for(paths: &[PathBuf], folder: &Path) -> Result<ShellMenuRequest, String> {
    if paths.is_empty() {
        let meta = std::fs::symlink_metadata(folder).map_err(|e| format!("Folder is unavailable ({}): {e}", folder.display()))?;
        if !meta.is_dir() {
            return Err("Shell background target is not a folder".into());
        }
        return Ok(ShellMenuRequest::Background(folder.to_path_buf()));
    }
    if paths.len() > 16_384 {
        return Err("Too many items for a shell context menu".into());
    }
    for path in paths {
        validate_path(path)?;
    }
    if paths.len() > 1 {
        let first = &paths[0];
        if paths.iter().skip(1).any(|p| !same_parent(first, p)) {
            return Err("Select items from the same folder for shell options".into());
        }
    }
    Ok(ShellMenuRequest::Items(paths.to_vec()))
}

fn menu_for_request(hwnd: HWND, request: &ShellMenuRequest) -> Result<IContextMenu, String> {
    match request {
        ShellMenuRequest::Background(folder) => {
            let pidl = parse_pidl(folder)?;
            let desktop = unsafe { SHGetDesktopFolder() }.map_err(|e| err("Shell desktop lookup failed", &e))?;
            let folder_object: IShellFolder = unsafe { desktop.BindToObject(pidl.0, None::<&IBindCtx>) }.map_err(|e| err("Shell folder binding failed", &e))?;
            unsafe { folder_object.CreateViewObject::<IContextMenu>(hwnd) }.map_err(|e| err("Shell background menu is unavailable", &e))
        }
        ShellMenuRequest::Items(paths) => {
            if paths.is_empty() {
                return Err("No shell items selected".into());
            }
            let full: Vec<FullPidl> = paths.iter().map(|p| parse_pidl(p)).collect::<Result<_, _>>()?;
            let mut first_child = std::ptr::null_mut();
            let parent: IShellFolder = unsafe { SHBindToParent(full[0].0, Some(&mut first_child)) }.map_err(|e| err("Shell parent binding failed", &e))?;
            let mut children: Vec<*const ITEMIDLIST> = Vec::with_capacity(full.len());
            children.push(first_child);
            for (index, item) in full.iter().enumerate().skip(1) {
                // The absolute PIDLs stay alive for the entire GetUIObjectOf call; only pointers
                // to their borrowed child IDs are collected here.
                let mut child = std::ptr::null_mut();
                let _parent: IShellFolder = unsafe { SHBindToParent(item.0, Some(&mut child)) }.map_err(|e| err("Shell parent binding failed", &e))?;
                if child.is_null() {
                    return Err("Shell returned an empty child item".into());
                }
                let _ = index;
                children.push(child);
            }
            unsafe { parent.GetUIObjectOf::<IContextMenu>(hwnd, &children, None) }.map_err(|e| err("Shell context menu is unavailable", &e))
        }
    }
}

/// A populated popup menu. It owns the HMENU until dropped and never displays itself.
pub struct PreparedMenu {
    hmenu: HmenuGuard,
    count: u32,
}

impl PreparedMenu {
    pub fn new(menu: &IContextMenu) -> Result<Self, String> {
        let hmenu = unsafe { CreatePopupMenu() }.map_err(|e| err("Could not create shell popup menu", &e))?;
        let guard = HmenuGuard(hmenu);
        let hr = unsafe { menu.QueryContextMenu(hmenu, 0, ID_FIRST, ID_LAST, CMF_NORMAL) };
        if hr.is_err() {
            return Err(err("Shell context menu query failed", &windows::core::Error::from_hresult(hr)));
        }
        // QueryContextMenu returns the number of menu items it added to the low word.
        let count = (hr.0 as u32) & 0xFFFF;
        if count == 0 {
            return Err("The shell returned no menu commands".into());
        }
        Ok(Self { hmenu: guard, count })
    }

    pub fn count(&self) -> u32 {
        self.count
    }

    pub fn offset_for(&self, selected_id: u32) -> Option<u32> {
        let last = ID_FIRST.saturating_add(self.count.saturating_sub(1)).min(ID_LAST);
        (ID_FIRST..=last).contains(&selected_id).then(|| selected_id - ID_FIRST)
    }

    /// Show the populated menu and preserve the command ID as an integer. TrackPopupMenuEx is
    /// declared as BOOL, but with TPM_RETURNCMD its low word carries the selected command.
    pub fn track(&self, menu: &IContextMenu, hwnd: HWND, x: i32, y: i32) -> u32 {
        let three = menu.cast::<IContextMenu3>().ok();
        let two = menu.cast::<IContextMenu2>().ok();
        let _guard = ActiveMenuGuard::install(ActiveMenu { three, two });
        let flags = TPM_RETURNCMD.0 | TPM_RIGHTBUTTON.0;
        let selected = unsafe { TrackPopupMenuEx(self.hmenu.0, flags, x, y, hwnd, None) };
        selected.0 as u32
    }

    pub fn invoke(&self, menu: &IContextMenu, offset: u32, hwnd: HWND) -> Result<(), String> {
        if offset > ID_LAST - ID_FIRST {
            return Err("Shell command id is out of range".into());
        }
        let info = CMINVOKECOMMANDINFO {
            cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
            fMask: 0,
            hwnd,
            lpVerb: PCSTR(offset as usize as *const u8),
            lpParameters: PCSTR(std::ptr::null()),
            lpDirectory: PCSTR(std::ptr::null()),
            nShow: SW_SHOWNORMAL.0,
            dwHotKey: 0,
            hIcon: HANDLE::default(),
        };
        unsafe { menu.InvokeCommand(&info) }.map_err(|e| err("Shell command failed", &e))
    }
}

/// Convenience entry point used by the app: parse, populate, track, validate and invoke.
pub fn show_shell_menu(hwnd: HWND, paths: &[PathBuf], folder: &Path, x: i32, y: i32) -> Result<ShellMenuOutcome, String> {
    let request = request_for(paths, folder)?;
    let menu = menu_for_request(hwnd, &request)?;
    let prepared = PreparedMenu::new(&menu)?;
    let selected = prepared.track(&menu, hwnd, x, y);
    if selected == 0 {
        return Ok(ShellMenuOutcome::Cancelled);
    }
    let Some(offset) = prepared.offset_for(selected) else {
        return Err("Shell returned an unexpected command id".into());
    };
    prepared.invoke(&menu, offset, hwnd)?;
    Ok(ShellMenuOutcome::Invoked(offset))
}

struct ActiveMenu {
    three: Option<IContextMenu3>,
    two: Option<IContextMenu2>,
}

thread_local! {
    static ACTIVE: RefCell<Option<ActiveMenu>> = const { RefCell::new(None) };
}

struct ActiveMenuGuard {
    previous: Option<ActiveMenu>,
}
impl ActiveMenuGuard {
    fn install(menu: ActiveMenu) -> Self {
        let previous = ACTIVE.with(|slot| slot.borrow_mut().replace(menu));
        Self { previous }
    }
}
impl Drop for ActiveMenuGuard {
    fn drop(&mut self) {
        ACTIVE.with(|slot| *slot.borrow_mut() = self.previous.take());
    }
}

/// Route owner-draw/popup messages to the active shell extension while TrackPopupMenuEx runs.
/// The thread-local borrow is released before calling into COM so reentrant messages are safe.
pub fn forward_menu_message(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if !matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        return None;
    }
    let (three, two) = ACTIVE.with(|slot| {
        let borrow = slot.borrow();
        let active = borrow.as_ref()?;
        Some((active.three.clone(), active.two.clone()))
    })?;
    let mut result = LRESULT(0);
    if let Some(menu) = three {
        unsafe { menu.HandleMenuMsg2(msg, wparam, lparam, Some(&mut result)) }.ok()?;
        Some(result)
    } else {
        let menu = two?;
        unsafe { menu.HandleMenuMsg(msg, wparam, lparam) }.ok()?;
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use windows::core::implement;
    use windows::core::HRESULT;
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::UI::Shell::IContextMenu_Impl;
    use windows::Win32::UI::WindowsAndMessaging::{AppendMenuW, MF_STRING};

    #[test]
    fn request_validation_rejects_missing_and_split_parent_items() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join("v02-phase2-verification")
            .join("dnd")
            .join("tests")
            .join(format!("shell-menu-{}-a", std::process::id()));
        let left = base.join("left");
        let right = base.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        let a = left.join("a.txt");
        let b = right.join("b.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        assert_eq!(request_for(&[], &left), Ok(ShellMenuRequest::Background(left.clone())));
        assert!(request_for(&[base.join("missing.txt")], &left).is_err());
        assert!(request_for(&[a.clone(), b], &left).is_err());
        assert_eq!(request_for(std::slice::from_ref(&a), &left), Ok(ShellMenuRequest::Items(vec![a.clone()])));
        assert!(request_for(&[], &a).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn command_id_range_is_bounded() {
        assert_eq!(ID_FIRST, 1);
        assert!(PreparedMenu { hmenu: HmenuGuard(HMENU::default()), count: 1 }.offset_for(ID_FIRST).is_some());
    }

    #[implement(IContextMenu)]
    struct FakeMenu {
        invoked: Arc<Mutex<Option<u32>>>,
        fail_query: bool,
        fail_invoke: bool,
    }

    impl IContextMenu_Impl for FakeMenu_Impl {
        fn QueryContextMenu(&self, hmenu: HMENU, _indexmenu: u32, idcmdfirst: u32, _idcmdlast: u32, _uflags: u32) -> HRESULT {
            if self.fail_query {
                return E_FAIL;
            }
            let label: Vec<u16> = "Properties".encode_utf16().chain(std::iter::once(0)).collect();
            let _ = unsafe { AppendMenuW(hmenu, MF_STRING, idcmdfirst as usize, PCWSTR(label.as_ptr())) };
            HRESULT(1)
        }

        fn InvokeCommand(&self, pici: *const CMINVOKECOMMANDINFO) -> windows::core::Result<()> {
            if self.fail_invoke {
                return Err(windows::core::Error::from_hresult(E_FAIL));
            }
            let verb = unsafe { (*pici).lpVerb.0 as usize as u32 };
            *self.invoked.lock().unwrap() = Some(verb);
            Ok(())
        }

        fn GetCommandString(&self, _idcmd: usize, _utype: u32, _preserved: *const u32, _pszname: windows::core::PSTR, _cchmax: u32) -> windows::core::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn prepared_menu_populates_and_invokes_zero_based_offset_without_display() {
        let invoked = Arc::new(Mutex::new(None));
        let fake: IContextMenu = FakeMenu { invoked: invoked.clone(), fail_query: false, fail_invoke: false }.into();
        let prepared = PreparedMenu::new(&fake).unwrap();
        assert_eq!(prepared.count(), 1);
        assert_eq!(prepared.offset_for(ID_FIRST), Some(0));
        assert_eq!(prepared.offset_for(0), None);
        assert_eq!(prepared.offset_for(ID_LAST + 1), None);
        prepared.invoke(&fake, 0, HWND::default()).unwrap();
        assert_eq!(*invoked.lock().unwrap(), Some(0));
        // Dropping PreparedMenu destroys the HMENU and drops the COM reference without a popup.
    }

    #[test]
    fn prepared_menu_reports_query_and_invoke_failures() {
        let fake: IContextMenu = FakeMenu { invoked: Arc::new(Mutex::new(None)), fail_query: true, fail_invoke: false }.into();
        assert!(PreparedMenu::new(&fake).is_err());
        let fake: IContextMenu = FakeMenu { invoked: Arc::new(Mutex::new(None)), fail_query: false, fail_invoke: true }.into();
        let prepared = PreparedMenu::new(&fake).unwrap();
        assert!(prepared.invoke(&fake, 0, HWND::default()).is_err());
        assert!(prepared.invoke(&fake, u32::MAX, HWND::default()).is_err());
        assert!(PreparedMenu::new(&fake).is_ok());
    }

    #[test]
    fn menu_message_forwarding_is_inactive_without_a_tracked_popup() {
        assert_eq!(forward_menu_message(WM_INITMENUPOPUP, WPARAM(0), LPARAM(0)), None);
        assert_eq!(forward_menu_message(WM_DRAWITEM, WPARAM(0), LPARAM(0)), None);
        assert_eq!(forward_menu_message(0x1234, WPARAM(0), LPARAM(0)), None);
    }
}
