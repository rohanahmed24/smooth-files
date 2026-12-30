//! Minimal drive enumeration for the Files sidebar. No system monitoring is included.

use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};
const DRIVE_FIXED: u32 = 3;
use windows::core::PCWSTR;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriveSpace {
    pub available: u64,
    pub total: u64,
}

impl DriveSpace {
    pub fn used_percent(&self) -> u8 {
        if self.total == 0 {
            return 0;
        }
        let used = self.total.saturating_sub(self.available).min(self.total);
        ((used as u128 * 100 + self.total as u128 / 2) / self.total as u128).min(100) as u8
    }
}

/// Bounded capacity query for a drive root. Returns `None` for invalid/not-ready roots.
pub fn space(letter: char) -> Option<DriveSpace> {
    if !letter.is_ascii_alphabetic() {
        return None;
    }
    let root: Vec<u16> = [letter as u16, ':' as u16, '\\' as u16, 0].to_vec();
    let mut available = 0u64;
    let mut total = 0u64;
    let mut free = 0u64;
    unsafe {
        GetDiskFreeSpaceExW(PCWSTR(root.as_ptr()), Some(&mut available), Some(&mut total), Some(&mut free)).ok()?;
    }
    if total == 0 {
        return None;
    }
    Some(DriveSpace { available: available.min(total), total })
}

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
