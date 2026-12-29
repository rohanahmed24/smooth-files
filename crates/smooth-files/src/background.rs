//! Optional per-executable background daemon with a minimal Win+E low-level keyboard hook.
//! Nothing here writes the registry, startup entries, or global settings.

use crate::files_window::{push_host_event, FilesEvent};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::*;

const DAEMON_CLASS: PCWSTR = w!("SmoothFilesBackground");
pub(crate) const WM_APP_HOTKEY: u32 = 0x8001;
pub(crate) const WM_APP_QUIT: u32 = 0x8002;
const VK_E: u16 = 0x45;

fn exe_hash() -> u64 {
    let path = std::env::current_exe().unwrap_or_default();
    let text = path.to_string_lossy().to_lowercase();
    let mut hash = 0xcbf29ce484222325u64;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub fn daemon_title() -> String {
    format!("Smooth Files Background {:016x}", exe_hash())
}

pub fn find_daemon() -> Option<HWND> {
    let title = HSTRING::from(daemon_title());
    unsafe { FindWindowW(DAEMON_CLASS, &title).ok() }
}

pub fn signal_show(hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_APP_HOTKEY, WPARAM(0), LPARAM(0));
    }
}

pub fn signal_quit(hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_APP_QUIT, WPARAM(0), LPARAM(0));
    }
}

thread_local! {
    static REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

unsafe extern "system" fn daemon_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_APP_HOTKEY => {
                push_host_event(FilesEvent::BackgroundHotkey);
                LRESULT(0)
            }
            WM_APP_QUIT => {
                push_host_event(FilesEvent::BackgroundQuit);
                LRESULT(0)
            }
            WM_CLOSE => {
                push_host_event(FilesEvent::BackgroundQuit);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

pub fn create_daemon() -> Result<HWND> {
    unsafe {
        if !REGISTERED.with(|r| r.get()) {
            let hi = GetModuleHandleW(None)?;
            let wc = WNDCLASSW { lpfnWndProc: Some(daemon_proc), hInstance: hi.into(), lpszClassName: DAEMON_CLASS, ..Default::default() };
            if RegisterClassW(&wc) == 0 {
                return Err(Error::from_thread());
            }
            REGISTERED.with(|r| r.set(true));
        }
        let title = HSTRING::from(daemon_title());
        CreateWindowExW(WINDOW_EX_STYLE(0), DAEMON_CLASS, &title, WS_OVERLAPPED, 0, 0, 0, 0, None, None, None, None)
    }
}

static HOOK_TARGET: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static E_SWALLOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WIN_SWALLOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let vk = kb.vkCode as u16;
        let message = wparam.0 as u32;
        let win_down = unsafe {
            let left = GetAsyncKeyState(VK_LWIN.0 as i32) < 0;
            let right = GetAsyncKeyState(VK_RWIN.0 as i32) < 0;
            let shift = GetAsyncKeyState(VK_SHIFT.0 as i32) < 0;
            (left || right) && !shift
        };
        let modifiers = unsafe {
            let ctrl = GetAsyncKeyState(VK_CONTROL.0 as i32) < 0;
            let alt = GetAsyncKeyState(VK_MENU.0 as i32) < 0;
            ctrl || alt
        };
        let target = HOOK_TARGET.load(std::sync::atomic::Ordering::Relaxed);
        if target != 0 {
            if (message == WM_KEYDOWN || message == WM_SYSKEYDOWN) && vk == VK_E && win_down && !modifiers {
                WIN_SWALLOW.store(true, std::sync::atomic::Ordering::Relaxed);
                if !E_SWALLOW.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    unsafe {
                        if PostMessageW(Some(HWND(target as *mut _)), WM_APP_HOTKEY, WPARAM(0), LPARAM(0)).is_err() {
                            E_SWALLOW.store(false, std::sync::atomic::Ordering::Relaxed);
                            return CallNextHookEx(None, code, wparam, lparam);
                        }
                    }
                }
                return LRESULT(1);
            }
            if (message == WM_KEYUP || message == WM_SYSKEYUP) && vk == VK_E && E_SWALLOW.swap(false, std::sync::atomic::Ordering::Relaxed) {
                return LRESULT(1);
            }
            if (message == WM_KEYUP || message == WM_SYSKEYUP) && (vk == VK_LWIN.0 || vk == VK_RWIN.0) && WIN_SWALLOW.swap(false, std::sync::atomic::Ordering::Relaxed) {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub fn install_hook(target: HWND) -> Result<HHOOK> {
    HOOK_TARGET.store(target.0 as isize, std::sync::atomic::Ordering::Relaxed);
    E_SWALLOW.store(false, std::sync::atomic::Ordering::Relaxed);
    WIN_SWALLOW.store(false, std::sync::atomic::Ordering::Relaxed);
    unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), None, 0) }
}

pub fn uninstall_hook(hook: HHOOK) {
    HOOK_TARGET.store(0, std::sync::atomic::Ordering::Relaxed);
    E_SWALLOW.store(false, std::sync::atomic::Ordering::Relaxed);
    WIN_SWALLOW.store(false, std::sync::atomic::Ordering::Relaxed);
    unsafe {
        let _ = UnhookWindowsHookEx(hook);
    }
}
