//! HKCU-only startup helper for launching Smooth Files in background (`Win+E` hotkey) mode.
//!
//! Safety guarantees:
//! - Only ever accesses `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value `SmoothFiles`.
//! - Never touches `HKLM` or upstream `fursonek/smooth` (`Smooth` / `smooth.exe`).
//! - Unit tests exercise only the pure command formatting/parsing helpers and never write the live Registry.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};

pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const VALUE_NAME: &str = "SmoothFiles";
pub const BACKGROUND_ARG: &str = "--background";

fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Build the HKCU Run command line for the given executable path.
pub fn startup_command(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    let trimmed = raw.trim().trim_matches('"');
    format!("\"{trimmed}\" {BACKGROUND_ARG}")
}

/// True when a stored Run value looks like an enabled Smooth Files background command.
pub fn is_valid_command(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let (exe_part, rest) = if let Some(after_open) = trimmed.strip_prefix('"') {
        let Some(end) = after_open.find('"') else {
            return false;
        };
        (&after_open[..end], after_open[end + 1..].trim())
    } else {
        match trimmed.split_once(char::is_whitespace) {
            Some((head, tail)) => (head, tail.trim()),
            None => (trimmed, ""),
        }
    };
    !exe_part.is_empty() && rest.split_whitespace().any(|arg| arg.eq_ignore_ascii_case(BACKGROUND_ARG))
}

/// True when a stored Run value points to `exe` in `--background` mode (case-insensitive on Windows).
pub fn command_matches_exe(raw: &str, exe: &Path) -> bool {
    if !is_valid_command(raw) {
        return false;
    }
    let trimmed = raw.trim();
    let exe_part = if let Some(after_open) = trimmed.strip_prefix('"') {
        let Some(end) = after_open.find('"') else {
            return false;
        };
        &after_open[..end]
    } else {
        trimmed.split_whitespace().next().unwrap_or("")
    };
    exe_part.eq_ignore_ascii_case(exe.to_string_lossy().trim().trim_matches('"'))
}

struct RegKeyGuard(HKEY);
impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// Read-only query of `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\SmoothFiles`.
pub fn query_raw() -> Option<String> {
    let subkey = wide_str(RUN_SUBKEY);
    let value = wide_str(VALUE_NAME);
    let mut bytes: u32 = 0;
    let probe = unsafe { RegGetValueW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), PCWSTR(value.as_ptr()), RRF_RT_REG_SZ, None, None, Some(&mut bytes)) };
    if probe.is_err() || bytes < 2 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    let mut actual = (buf.len() * 2) as u32;
    let read = unsafe { RegGetValueW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), PCWSTR(value.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut actual)) };
    if read.is_err() {
        return None;
    }
    Some(crate::util::text(&buf))
}

/// Read-only check whether Smooth Files background startup is enabled in HKCU Run.
pub fn is_enabled() -> bool {
    query_raw().is_some_and(|raw| is_valid_command(&raw))
}

/// Enable Smooth Files background startup in `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
/// Call ONLY in response to an explicit user toggle in the live UI.
pub fn enable(exe: &Path) -> crate::Result<()> {
    let subkey = wide_str(RUN_SUBKEY);
    let value = wide_str(VALUE_NAME);
    let command = startup_command(exe);
    let data: Vec<u16> = std::ffi::OsStr::new(&command).encode_wide().chain(std::iter::once(0)).collect();
    let mut key = HKEY::default();
    unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), None, None, REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None) }.ok()?;
    let _guard = RegKeyGuard(key);
    let raw_bytes = unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2) };
    unsafe { RegSetValueExW(key, PCWSTR(value.as_ptr()), None, REG_SZ, Some(raw_bytes)) }.ok()?;
    Ok(())
}

/// Remove the `SmoothFiles` value from `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
/// Call ONLY in response to an explicit user toggle in the live UI.
pub fn disable() -> crate::Result<()> {
    let subkey = wide_str(RUN_SUBKEY);
    let value = wide_str(VALUE_NAME);
    let mut key = HKEY::default();
    let open = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), None, KEY_SET_VALUE, &mut key) };
    if open == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    open.ok()?;
    let _guard = RegKeyGuard(key);
    let del = unsafe { RegDeleteValueW(key, PCWSTR(value.as_ptr())) };
    if del == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    del.ok()?;
    Ok(())
}

/// Apply an explicit user toggle to `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\SmoothFiles`.
pub fn set_enabled(enabled: bool, exe: &Path) -> crate::Result<()> {
    if enabled {
        enable(exe)
    } else {
        disable()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn constants_target_hkcu_smoothfiles_only() {
        assert_eq!(RUN_SUBKEY, r"Software\Microsoft\Windows\CurrentVersion\Run");
        assert_eq!(VALUE_NAME, "SmoothFiles");
        assert_ne!(VALUE_NAME, "Smooth");
    }

    #[test]
    fn startup_command_quotes_paths_with_spaces_and_unicode() {
        let exe = PathBuf::from(r"C:\Users\Rohan\AppData\Local\Smooth Files\smooth-files.exe");
        let cmd = startup_command(&exe);
        assert_eq!(cmd, "\"C:\\Users\\Rohan\\AppData\\Local\\Smooth Files\\smooth-files.exe\" --background");
        assert!(is_valid_command(&cmd));
        assert!(command_matches_exe(&cmd, &exe));
        assert!(command_matches_exe(&cmd, Path::new(r"c:\users\rohan\appdata\local\smooth files\SMOOTH-FILES.EXE")));

        let unicode = PathBuf::from(r"C:\Users\রহন\SmoothFiles\smooth-files.exe");
        let ucmd = startup_command(&unicode);
        assert!(is_valid_command(&ucmd));
        assert!(command_matches_exe(&ucmd, &unicode));
    }

    #[test]
    fn parser_rejects_empty_malformed_or_non_background_commands() {
        assert!(!is_valid_command(""));
        assert!(!is_valid_command("   "));
        assert!(!is_valid_command("\"C:\\unterminated.exe --background"));
        assert!(!is_valid_command("\"C:\\Apps\\smooth-files.exe\""));
        assert!(is_valid_command("C:\\Apps\\smooth-files.exe --background"));
        assert!(!command_matches_exe("C:\\Other\\smooth-files.exe --background", Path::new(r"C:\Apps\smooth-files.exe")));
    }
}
