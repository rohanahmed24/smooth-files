//! Reading and writing the clipboard. Anything a password manager marks as secret is ignored.
use crate::image::Pixels;
use smooth_core::files::{decode_drop_effect, encode_drop_effect, encode_hdrop, DropEffect};
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Debug, PartialEq)]
pub enum Clip {
    Text(String),
    Files(Vec<String>),
    Image(Pixels),
    /// A picture as a PNG file has it, with whatever is transparent in it.
    Png(Vec<u8>),
}

struct Open;
impl Open {
    fn new(owner: isize) -> Option<Open> {
        Open::within(owner, 8)
    }
    fn within(owner: isize, tries: u32) -> Option<Open> {
        // Another program may be holding it for a moment.
        for _ in 0..tries {
            if unsafe { OpenClipboard(Some(crate::util::hwnd(owner))) }.is_ok() {
                return Some(Open);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        None
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// The window that last put something in.
pub fn owner() -> isize {
    unsafe { GetClipboardOwner() }.map_or(0, crate::util::id)
}
/// Ask to be told, through `WM_CLIPBOARDUPDATE`, when the clipboard changes.
pub fn watch(h: isize) {
    unsafe {
        let _ = AddClipboardFormatListener(crate::util::hwnd(h));
    }
}

/// More than this is not something to keep a note of.
const LONGEST: usize = 200_000;
/// Nor are more files than this. A part of them would look like all, and long lists take Windows ever longer.
const MOST_FILES: u32 = 2_000;
/// The name under which programs leave a picture as a PNG file.
const PNG: PCWSTR = w!("PNG");

/// Text in a block of memory that another program filled, with or without a zero at its end.
/// # Safety
/// `g` must be a live handle.
pub unsafe fn text_in(g: HGLOBAL) -> Option<String> {
    let b = unsafe { copy(g) }?;
    let t = crate::util::text(&b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>());
    (!t.trim().is_empty() && t.len() < LONGEST).then_some(t)
}
fn bytes(format: u32) -> Option<Vec<u8>> {
    unsafe { copy(HGLOBAL(GetClipboardData(format).ok()?.0)) }
}
unsafe fn copy(g: HGLOBAL) -> Option<Vec<u8>> {
    unsafe {
        let p = GlobalLock(g) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, GlobalSize(g)).to_vec();
        let _ = GlobalUnlock(g);
        Some(v)
    }
}

/// Only the text, for a field of ours. Whoever pastes means it, so secrets are read too, and a picture is not even looked at.
pub fn read_text(owner: isize) -> Option<String> {
    let _open = Open::new(owner)?;
    unsafe { text_in(HGLOBAL(GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?.0)) }
}

/// A window for a thread to read with. Windows lets everyone in who names the same window, or none at
/// all, and whoever closes the clipboard first closes it for the others too.
pub fn reader() -> isize {
    unsafe { CreateWindowExW(Default::default(), w!("STATIC"), None, Default::default(), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None) }.map_or(0, crate::util::id)
}

/// For keeping, so secrets are left out.
/// Several notifications may refer to the same clipboard contents. Check while
/// open, before copying or decoding a potentially large bitmap. Zero is unknown.
/// Nobody tells twice, so this waits up to two seconds for its turn: not for the thread with the windows.
pub fn read_changed(owner: isize, last: &mut u32) -> Option<Clip> {
    unsafe {
        let _open = Open::within(owner, 400)?;
        let sequence = GetClipboardSequenceNumber();
        if sequence != 0 && sequence == *last {
            return None;
        }
        if secret() {
            return None;
        }
        let clip = read_open()?;
        *last = GetClipboardSequenceNumber();
        Some(clip)
    }
}

fn has(format: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}
fn secret() -> bool {
    let named = |name| Some(unsafe { RegisterClipboardFormatW(name) }).filter(|f| has(*f));
    named(w!("ExcludeClipboardContentFromMonitorProcessing")).is_some()
        || named(w!("Clipboard Viewer Ignore")).is_some()
        || named(w!("CanIncludeInClipboardHistory")).and_then(bytes).is_some_and(|b| b.first() == Some(&0))
        // A page cannot mark anything as secret, but Chrome, Edge and the like leave its address.
        || named(w!("Chromium internal source URL")).and_then(bytes).is_some_and(|b| from_passwords(&b))
}
/// Whether an address is a page of Google Password Manager.
fn from_passwords(url: &[u8]) -> bool {
    url.starts_with(b"https://passwords.google.com/")
}

fn read_open() -> Option<Clip> {
    unsafe {
        if has(CF_HDROP.0 as u32) {
            let d = HDROP(GetClipboardData(CF_HDROP.0 as u32).ok()?.0);
            return Some(Clip::Files(dropped(d))).filter(|c| *c != Clip::Files(vec![]));
        }
        if has(CF_UNICODETEXT.0 as u32) {
            return text_in(HGLOBAL(GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?.0)).map(Clip::Text);
        }
        // The usual bitmap knows nothing of transparency.
        let png = RegisterClipboardFormatW(PNG);
        if let Some(b) = has(png).then(|| bytes(png)).flatten().filter(|b| b.starts_with(b"\x89PNG\r\n\x1a\n")) {
            return Some(Clip::Png(b));
        }
        if has(CF_DIB.0 as u32) {
            return dib(&bytes(CF_DIB.0 as u32)?).map(Clip::Image);
        }
        None
    }
}

/// Paths carried by a drag or a file copy; none if there are too many.
pub fn dropped(d: HDROP) -> Vec<String> {
    unsafe {
        let n = DragQueryFileW(d, u32::MAX, None);
        if n > MOST_FILES {
            return vec![];
        }
        (0..n)
            .map(|i| {
                let mut b = vec![0u16; DragQueryFileW(d, i, None) as usize + 1];
                DragQueryFileW(d, i, Some(&mut b));
                crate::util::text(&b)
            })
            .collect()
    }
}

/// A device-independent bitmap. GDI converts every variant for us.
fn dib(b: &[u8]) -> Option<Pixels> {
    unsafe {
        if b.len() < size_of::<BITMAPINFOHEADER>() {
            return None;
        }
        let h = std::ptr::read_unaligned(b.as_ptr() as *const BITMAPINFOHEADER);
        let (w, rows) = (h.biWidth, h.biHeight.unsigned_abs());
        if h.biSize < 40 || w <= 0 || rows == 0 || w > 20_000 || rows > 20_000 || w as usize * rows as usize > crate::image::MOST_PIXELS || !matches!(h.biBitCount, 8 | 16 | 24 | 32) {
            return None;
        }
        let colors = if h.biBitCount <= 8 {
            if h.biClrUsed > 0 {
                h.biClrUsed.min(256)
            } else {
                1 << h.biBitCount
            }
        } else {
            h.biClrUsed.min(256)
        };
        let masks = if h.biCompression == BI_BITFIELDS.0 && h.biSize == 40 { 12 } else { 0 };
        let start = h.biSize as usize + masks + colors as usize * 4;
        let stride = (w as usize * h.biBitCount as usize).div_ceil(32) * 4;
        if b.len() < start + stride * rows as usize {
            return None;
        }
        let dc = GetDC(None);
        let bmp = CreateDIBitmap(dc, Some(&h), CBM_INIT as u32, Some(b.as_ptr().add(start) as _), Some(b.as_ptr() as *const BITMAPINFO), DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        let p = crate::image::from_hbitmap(bmp);
        let _ = DeleteObject(bmp.into());
        let mut p = p?;
        p.bgra.as_chunks_mut::<4>().0.iter_mut().for_each(|q| q[3] = 255);
        Some(p)
    }
}

/// The picture on white paper, from the bottom row up.
fn as_dib(p: &Pixels) -> Vec<u8> {
    let h = BITMAPINFOHEADER { biSize: 40, biWidth: p.w as i32, biHeight: p.h as i32, biPlanes: 1, biBitCount: 32, ..Default::default() };
    let mut b = Vec::with_capacity(40 + p.bgra.len());
    b.extend_from_slice(unsafe { std::slice::from_raw_parts(&h as *const _ as *const u8, 40) });
    for row in p.bgra.chunks_exact(p.w as usize * 4).rev() {
        b.extend(row.as_chunks::<4>().0.iter().flat_map(|q| {
            let rest = 255 - q[3];
            [q[0].saturating_add(rest), q[1].saturating_add(rest), q[2].saturating_add(rest), 255]
        }));
    }
    b
}
fn put(format: u32, data: &[u8]) -> bool {
    unsafe {
        let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, data.len()) else { return false };
        let p = GlobalLock(g) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(g));
            return false;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        let _ = GlobalUnlock(g);
        if SetClipboardData(format, Some(HANDLE(g.0))).is_ok() {
            true
        } else {
            let _ = GlobalFree(Some(g));
            false
        }
    }
}
pub fn write(owner: isize, c: &Clip) -> bool {
    write_as(owner, c, false)
}
/// The same for a login code or a password: it can be pasted, but Windows is asked not to keep it in its clipboard history
/// or send it to other devices, and other programs that keep what is copied are asked to leave it out.
pub fn write_secret(owner: isize, t: &str) -> bool {
    write_as(owner, &Clip::Text(t.into()), true)
}
fn write_as(owner: isize, c: &Clip, secret: bool) -> bool {
    unsafe {
        let Some(_open) = Open::new(owner) else { return false };
        let _ = EmptyClipboard();
        if secret {
            for name in [w!("ExcludeClipboardContentFromMonitorProcessing"), w!("CanIncludeInClipboardHistory"), w!("CanUploadToCloudClipboard")] {
                // Better not copied than kept where nobody expects it.
                if !put(RegisterClipboardFormatW(name), &0u32.to_le_bytes()) {
                    return false;
                }
            }
        }
        match c {
            Clip::Text(t) => put(CF_UNICODETEXT.0 as u32, &t.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect::<Vec<_>>()),
            Clip::Files(f) => {
                // DROPFILES: offset 20, unicode names, a double zero at the end.
                let mut b = vec![0u8; 20];
                b[0] = 20;
                b[16] = 1;
                b.extend(f.iter().flat_map(|f| f.encode_utf16().chain([0])).chain([0]).flat_map(u16::to_le_bytes));
                put(CF_HDROP.0 as u32, &b)
            }
            Clip::Image(p) => put(CF_DIB.0 as u32, &as_dib(p)),
            // Both, because half of all programs know only one of them.
            Clip::Png(b) => {
                let plain = crate::image::decode(b, 0).is_ok_and(|p| put(CF_DIB.0 as u32, &as_dib(&p)));
                put(RegisterClipboardFormatW(PNG), b) || plain
            }
        }
    }
}

/// File clipboard contents and whether the source expects a move.
pub struct FileClip {
    pub paths: Vec<PathBuf>,
    pub effect: DropEffect,
    /// Clipboard sequence observed while the payload was held open.
    pub sequence: u32,
}

/// Sequence number for detecting clipboard changes without opening it.
pub fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

fn preferred_drop_effect_format() -> Option<u32> {
    let f = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) };
    (f != 0).then_some(f)
}

