//! Files-only Win32 helpers. Registry writes, shell takeover, process inspection and other Smooth
//! shell services are intentionally not extracted.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::Time::*;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The user's profile folder, for no-argument Home launch.
pub fn home() -> Option<String> {
    std::env::var("USERPROFILE").ok().filter(|p| !p.is_empty())
}

fn wide_z(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// Open a file or folder with its Windows association, passing exact UTF-16.
pub fn open_path(path: &Path) -> bool {
    let wide = wide_z(path);
    unsafe { ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), None, None, SW_SHOWNORMAL).0 as isize > 32 }
}

fn quoted_wide(raw: &[u16], always: bool) -> Vec<u16> {
    let needs_quotes = always || raw.iter().any(|c| *c == b' ' as u16 || *c == b'\t' as u16);
    if !needs_quotes {
        return raw.to_vec();
    }
    let mut out = Vec::with_capacity(raw.len() + 4);
    out.push(b'"' as u16);
    out.extend_from_slice(raw);
    let trailing = raw.iter().rev().take_while(|c| **c == b'\\' as u16).count();
    for _ in 0..trailing {
        out.push(b'\\' as u16);
    }
    out.push(b'"' as u16);
    out
}

pub(crate) fn explorer_select_argument(select: Option<&Path>) -> Vec<u16> {
    let Some(item) = select else { return Vec::new() };
    let raw: Vec<u16> = item.as_os_str().encode_wide().collect();
    let mut out: Vec<u16> = "/select,".encode_utf16().collect();
    out.extend(quoted_wide(&raw, true));
    out
}

fn explorer_args(path: &Path, select: Option<&Path>) -> Vec<u16> {
    let selected = explorer_select_argument(select);
    if !selected.is_empty() {
        return selected;
    }
    let raw: Vec<u16> = path.as_os_str().encode_wide().collect();
    quoted_wide(&raw, false)
}

fn explorer_exe() -> Vec<u16> {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    wide_z(&root.join("explorer.exe"))
}

/// Open in stock Explorer, bypassing any custom file manager; selects one item when asked.
pub fn explore(path: &Path, select: Option<&Path>) -> bool {
    let exe = explorer_exe();
    let mut args = explorer_args(path, select);
    args.push(0);
    unsafe { ShellExecuteW(None, w!("open"), PCWSTR(exe.as_ptr()), PCWSTR(args.as_ptr()), None, SW_SHOWNORMAL).0 as isize > 32 }
}

/// Launch Windows Terminal at `folder`, falling back to a PowerShell window whose process working
/// directory is already `folder` (so no path is ever interpolated into a command string).
pub fn open_terminal(folder: &Path) -> bool {
    use std::process::Command;
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let wt = local.as_ref().map(|p| p.join("Microsoft\\WindowsApps\\wt.exe")).filter(|p| p.is_file()).unwrap_or_else(|| PathBuf::from("wt.exe"));
    if Command::new(&wt).arg("-d").arg(folder).spawn().is_ok() {
        return true;
    }
    Command::new("powershell.exe").args(["-NoLogo", "-NoExit"]).current_dir(folder).spawn().is_ok()
}

/// Windows UI language id, used only to choose a bundled locale; pure mapping lives in `files-core`.
pub fn ui_language_id() -> u16 {
    unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() }
}

pub fn high_contrast() -> bool {
    let mut hc = HIGHCONTRASTW { cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    let ok = unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, Some(&mut hc as *mut _ as _), Default::default()).is_ok() };
    !ok || (hc.dwFlags & HCF_HIGHCONTRASTON).0 != 0
}

/// Window, window text, highlight, highlight text, button face, gray text as COLORREFs.
pub fn high_contrast_colors() -> [u32; 6] {
    unsafe { [GetSysColor(COLOR_WINDOW), GetSysColor(COLOR_WINDOWTEXT), GetSysColor(COLOR_HIGHLIGHT), GetSysColor(COLOR_HIGHLIGHTTEXT), GetSysColor(COLOR_BTNFACE), GetSysColor(COLOR_GRAYTEXT)] }
}

pub fn hwnd(h: isize) -> HWND {
    HWND(h as _)
}

pub fn id(h: HWND) -> isize {
    h.0 as isize
}

pub fn text(buf: &[u16]) -> String {
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end]).to_string_lossy().into_owned()
}

pub fn take(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { p.to_string().unwrap_or_default() };
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Smooth Files")
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn to_local(utc: i64) -> i64 {
    const EPOCH: i64 = 11_644_473_600;
    unsafe {
        let t = ((utc + EPOCH) * 10_000_000) as u64;
        let ft = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
        let (mut s, mut l, mut out) = (SYSTEMTIME::default(), SYSTEMTIME::default(), FILETIME::default());
        if FileTimeToSystemTime(&ft, &mut s).is_err() || SystemTimeToTzSpecificLocalTime(None, &s, &mut l).is_err() || SystemTimeToFileTime(&l, &mut out).is_err() {
            return utc;
        }
        ((out.dwHighDateTime as u64) << 32 | out.dwLowDateTime as u64) as i64 / 10_000_000 - EPOCH
    }
}

pub fn local_now() -> i64 {
    to_local(now())
}

pub fn win11() -> bool {
    build() >= 22000
}

pub fn build() -> u32 {
    let path: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion".encode_utf16().chain(Some(0)).collect();
    let name: Vec<u16> = "CurrentBuildNumber".encode_utf16().chain(Some(0)).collect();
    let mut buf = [0u16; 32];
    let mut size = (buf.len() * 2) as u32;
    let ok = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(path.as_ptr()), PCWSTR(name.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut size)) }.is_ok();
    if ok {
        text(&buf).parse().unwrap_or(0)
    } else {
        0
    }
}

pub fn all_dark() -> bool {
    let mut light: u32 = 0;
    let path: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize".encode_utf16().chain(Some(0)).collect();
    let name: Vec<u16> = "AppsUseLightTheme".encode_utf16().chain(Some(0)).collect();
    let mut size = std::mem::size_of::<u32>() as u32;
    let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), PCWSTR(name.as_ptr()), RRF_RT_REG_DWORD, None, Some(&mut light as *mut _ as _), Some(&mut size)) }.is_ok();
    ok && light == 0
}

pub fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// Bring a top-level window to the foreground, restoring it if minimised.
pub fn foreground(w: HWND) {
    unsafe {
        if IsIconic(w).as_bool() {
            let _ = ShowWindow(w, SW_RESTORE);
        }
        let _ = SetForegroundWindow(w);
    }
}

pub fn thread(name: &str, f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.to_owned()).spawn(f);
}

pub fn give_back() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

pub fn system_look() -> SystemLook {
    SystemLook { language: "en".into(), transparency: !high_contrast() && win11(), dark: all_dark() }
}

pub struct SystemLook {
    pub language: String,
    pub transparency: bool,
    pub dark: bool,
}
