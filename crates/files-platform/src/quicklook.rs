//! Off-UI-thread cancellable Quick-Look preview loader.
//!
//! Safety guarantees:
//! - Every file is opened with `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE` so Quick-Look
//!   never locks files against concurrent editing, renaming, or deletion.
//! - Images are read into a bounded memory buffer, the file handle is closed immediately, and WIC
//!   decodes strictly from an in-memory stream (`IWICStream::InitializeFromMemory`) with Fant scaling.
//! - Text files read at most 256 KiB + 1 byte and reject binary blobs cleanly.

use crate::image::{wic, Pixels, MOST_PIXELS};
use smooth_core::quicklook::{classify, decode_text_preview, DecodedText, PreviewKind, MAX_FOLDER_SCAN_ITEMS, MAX_IMAGE_FILE_BYTES, MAX_TEXT_BYTES};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_NO_MORE_FILES, GENERIC_READ, HANDLE, S_FALSE, S_OK};
use windows::Win32::Graphics::Imaging::{
    GUID_WICPixelFormat32bppPBGRA, IWICBitmapFrameDecode, IWICBitmapSource, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetFileInformationByHandle, GetFileSizeEx, ReadFile, BY_HANDLE_FILE_INFORMATION,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH, OPEN_EXISTING, WIN32_FIND_DATAW,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

#[derive(Clone, Debug)]
pub struct ImagePreview {
    pub pixels: Pixels,
    pub orig_width: u32,
    pub orig_height: u32,
    pub file_size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSummary {
    pub items: usize,
    pub folders: usize,
    pub files: usize,
    pub capped: bool,
}

#[derive(Clone, Debug)]
pub enum QuickLookPayload {
    Image(ImagePreview),
    Text(DecodedText),
    Folder(FolderSummary),
    BinarySummary { file_size: u64 },
    Error(String),
}

#[derive(Clone, Debug)]
pub struct QuickLookResult {
    pub path: PathBuf,
    pub name: String,
    pub is_folder: bool,
    pub file_size: Option<u64>,
    pub modified: Option<i64>,
    pub payload: QuickLookPayload,
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct FindGuard(HANDLE);
impl Drop for FindGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = FindClose(self.0);
        }
    }
}

struct ComGuard(bool);
impl ComGuard {
    fn enter() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // Call CoUninitialize only if we initialized COM on this thread (S_OK/S_FALSE);
        // RPC_E_CHANGED_MODE means the thread already has an STA apartment.
        Self(hr == S_OK || hr == S_FALSE)
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn wide_z(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

fn filetime_unix(ft: windows::Win32::Foundation::FILETIME) -> Option<i64> {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
    (ticks > 0).then(|| (ticks / 10_000_000) as i64 - 11_644_473_600)
}

/// Open a file read-only with full share flags (`READ | WRITE | DELETE`) so Quick-Look never locks files.
fn open_shared_read(path: &Path) -> windows::core::Result<OwnedHandle> {
    let wide = wide_z(path);
    let handle = unsafe { CreateFileW(PCWSTR(wide.as_ptr()), GENERIC_READ.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, None) }?;
    Ok(OwnedHandle(handle))
}

fn handle_meta(handle: HANDLE) -> (u64, Option<i64>) {
    let mut size: i64 = 0;
    let file_size = if unsafe { GetFileSizeEx(handle, &mut size) }.is_ok() && size >= 0 { size as u64 } else { 0 };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let modified = if unsafe { GetFileInformationByHandle(handle, &mut info) }.is_ok() { filetime_unix(info.ftLastWriteTime) } else { None };
    (file_size, modified)
}

fn read_bounded(handle: HANDLE, limit: usize, cancel: &AtomicBool) -> Result<Option<Vec<u8>>, String> {
    let mut out = Vec::with_capacity(limit.min(64 * 1024));
    let mut chunk = [0u8; 32 * 1024];
    while out.len() < limit {
        if cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        let want = (limit - out.len()).min(chunk.len()) as u32;
        let mut read = 0u32;
        unsafe { ReadFile(handle, Some(&mut chunk[..want as usize]), Some(&mut read), None) }.map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..read as usize]);
    }
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    Ok(Some(out))
}

