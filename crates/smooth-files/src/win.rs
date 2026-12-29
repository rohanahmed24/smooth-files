//! Small window helpers used by Files input/UIA. No keyboard hook, taskbar or launcher code.

use smooth_platform::util;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VIRTUAL_KEY};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WAKE: u32 = WM_APP + 1;

/// Wake the UI message loop without changing any window state.
pub fn nudge(h: isize) {
    unsafe {
        let _ = PostMessageW(Some(util::hwnd(h)), WAKE, WPARAM(0), LPARAM(0));
    }
}

pub fn held(k: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(k.0 as i32) < 0 }
}
