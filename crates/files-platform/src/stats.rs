//! Minimal drive enumeration for the Files sidebar. No system monitoring is included.

use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
const DRIVE_FIXED: u32 = 3;
use windows::core::PCWSTR;

/// Fixed local drives, as drive letters.
pub fn fixed() -> Vec<char> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root: Vec<u16> = [letter as u16, ':' as u16, '\\' as u16, 0].to_vec();
        if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } == DRIVE_FIXED {
            out.push(letter);
        }
    }
    out
}