/// Cheap capability probe used before opening the menu or handling shortcuts. Does not open the
/// clipboard, so another process holding it cannot stall the UI thread.
pub fn has_files() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() }
}

/// Read CF_HDROP + Preferred DropEffect. The clipboard is held only while copying the handles'
/// contents; CF_HDROP names are decoded strictly from their Unicode payload.
pub fn read_files(owner: isize) -> Option<FileClip> {
    let _open = Open::within(owner, 40)?;
    unsafe {
        if !has(CF_HDROP.0 as u32) {
            return None;
        }
        let raw = GetClipboardData(CF_HDROP.0 as u32).ok()?;
        let bytes_copy = copy(HGLOBAL(raw.0))?;
        let decoded = smooth_core::files::decode_hdrop(&bytes_copy)?;
        if decoded.is_empty() || decoded.len() > MOST_FILES as usize {
            return None;
        }
        let paths: Vec<PathBuf> = decoded.into_iter().map(|u| PathBuf::from(OsString::from_wide(&u))).collect();
        let effect = preferred_drop_effect_format().and_then(bytes).map(|b| decode_drop_effect(&b)).unwrap_or(DropEffect::Copy);
        let sequence = GetClipboardSequenceNumber();
        Some(FileClip { paths, effect, sequence })
    }
}