/// Decode an image from memory bytes using WIC stream decoder (never holds a file handle).
/// Returns `(Pixels, orig_width, orig_height)`.
pub fn decode_image_bytes(bytes: &[u8], max_dim: u32) -> windows::core::Result<(Pixels, u32, u32)> {
    let _com = ComGuard::enter();
    unsafe {
        let factory = wic()?;
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let frames = decoder.GetFrameCount()?.clamp(1, 16);
        let mut best: Option<(u32, u32, IWICBitmapFrameDecode)> = None;
        for i in 0..frames {
            let frame = decoder.GetFrame(i)?;
            let (mut w, mut h) = (0, 0);
            frame.GetSize(&mut w, &mut h)?;
            if w == 0 || h == 0 {
                continue;
            }
            if best.as_ref().is_none_or(|b| w.max(h) > b.0.max(b.1)) {
                best = Some((w, h, frame));
            }
            // For animated GIFs and multi-page images, prefer frame 0 unless it's tiny icon sizes.
            if frames > 1 && i == 0 && w >= 256 && h >= 256 {
                break;
            }
        }
        let (orig_w, orig_h, frame) = best.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
        let mut src: IWICBitmapSource = frame.cast()?;
        let (mut dst_w, mut dst_h) = (orig_w, orig_h);
        if max_dim > 0 && orig_w.max(orig_h) > max_dim {
            let scale = max_dim as f64 / orig_w.max(orig_h) as f64;
            dst_w = ((orig_w as f64 * scale).round() as u32).max(1);
            dst_h = ((orig_h as f64 * scale).round() as u32).max(1);
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&src, dst_w, dst_h, WICBitmapInterpolationModeFant)?;
            src = scaler.cast()?;
        }
        let n = (dst_w as usize).saturating_mul(dst_h as usize);
        if n == 0 || n > MOST_PIXELS {
            return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
        }
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(&src, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut bgra = Vec::new();
        bgra.try_reserve_exact(n * 4).map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY))?;
        bgra.resize(n * 4, 0);
        converter.CopyPixels(std::ptr::null(), dst_w * 4, &mut bgra)?;
        Ok((Pixels { w: dst_w, h: dst_h, bgra }, orig_w, orig_h))
    }
}

/// Decode a Grid thumbnail without ever locking the source file. The shared-read handle is closed
/// before WIC sees the bytes, and `max_dim` bounds the retained bitmap size.
pub fn thumbnail(path: &Path, max_dim: u32, cancel: &AtomicBool) -> Result<Option<Pixels>, String> {
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    let bytes = {
        let handle = open_shared_read(path).map_err(|e| e.to_string())?;
        let (size, _) = handle_meta(handle.0);
        if size == 0 || size > MAX_IMAGE_FILE_BYTES {
            return Ok(None);
        }
        let Some(bytes) = read_bounded(handle.0, MAX_IMAGE_FILE_BYTES as usize, cancel)? else {
            return Ok(None);
        };
        bytes
    };
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    let (pixels, _, _) = decode_image_bytes(&bytes, max_dim.min(512)).map_err(|e| e.to_string())?;
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    Ok(Some(pixels))
}

fn summarize_folder(dir: &Path, cancel: &AtomicBool) -> Result<Option<FolderSummary>, String> {
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    let pattern = wide_z(&dir.join("*"));
    let mut data = WIN32_FIND_DATAW::default();
    let handle = match unsafe { FindFirstFileExW(PCWSTR(pattern.as_ptr()), FindExInfoBasic, &mut data as *mut _ as _, FindExSearchNameMatch, None, FIND_FIRST_EX_LARGE_FETCH) } {
        Ok(h) => h,
        Err(e) => {
            if e.code() == ERROR_NO_MORE_FILES.to_hresult() {
                return Ok(Some(FolderSummary { items: 0, folders: 0, files: 0, capped: false }));
            }
            return Err(e.to_string());
        }
    };
    let _guard = FindGuard(handle);

    let mut folders = 0usize;
    let mut files = 0usize;
    let mut capped = false;
    let mut iter = 0usize;
    loop {
        if iter & 63 == 0 && cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        iter += 1;
        let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
        let name = &data.cFileName[..len];
        let dot = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
        if !dot {
            if (data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
                folders += 1;
            } else {
                files += 1;
            }
            if folders + files >= MAX_FOLDER_SCAN_ITEMS {
                capped = true;
                break;
            }
        }
        if let Err(e) = unsafe { FindNextFileW(handle, &mut data) } {
            if e.code() == ERROR_NO_MORE_FILES.to_hresult() {
                break;
            }
            return Err(e.to_string());
        }
    }
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    Ok(Some(FolderSummary { items: folders + files, folders, files, capped }))
}

fn display_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

fn fallback_modified(path: &Path) -> Option<i64> {
    let t = std::fs::symlink_metadata(path).ok()?.modified().ok()?;
    t.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
}