/// Publish files with CF_HDROP and Preferred DropEffect. Both global buffers are allocated
/// before the clipboard is opened. Handles passed to a successful SetClipboardData are owned by
/// Windows and never freed; failed allocations and failed transfers are freed explicitly.
pub fn write_files(owner: isize, paths: &[PathBuf], effect: DropEffect) -> Option<u32> {
    if paths.is_empty() {
        return None;
    }
    let wide: Vec<Vec<u16>> = paths.iter().map(|p| p.as_os_str().encode_wide().collect()).collect();
    let hdrop = encode_hdrop(&wide)?;
    let effect_bytes = encode_drop_effect(effect);
    unsafe {
        let alloc = |data: &[u8]| -> Option<HGLOBAL> {
            let g = GlobalAlloc(GMEM_MOVEABLE, data.len()).ok()?;
            let p = GlobalLock(g) as *mut u8;
            if p.is_null() {
                let _ = GlobalFree(Some(g));
                return None;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = GlobalUnlock(g);
            Some(g)
        };
        let g_files = alloc(&hdrop)?;
        let Some(g_effect) = alloc(&effect_bytes) else {
            let _ = GlobalFree(Some(g_files));
            return None;
        };
        let Some(fmt_effect) = preferred_drop_effect_format() else {
            let _ = GlobalFree(Some(g_files));
            let _ = GlobalFree(Some(g_effect));
            return None;
        };
        let Some(_open) = Open::within(owner, 8) else {
            let _ = GlobalFree(Some(g_files));
            let _ = GlobalFree(Some(g_effect));
            return None;
        };
        if EmptyClipboard().is_err() {
            let _ = GlobalFree(Some(g_files));
            let _ = GlobalFree(Some(g_effect));
            return None;
        }
        if SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(g_files.0))).is_err() {
            let _ = GlobalFree(Some(g_files));
            let _ = GlobalFree(Some(g_effect));
            let _ = EmptyClipboard();
            return None;
        }
        if SetClipboardData(fmt_effect, Some(HANDLE(g_effect.0))).is_err() {
            let _ = GlobalFree(Some(g_effect));
            // Do not leave a copyable CF_HDROP behind when the move flag could not be published.
            let _ = EmptyClipboard();
            return None;
        }
        Some(GetClipboardSequenceNumber())
    }
}

/// Clear only the exact clipboard payload we published, never a newer external clipboard.
pub fn clear_if_sequence(owner: isize, sequence: u32) -> bool {
    if sequence == 0 {
        return false;
    }
    let Some(_open) = Open::within(owner, 8) else { return false };
    unsafe {
        if GetClipboardSequenceNumber() != sequence {
            return false;
        }
        EmptyClipboard().is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages_with_passwords_are_told_apart() {
        assert!(from_passwords(b"https://passwords.google.com/entry/1?x=2\0"));
        for other in ["https://www.google.com/search?q=passwords.google.com", "https://passwords.google.com.example.com/", "https://example.com/https://passwords.google.com/", ""] {
            assert!(!from_passwords(other.as_bytes()), "{other}");
        }
    }
    #[test]
    fn transparent_pictures_lie_on_white() {
        // Clear, half red (premultiplied), solid blue, above a row of black.
        let top = [[0, 0, 0, 0], [0, 0, 128, 128], [255, 0, 0, 255]];
        let p = Pixels { w: 3, h: 2, bgra: top.into_iter().chain([[0, 0, 0, 255]; 3]).flatten().collect() };
        let back = dib(&as_dib(&p)).unwrap();
        let want = [[255, 255, 255, 255], [127, 127, 255, 255], [255, 0, 0, 255]];
        assert_eq!((back.w, back.h), (3, 2));
        assert_eq!(back.bgra, want.into_iter().chain([[0, 0, 0, 255]; 3]).flatten().collect::<Vec<u8>>());
    }
    #[test]
    fn many_files_are_kept_whole_or_not_at_all() {
        let kept = |n: u32| {
            let paths: Vec<String> = (0..n).map(|i| format!(r"C:\Trip\{i}.jpg")).collect();
            // DROPFILES, as in `write`.
            let mut b = vec![0u8; 20];
            b[0] = 20;
            b[16] = 1;
            b.extend(paths.iter().flat_map(|p| p.encode_utf16().chain([0])).chain([0]).flat_map(u16::to_le_bytes));
            unsafe {
                let g = GlobalAlloc(GMEM_FIXED, b.len()).unwrap();
                std::ptr::copy_nonoverlapping(b.as_ptr(), g.0 as *mut u8, b.len());
                let v = dropped(HDROP(g.0));
                let _ = GlobalFree(Some(g));
                (v == paths, v.len())
            }
        };
        assert_eq!(kept(800), (true, 800));
        assert_eq!(kept(MOST_FILES), (true, 2000));
        assert_eq!(kept(MOST_FILES + 1), (false, 0));
    }
}