/// Load a Quick-Look preview off the UI thread. Returns `None` if cancelled before completion.
pub fn load_preview(path: &Path, is_folder: bool, max_dim: u32, cancel: &AtomicBool) -> Option<QuickLookResult> {
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let name = display_name(path);
    match classify(path, is_folder) {
        PreviewKind::Folder => {
            let modified = fallback_modified(path);
            let payload = match summarize_folder(path, cancel) {
                Ok(Some(summary)) => QuickLookPayload::Folder(summary),
                Ok(None) => return None,
                Err(err) => QuickLookPayload::Error(err),
            };
            Some(QuickLookResult { path: path.to_path_buf(), name, is_folder: true, file_size: None, modified, payload })
        }
        PreviewKind::Image => {
            let handle = match open_shared_read(path) {
                Ok(h) => h,
                Err(e) => {
                    return Some(QuickLookResult {
                        path: path.to_path_buf(),
                        name,
                        is_folder: false,
                        file_size: None,
                        modified: fallback_modified(path),
                        payload: QuickLookPayload::Error(e.to_string()),
                    });
                }
            };
            let (file_size, modified) = handle_meta(handle.0);
            if file_size == 0 || file_size > MAX_IMAGE_FILE_BYTES {
                drop(handle);
                return Some(QuickLookResult { path: path.to_path_buf(), name, is_folder: false, file_size: Some(file_size), modified, payload: QuickLookPayload::BinarySummary { file_size } });
            }
            let bytes = match read_bounded(handle.0, file_size as usize, cancel) {
                Ok(Some(b)) => b,
                Ok(None) => return None,
                Err(err) => {
                    return Some(QuickLookResult { path: path.to_path_buf(), name, is_folder: false, file_size: Some(file_size), modified, payload: QuickLookPayload::Error(err) });
                }
            };
            // Release file handle immediately before WIC decoding so zero locks remain.
            drop(handle);
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            let payload = match decode_image_bytes(&bytes, max_dim) {
                Ok((pixels, orig_width, orig_height)) => QuickLookPayload::Image(ImagePreview { pixels, orig_width, orig_height, file_size }),
                Err(_) => QuickLookPayload::BinarySummary { file_size },
            };
            Some(QuickLookResult { path: path.to_path_buf(), name, is_folder: false, file_size: Some(file_size), modified, payload })
        }
        PreviewKind::Text => {
            let handle = match open_shared_read(path) {
                Ok(h) => h,
                Err(e) => {
                    return Some(QuickLookResult {
                        path: path.to_path_buf(),
                        name,
                        is_folder: false,
                        file_size: None,
                        modified: fallback_modified(path),
                        payload: QuickLookPayload::Error(e.to_string()),
                    });
                }
            };
            let (file_size, modified) = handle_meta(handle.0);
            let bytes = match read_bounded(handle.0, MAX_TEXT_BYTES + 1, cancel) {
                Ok(Some(b)) => b,
                Ok(None) => return None,
                Err(err) => {
                    return Some(QuickLookResult { path: path.to_path_buf(), name, is_folder: false, file_size: Some(file_size), modified, payload: QuickLookPayload::Error(err) });
                }
            };
            drop(handle);
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            let payload = match decode_text_preview(&bytes, file_size) {
                Some(decoded) => QuickLookPayload::Text(decoded),
                None => QuickLookPayload::BinarySummary { file_size },
            };
            Some(QuickLookResult { path: path.to_path_buf(), name, is_folder: false, file_size: Some(file_size), modified, payload })
        }
        PreviewKind::BinarySummary => {
            let (file_size, modified) = match open_shared_read(path) {
                Ok(h) => {
                    let meta = handle_meta(h.0);
                    drop(h);
                    (Some(meta.0), meta.1)
                }
                Err(_) => {
                    let meta = std::fs::symlink_metadata(path).ok();
                    (meta.as_ref().map(|m| m.len()), fallback_modified(path))
                }
            };
            Some(QuickLookResult { path: path.to_path_buf(), name, is_folder: false, file_size, modified, payload: QuickLookPayload::BinarySummary { file_size: file_size.unwrap_or(0) } })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::save_png;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrd};

    fn test_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, AtomicOrd::Relaxed);
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let base = manifest.parent().unwrap().parent().unwrap().join("target").join("v03-verification").join("quicklook");
        let dir = base.join(format!("{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn image_text_binary_folder_and_truncation_load_cleanly() {
        let dir = test_dir("kinds");
        let _cleanup = Cleanup(dir.clone());
        let cancel = AtomicBool::new(false);

        // 1. Real PNG image decoded via WIC stream with Fant scaling.
        let png_path = dir.join("sample.png");
        let pixels = Pixels { w: 400, h: 200, bgra: vec![200u8; 400 * 200 * 4] };
        let _com = ComGuard::enter();
        save_png(&png_path, &pixels).unwrap();
        let img = load_preview(&png_path, false, 100, &cancel).unwrap();
        match img.payload {
            QuickLookPayload::Image(preview) => {
                assert_eq!((preview.orig_width, preview.orig_height), (400, 200));
                assert_eq!((preview.pixels.w, preview.pixels.h), (100, 50));
                assert!(preview.file_size > 0);
            }
            other => panic!("expected Image payload, got {other:?}"),
        }

        // 2. Large text file (> 256 KiB) truncates safely and preserves Bengali UTF-8.
        let text_path = dir.join("নোট.txt");
        let big_text = "বাংলা লেখা — Smooth Files\n".repeat(12_000);
        std::fs::write(&text_path, big_text.as_bytes()).unwrap();
        let txt = load_preview(&text_path, false, 800, &cancel).unwrap();
        match txt.payload {
            QuickLookPayload::Text(decoded) => {
                assert!(decoded.truncated);
                assert!(decoded.bytes_shown <= MAX_TEXT_BYTES);
                assert_eq!(decoded.total_bytes, big_text.len() as u64);
                assert_eq!(decoded.lines[0], "বাংলা লেখা — Smooth Files");
            }
            other => panic!("expected Text payload, got {other:?}"),
        }

        // 3. Binary blob with `.txt` extension is rejected and shown as BinarySummary.
        let fake_txt = dir.join("binary.txt");
        std::fs::write(&fake_txt, b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\xff\xfe").unwrap();
        let bin = load_preview(&fake_txt, false, 800, &cancel).unwrap();
        assert!(matches!(bin.payload, QuickLookPayload::BinarySummary { file_size: 12 }));

        // 4. Folder summary counts direct child folders and files accurately.
        std::fs::create_dir(dir.join("sub")).unwrap();
        let folder = load_preview(&dir, true, 800, &cancel).unwrap();
        match folder.payload {
            QuickLookPayload::Folder(summary) => {
                assert_eq!(summary.folders, 1);
                assert_eq!(summary.files, 3);
                assert_eq!(summary.items, 4);
                assert!(!summary.capped);
            }
            other => panic!("expected Folder payload, got {other:?}"),
        }
    }

    #[test]
    fn shared_read_handle_never_locks_concurrent_writes_or_deletes() {
        let dir = test_dir("nonlock");
        let _cleanup = Cleanup(dir.clone());
        let file = dir.join("mutable.txt");
        std::fs::write(&file, b"initial").unwrap();

        let held = open_shared_read(&file).expect("open shared read");
        // While our Quick-Look handle is held open, another writer can modify the file...
        std::fs::write(&file, b"updated while preview open").expect("concurrent write must succeed");
        // ...and rename/delete must also succeed without sharing violation!
        let renamed = dir.join("renamed.txt");
        std::fs::rename(&file, &renamed).expect("rename while handle open must succeed");
        drop(held);
        assert_eq!(std::fs::read_to_string(&renamed).unwrap(), "updated while preview open");
    }

    #[test]
    fn rapid_cancellation_aborts_immediately() {
        let dir = test_dir("cancel");
        let _cleanup = Cleanup(dir.clone());
        let file = dir.join("note.md");
        std::fs::write(&file, b"# hello\n").unwrap();
        let cancelled = AtomicBool::new(true);
        assert!(load_preview(&file, false, 800, &cancelled).is_none());
        assert!(load_preview(&dir, true, 800, &cancelled).is_none());
    }
    #[test]
    fn thumbnail_decodes_on_fresh_thread_and_uses_non_locking_shared_read() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let base = manifest.parent().unwrap().parent().unwrap().join("target").join("v04-verification").join("ui");
        let dir = base.join(format!("thumbnail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _cleanup = Cleanup(dir.clone());
        let path = dir.join("gradient.png");
        let pixels = Pixels { w: 96, h: 64, bgra: (0..96 * 64).flat_map(|i| [i as u8, (i * 3) as u8, (i * 7) as u8, 255]).collect() };
        {
            let _com = ComGuard::enter();
            save_png(&path, &pixels).unwrap();
        }
        // Hold the exact shared-read handle used by the thumbnail path while renaming/rewriting the
        // source; a share violation fails immediately on Windows.
        let held = open_shared_read(&path).expect("shared open");
        std::fs::OpenOptions::new().write(true).open(&path).expect("concurrent write open must not be blocked");
        let renamed = dir.join("renamed.png");
        std::fs::rename(&path, &renamed).expect("rename must not be blocked by decoder sharing");
        drop(held);
        let worker_path = renamed.clone();
        let cancel = AtomicBool::new(false);
        let decoded = std::thread::spawn(move || thumbnail(&worker_path, 64, &cancel)).join().unwrap().expect("thumbnail decode");
        let decoded = decoded.expect("PNG should decode");
        assert_eq!((decoded.w, decoded.h), (64, 43));
        assert!(renamed.exists(), "decoded pixels outlive file move");
        let spent = AtomicBool::new(true);
        assert!(thumbnail(&renamed, 64, &spent).unwrap().is_none());
    }
}
