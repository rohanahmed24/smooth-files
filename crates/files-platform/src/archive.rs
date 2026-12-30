//! Archive browsing and safe tar.exe-backed extraction/compression.

use smooth_core::archive::{archive_kind, archive_stem, read_zip_listing, validate_archive_path, ArchiveKind, ZipEntry, ZipError};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const TAR: &str = r"C:\Windows\System32\tar.exe";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
static SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArchiveError {
    Open(String),
    UnsafePath(String),
    Extract(String),
    Compress(String),
    Collision(String),
    Io(String),
    UnsupportedFallback(String),
    Checksum(String),
    Oversize(String),
}

impl ArchiveError {
    pub fn key(&self) -> &'static str {
        match self {
            Self::Open(_) => "Couldn't open the archive",
            Self::UnsafePath(_) => "Unsafe path in archive",
            Self::Extract(_) => "Extraction failed",
            Self::Compress(_) => "Couldn't create the archive",
            Self::Collision(_) => "An item with this name already exists",
            Self::Io(_) => "Archive task failed",
            Self::UnsupportedFallback(_) => "Unsupported archive entry for fallback extraction",
            Self::Checksum(_) => "Stored archive checksum failed",
            Self::Oversize(_) => "Archive entry is too large",
        }
    }
    pub fn detail(&self) -> &str {
        match self {
            Self::Open(s) | Self::UnsafePath(s) | Self::Extract(s) | Self::Compress(s) | Self::Collision(s) | Self::Io(s) | Self::UnsupportedFallback(s) | Self::Checksum(s) | Self::Oversize(s) => s,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveRow {
    pub name: String,
    /// Normalized virtual path relative to the archive root (never a disk path).
    pub virtual_path: String,
    pub folder: bool,
    pub size: u64,
    pub compressed: u64,
    pub modified: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ArchiveListing {
    pub entries: Vec<ArchiveRow>,
}

#[derive(Clone)]
struct RowBuild {
    row: ArchiveRow,
}

fn map_zip_error(e: ZipError) -> ArchiveError {
    ArchiveError::Open(e.to_string())
}

/// Read a ZIP central directory and return the immediate children under `prefix`.
/// Unsafe member names fail closed before anything is shown or extracted.
pub fn list_zip(path: &Path, prefix: &str) -> Result<ArchiveListing, ArchiveError> {
    let mut file = File::open(path).map_err(|e| ArchiveError::Open(e.to_string()))?;
    let len = file.metadata().map_err(|e| ArchiveError::Open(e.to_string()))?.len();
    let listing = read_zip_listing(&mut file, len).map_err(map_zip_error)?;
    let prefix = if prefix.trim_matches('/').is_empty() { String::new() } else { validate_archive_path(prefix).map_err(|e| ArchiveError::UnsafePath(e.to_string()))? };
    let mut rows: BTreeMap<String, RowBuild> = BTreeMap::new();
    for entry in &listing.entries {
        let normalized = validate_archive_path(&entry.name).map_err(|e| ArchiveError::UnsafePath(format!("{}: {}", entry.name, e)))?;
        if normalized == prefix {
            continue;
        }
        let rest = if prefix.is_empty() {
            normalized.as_str()
        } else if let Some(r) = normalized.strip_prefix(&format!("{prefix}/")) {
            r
        } else {
            continue;
        };
        let mut parts = rest.split('/');
        let Some(first) = parts.next() else { continue };
        let deeper = parts.next().is_some();
        let child_path = if prefix.is_empty() { first.to_string() } else { format!("{prefix}/{first}") };
        let is_folder = entry.is_dir || deeper;
        let slot = rows
            .entry(child_path.clone())
            .or_insert_with(|| RowBuild { row: ArchiveRow { name: first.to_string(), virtual_path: child_path.clone(), folder: is_folder, size: 0, compressed: 0, modified: None } });
        if is_folder {
            slot.row.folder = true;
            if !deeper && entry.is_dir {
                slot.row.modified = entry.modified;
            }
        } else {
            slot.row.folder = false;
            slot.row.size = entry.size;
            slot.row.compressed = entry.compressed;
            slot.row.modified = entry.modified;
        }
    }
    let mut entries: Vec<ArchiveRow> = rows.into_values().map(|b| b.row).collect();
    entries.sort_by(|a, b| b.folder.cmp(&a.folder).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then_with(|| a.name.cmp(&b.name)));
    Ok(ArchiveListing { entries })
}

fn tar_output(args: &[OsString], cwd: Option<&Path>) -> Result<Output, ArchiveError> {
    let mut cmd = Command::new(TAR);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.output().map_err(|e| ArchiveError::Io(e.to_string()))
}

fn tool_error(kind: &str, out: &Output) -> ArchiveError {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let first = stderr.lines().find(|l| !l.trim().is_empty()).map(|l| l.trim().chars().take(180).collect::<String>());
    let code = out.status.code();
    let detail = match (first, code) {
        (Some(line), _) => line,
        (None, Some(c)) => format!("tar.exe exited {}", c),
        (None, None) => "tar.exe was terminated".to_string(),
    };
    match kind {
        "extract" => ArchiveError::Extract(detail),
        "compress" => ArchiveError::Compress(detail),
        _ => ArchiveError::Open(detail),
    }
}

fn is_native_crash(out: &Output) -> bool {
    out.status.code().is_none() || matches!(out.status.code().map(|c| c as u32), Some(0xC000_0005) | Some(0xC000_0409) | Some(0xC000_00FD))
}

fn tar_unicode_name_limited(out: &Output) -> bool {
    String::from_utf8_lossy(&out.stderr).contains("empty or unreadable filename")
}

fn tar_names(archive: &Path) -> Result<Vec<String>, ArchiveError> {
    let out = tar_output(&[OsString::from("-tf"), archive.as_os_str().to_os_string()], None)?;
    if !out.status.success() {
        return Err(tool_error("open", &out));
    }
    let text = std::str::from_utf8(&out.stdout).map_err(|_| ArchiveError::UnsafePath("non-UTF-8 archive member name".into()))?;
    let mut names = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        validate_archive_path(line).map_err(|e| ArchiveError::UnsafePath(format!("{line}: {e}")))?;
        names.push(line.to_string());
    }
    // Verbose listing: reject links, devices, and other special entries before extraction.
    let verbose = tar_output(&[OsString::from("-tvf"), archive.as_os_str().to_os_string()], None)?;
    if !verbose.status.success() {
        return Err(tool_error("open", &verbose));
    }
    let verbose_text = std::str::from_utf8(&verbose.stdout).map_err(|_| ArchiveError::UnsafePath("non-UTF-8 archive listing".into()))?;
    let mut verbose_count = 0usize;
    for line in verbose_text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        verbose_count += 1;
        let first = line.chars().next().unwrap_or('?');
        if !matches!(first, '-' | 'd') {
            return Err(ArchiveError::UnsafePath(format!("unsupported archive entry type '{first}'")));
        }
    }
    if verbose_count != names.len() {
        return Err(ArchiveError::UnsafePath("archive listings disagree".into()));
    }
    Ok(names)
}

fn is_zip(archive: &Path) -> bool {
    archive_kind(archive) == Some(ArchiveKind::Zip)
}

fn zip_entries(path: &Path) -> Result<Vec<ZipEntry>, ArchiveError> {
    let mut file = File::open(path).map_err(|e| ArchiveError::Open(e.to_string()))?;
    let len = file.metadata().map_err(|e| ArchiveError::Open(e.to_string()))?.len();
    let listing = read_zip_listing(&mut file, len).map_err(map_zip_error)?;
    let mut kinds: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    let mut checked_prefixes = Vec::with_capacity(listing.entries.len());
    for e in &listing.entries {
        let norm = validate_archive_path(&e.name).map_err(|err| ArchiveError::UnsafePath(format!("{}: {}", e.name, err)))?;
        let unix_mode = (e.external_attr >> 16) & 0o170000;
        if unix_mode != 0 && !matches!(unix_mode, 0o100000 | 0o040000) {
            return Err(ArchiveError::UnsafePath(format!("{}: link or special ZIP entry", e.name)));
        }
        let lower = norm.to_lowercase();
        if kinds.insert(lower.clone(), e.is_dir).is_some() {
            return Err(ArchiveError::UnsafePath(format!("{}: duplicate entry", e.name)));
        }
        checked_prefixes.push((norm.clone(), lower));
        let mut lh = [0u8; 30];
        file.seek(std::io::SeekFrom::Start(e.local_header_offset)).map_err(|x| ArchiveError::Open(x.to_string()))?;
        file.read_exact(&mut lh).map_err(|x| ArchiveError::Open(x.to_string()))?;
        if u32::from_le_bytes([lh[0], lh[1], lh[2], lh[3]]) != 0x0403_4b50 {
            return Err(ArchiveError::Open("bad local header".into()));
        }
        let lflags = u16::from_le_bytes([lh[6], lh[7]]);
        let lmethod = u16::from_le_bytes([lh[8], lh[9]]);
        if lflags & 1 != 0 || lflags != e.flags || lmethod != e.method {
            return Err(ArchiveError::UnsafePath(format!("{}: local metadata disagrees with directory", e.name)));
        }
        let nlen = u16::from_le_bytes([lh[26], lh[27]]) as u64;
        let xlen = u16::from_le_bytes([lh[28], lh[29]]) as u64;
        if nlen == 0 || nlen > 4096 || e.local_header_offset.checked_add(30 + nlen + xlen).is_none_or(|v| v > len) {
            return Err(ArchiveError::UnsafePath(format!("{}: invalid local header bounds", e.name)));
        }
        let data_start = e.local_header_offset + 30 + nlen + xlen;
        if !e.is_dir && data_start.checked_add(e.compressed).is_none_or(|v| v > len) {
            return Err(ArchiveError::UnsafePath(format!("{}: data range exceeds archive", e.name)));
        }
        file.seek(std::io::SeekFrom::Start(e.local_header_offset + 30)).map_err(|x| ArchiveError::Open(x.to_string()))?;
        let mut local_name = vec![0u8; nlen as usize];
        file.read_exact(&mut local_name).map_err(|x| ArchiveError::Open(x.to_string()))?;
        let local_decoded = smooth_core::archive::decode_zip_name(&local_name, lflags & 0x0800 != 0).map_err(|_| ArchiveError::UnsafePath(format!("{}: invalid local entry name", e.name)))?;
        let local_norm = validate_archive_path(&local_decoded).map_err(|x| ArchiveError::UnsafePath(format!("{}: {}", e.name, x)))?;
        if local_norm != norm || (lflags & 0x0800 != 0 && local_name != e.name.as_bytes()) {
            return Err(ArchiveError::UnsafePath(format!("{}: local header name mismatch", e.name)));
        }
    }
    for (norm, _) in &checked_prefixes {
        let parts: Vec<&str> = norm.split('/').collect();
        let mut prefix = String::new();
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                prefix.push('/');
            }
            prefix.push_str(part);
            if i + 1 < parts.len() && kinds.get(&prefix.to_lowercase()) == Some(&false) {
                return Err(ArchiveError::UnsafePath(format!("{}: file/directory prefix conflict", norm)));
            }
        }
    }
    Ok(listing.entries)
}

fn safe_stem(raw: &str) -> String {
    validate_archive_path(raw).ok().filter(|s| !s.contains('/')).unwrap_or_else(|| "Archive".into())
}

fn unique_sibling(parent: &Path, stem: &str, suffix: &str) -> PathBuf {
    let first = parent.join(format!("{stem}{suffix}"));
    if !first.exists() {
        return first;
    }
    for n in 2..10_000u32 {
        let candidate = parent.join(format!("{stem} ({n}){suffix}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{stem} ({}){suffix}", std::process::id()))
}

fn stage_base() -> PathBuf {
    #[cfg(test)]
    {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("target").join("v03-verification").join("archive").join("staging");
        let _ = fs::create_dir_all(&root);
        root
    }
    #[cfg(not(test))]
    {
        std::env::temp_dir()
    }
}

fn unique_stage(tag: &str) -> Result<PathBuf, ArchiveError> {
    for _ in 0..32 {
        let dir = stage_base().join(format!("smooth-files-{tag}-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(ArchiveError::Io(e.to_string())),
        }
    }
    Err(ArchiveError::Io("could not create a private staging directory".into()))
}

struct StageGuard(PathBuf);
impl Drop for StageGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(windows)]
fn is_reparse(md: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    md.file_type().is_symlink() || (md.file_attributes() & 0x400 != 0)
}
#[cfg(not(windows))]
fn is_reparse(md: &fs::Metadata) -> bool {
    md.file_type().is_symlink()
}

fn check_no_reparse(path: &Path) -> Result<(), ArchiveError> {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if p.as_os_str().is_empty() {
            break;
        }
        if let Ok(md) = fs::symlink_metadata(p) {
            if is_reparse(&md) {
                return Err(ArchiveError::UnsafePath(format!("{}: reparse point", p.display())));
            }
        }
        cur = p.parent();
    }
    Ok(())
}

fn walk_stage(root: &Path) -> Result<Vec<(PathBuf, bool)>, ArchiveError> {
    fn rec(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, bool)>) -> Result<(), ArchiveError> {
        for entry in fs::read_dir(dir).map_err(|e| ArchiveError::Extract(e.to_string()))? {
            let entry = entry.map_err(|e| ArchiveError::Extract(e.to_string()))?;
            let path = entry.path();
            let md = fs::symlink_metadata(&path).map_err(|e| ArchiveError::Extract(e.to_string()))?;
            if is_reparse(&md) {
                return Err(ArchiveError::UnsafePath(format!("{}: reparse point", path.display())));
            }
            let rel = path.strip_prefix(root).map_err(|_| ArchiveError::UnsafePath("staging escape".into()))?.to_path_buf();
            for comp in rel.components() {
                if let std::path::Component::Normal(name) = comp {
                    validate_archive_path(&name.to_string_lossy()).map_err(|e| ArchiveError::UnsafePath(e.to_string()))?;
                } else {
                    return Err(ArchiveError::UnsafePath("non-normal staged path".into()));
                }
            }
            if md.is_dir() {
                out.push((rel, true));
                rec(root, &path, out)?;
            } else if md.is_file() {
                out.push((rel, false));
            } else {
                return Err(ArchiveError::UnsafePath(format!("{}: special file", path.display())));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    rec(root, root, &mut out)?;
    out.sort_by(|a, b| a.0.components().count().cmp(&b.0.components().count()).then_with(|| a.0.cmp(&b.0)));
    Ok(out)
}

const MAX_FALLBACK_BYTES: u64 = 512 * 1024 * 1024;

fn usz(n: u64) -> Result<usize, ArchiveError> {
    usize::try_from(n).map_err(|_| ArchiveError::Oversize("entry size exceeds platform limits".into()))
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn unix_to_dos(secs: i64) -> (u16, u16) {
    let secs = secs.max(315_532_800);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    let year = year.clamp(1980, 2107);
    let date = u16::try_from(((year - 1980) << 9) | (m << 5) | d).unwrap_or(0x21);
    let time = u16::try_from((tod / 3600) << 11 | ((tod % 3600) / 60) << 5 | ((tod % 60) / 2)).unwrap_or(0);
    (date, time)
}

fn collect_store(root: &Path, rel: &str, out: &mut Vec<(PathBuf, String, bool)>) -> Result<(), ArchiveError> {
    let md = fs::symlink_metadata(root).map_err(|e| ArchiveError::Compress(e.to_string()))?;
    if is_reparse(&md) {
        return Err(ArchiveError::UnsafePath(format!("{}: reparse point", root.display())));
    }
    let name = if rel.is_empty() { String::new() } else { format!("{rel}/") };
    if md.is_dir() {
        if !rel.is_empty() {
            out.push((root.to_path_buf(), name.trim_end_matches('/').to_string(), true));
        }
        let mut kids = Vec::new();
        for entry in fs::read_dir(root).map_err(|e| ArchiveError::Compress(e.to_string()))? {
            kids.push(entry.map_err(|e| ArchiveError::Compress(e.to_string()))?);
        }
        kids.sort_by_key(|e| e.file_name());
        for kid in kids {
            let n = kid.file_name().to_string_lossy().into_owned();
            let child_rel = if rel.is_empty() { n } else { format!("{rel}/{n}") };
            collect_store(&kid.path(), &child_rel, out)?;
        }
    } else if md.is_file() {
        out.push((root.to_path_buf(), rel.to_string(), false));
    } else {
        return Err(ArchiveError::UnsafePath(format!("{}: special file", root.display())));
    }
    Ok(())
}

/// STORE-only no-crate fallback for native tar.exe crashes on non-ASCII ZIP names.
fn write_store_zip(sources: &[PathBuf], temp: &Path) -> Result<(), ArchiveError> {
    let mut items = Vec::new();
    for src in sources {
        let name = src.file_name().ok_or_else(|| ArchiveError::Compress("item has no name".into()))?.to_string_lossy().into_owned();
        validate_archive_path(&name).map_err(|e| ArchiveError::UnsafePath(e.to_string()))?;
        collect_store(src, &name, &mut items)?;
    }
    items.sort_by(|a, b| a.1.cmp(&b.1));
    if items.len() > 65_530 {
        return Err(ArchiveError::Compress("too many entries for Unicode ZIP fallback".into()));
    }
    let mut out = Vec::new();
    let mut central = Vec::new();
    let mut aggregate = 0u64;
    for (path, rel, is_dir) in &items {
        let name = if *is_dir { format!("{rel}/") } else { rel.clone() };
        let name_b = name.as_bytes();
        if name_b.len() > 65_535 {
            return Err(ArchiveError::Compress("archive name too long".into()));
        }
        let (data, size, crc) = if *is_dir {
            (Vec::new(), 0u64, 0u32)
        } else {
            let md = fs::metadata(path).map_err(|e| ArchiveError::Compress(e.to_string()))?;
            aggregate = aggregate.saturating_add(md.len());
            if aggregate > MAX_FALLBACK_BYTES {
                return Err(ArchiveError::Oversize("fallback size limit exceeded".into()));
            }
            let data = fs::read(path).map_err(|e| ArchiveError::Compress(e.to_string()))?;
            let len = data.len() as u64;
            let crc = crc32(&data);
            (data, len, crc)
        };
        let (date, time) =
            unix_to_dos(fs::metadata(path).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(315_532_800));
        let offset = out.len() as u64;
        if offset > u64::from(u32::MAX) || size > u64::from(u32::MAX) {
            return Err(ArchiveError::Compress("archive too large for fallback".into()));
        }
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0x0800u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&time.to_le_bytes());
        out.extend_from_slice(&date.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(size as u32).to_le_bytes());
        out.extend_from_slice(&(size as u32).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(&data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&time.to_le_bytes());
        central.extend_from_slice(&date.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(size as u32).to_le_bytes());
        central.extend_from_slice(&(size as u32).to_le_bytes());
        central.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        for _ in 0..4 {
            central.extend_from_slice(&0u16.to_le_bytes());
        }
        central.extend_from_slice(&(if *is_dir { 0x10u32 } else { 0u32 }).to_le_bytes());
        central.extend_from_slice(&(offset as u32).to_le_bytes());
        central.extend_from_slice(name_b);
    }
    let cd_offset = out.len() as u64;
    let cd_size = central.len() as u64;
    if cd_offset > u64::from(u32::MAX) || cd_size > u64::from(u32::MAX) {
        return Err(ArchiveError::Compress("archive too large for fallback".into()));
    }
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(items.len() as u16).to_le_bytes());
    out.extend_from_slice(&(items.len() as u16).to_le_bytes());
    out.extend_from_slice(&(cd_size as u32).to_le_bytes());
    out.extend_from_slice(&(cd_offset as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    fs::write(temp, out).map_err(|e| ArchiveError::Compress(e.to_string()))
}

fn extract_store_zip_to_stage(archive: &Path, stage: &Path) -> Result<(), ArchiveError> {
    let mut file = File::open(archive).map_err(|e| ArchiveError::Open(e.to_string()))?;
    let len = file.metadata().map_err(|e| ArchiveError::Open(e.to_string()))?.len();
    let listing = read_zip_listing(&mut file, len).map_err(map_zip_error)?;
    let mut aggregate = 0u64;
    for e in &listing.entries {
        let norm = validate_archive_path(&e.name).map_err(|err| ArchiveError::UnsafePath(format!("{}: {}", e.name, err)))?;
        let unix_mode = (e.external_attr >> 16) & 0o170000;
        if unix_mode == 0o120000 || (!e.is_dir && (e.method != 0 || e.compressed != e.size)) {
            return Err(ArchiveError::UnsupportedFallback(e.name.clone()));
        }
        if e.local_header_offset.checked_add(30).is_none_or(|v| v > len) {
            return Err(ArchiveError::Open("truncated local header".into()));
        }
        let mut lh = [0u8; 30];
        file.seek(std::io::SeekFrom::Start(e.local_header_offset)).map_err(|x| ArchiveError::Open(x.to_string()))?;
        file.read_exact(&mut lh).map_err(|x| ArchiveError::Open(x.to_string()))?;
        if u32::from_le_bytes([lh[0], lh[1], lh[2], lh[3]]) != 0x0403_4b50 {
            return Err(ArchiveError::Open("bad local header".into()));
        }
        let nlen = u16::from_le_bytes([lh[26], lh[27]]) as u64;
        let xlen = u16::from_le_bytes([lh[28], lh[29]]) as u64;
        let data_start = e.local_header_offset + 30 + nlen + xlen;
        if nlen == 0 || nlen > 4096 || data_start > len {
            return Err(ArchiveError::UnsafePath(format!("{}: invalid local header", e.name)));
        }
        file.seek(std::io::SeekFrom::Start(e.local_header_offset + 30)).map_err(|x| ArchiveError::Open(x.to_string()))?;
        let mut local_name = vec![0u8; nlen as usize];
        file.read_exact(&mut local_name).map_err(|x| ArchiveError::Open(x.to_string()))?;
        let local_str = String::from_utf8_lossy(&local_name);
        let local_norm = validate_archive_path(&local_str).map_err(|x| ArchiveError::UnsafePath(format!("{}: {}", local_str, x)))?;
        let central_norm = validate_archive_path(&e.name).map_err(|x| ArchiveError::UnsafePath(x.to_string()))?;
        if local_norm != central_norm || (e.flags & 0x0800 != 0 && local_name != e.name.as_bytes()) {
            return Err(ArchiveError::UnsafePath(format!("{}: local header name mismatch", e.name)));
        }
        if e.is_dir {
            fs::create_dir_all(stage.join(&norm)).map_err(|x| ArchiveError::Extract(x.to_string()))?;
            continue;
        }
        aggregate = aggregate.saturating_add(e.size);
        if data_start.checked_add(e.size).is_none_or(|v| v > len) || aggregate > MAX_FALLBACK_BYTES {
            return Err(ArchiveError::Oversize("stored entry data exceeds safe bounds".into()));
        }
        file.seek(std::io::SeekFrom::Start(data_start)).map_err(|x| ArchiveError::Open(x.to_string()))?;
        let mut data = vec![0u8; usz(e.size)?];
        file.read_exact(&mut data).map_err(|x| ArchiveError::Open(x.to_string()))?;
        if crc32(&data) != e.crc32 {
            return Err(ArchiveError::Checksum(format!("{}: CRC mismatch", e.name)));
        }
        let target = stage.join(&norm);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|x| ArchiveError::Extract(x.to_string()))?;
        }
        let mut out = fs::OpenOptions::new().write(true).create_new(true).open(&target).map_err(|x| ArchiveError::Extract(x.to_string()))?;
        out.write_all(&data).map_err(|x| ArchiveError::Extract(x.to_string()))?;
    }
    Ok(())
}

fn extract_into(archive: &Path, destination: &Path) -> Result<PathBuf, ArchiveError> {
    if !archive.is_file() {
        return Err(ArchiveError::Open("archive file not found".into()));
    }
    if is_zip(archive) {
        zip_entries(archive)?;
    } else {
        tar_names(archive)?;
    }
    check_no_reparse(destination)?;
    let stage = unique_stage("extract")?;
    let _guard = StageGuard(stage.clone());
    let out = tar_output(&[OsString::from("-xf"), archive.as_os_str().to_os_string(), OsString::from("-C"), stage.as_os_str().to_os_string()], None)?;
    if !out.status.success() {
        if !(is_zip(archive) && (is_native_crash(&out) || tar_unicode_name_limited(&out))) {
            return Err(tool_error("extract", &out));
        }
        fs::remove_dir_all(&stage).map_err(|e| ArchiveError::Io(e.to_string()))?;
        fs::create_dir(&stage).map_err(|e| ArchiveError::Io(e.to_string()))?;
        extract_store_zip_to_stage(archive, &stage)?;
    }
    let staged = walk_stage(&stage)?;
    let mut file_targets = HashSet::new();
    for (rel, is_dir) in &staged {
        let key = rel.to_string_lossy().to_lowercase();
        if !file_targets.insert(key) {
            return Err(ArchiveError::UnsafePath(format!("{}: duplicate staged destination", rel.display())));
        }
        let target = destination.join(rel);
        if let Ok(md) = fs::symlink_metadata(&target) {
            if *is_dir && md.is_dir() && !is_reparse(&md) {
                continue;
            }
            return Err(ArchiveError::Collision(target.display().to_string()));
        }
    }
    let existed = destination.exists();
    fs::create_dir_all(destination).map_err(|e| ArchiveError::Extract(e.to_string()))?;
    let mut created_files: Vec<PathBuf> = Vec::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    let publish = (|| -> Result<(), ArchiveError> {
        for (rel, is_dir) in &staged {
            let target = destination.join(rel);
            let source = stage.join(rel);
            if *is_dir {
                if !target.exists() {
                    fs::create_dir(&target).map_err(|e| ArchiveError::Extract(e.to_string()))?;
                    created_dirs.push(target);
                }
            } else {
                let mut input = File::open(&source).map_err(|e| ArchiveError::Extract(e.to_string()))?;
                let mut output = OpenOptions::new().write(true).create_new(true).open(&target).map_err(|e| {
                    if e.kind() == io::ErrorKind::AlreadyExists {
                        ArchiveError::Collision(target.display().to_string())
                    } else {
                        ArchiveError::Extract(e.to_string())
                    }
                })?;
                created_files.push(target.clone());
                io::copy(&mut input, &mut output).map_err(|e| ArchiveError::Extract(e.to_string()))?;
                output.flush().map_err(|e| ArchiveError::Extract(e.to_string()))?;
            }
        }
        Ok(())
    })();
    if let Err(e) = publish {
        for p in created_files.iter().rev() {
            let _ = fs::remove_file(p);
        }
        for p in created_dirs.iter().rev() {
            let _ = fs::remove_dir(p);
        }
        if !existed {
            let _ = fs::remove_dir(destination);
        }
        return Err(e);
    }
    Ok(destination.to_path_buf())
}

/// Extract an archive into `destination` without overwriting existing files.
pub fn extract_archive(archive: &Path, destination: &Path) -> Result<PathBuf, ArchiveError> {
    extract_into(archive, destination)
}

/// Extract beside the archive into its containing folder.
pub fn extract_here(archive: &Path) -> Result<PathBuf, ArchiveError> {
    let parent = archive.parent().filter(|p| !p.as_os_str().is_empty()).ok_or_else(|| ArchiveError::Io("archive has no parent folder".into()))?;
    extract_into(archive, parent)
}

/// Extract beside the archive into a collision-safe folder named after the archive stem.
pub fn extract_to_own_folder(archive: &Path) -> Result<PathBuf, ArchiveError> {
    let parent = archive.parent().filter(|p| !p.as_os_str().is_empty()).ok_or_else(|| ArchiveError::Io("archive has no parent folder".into()))?;
    let raw = archive.file_name().map(|n| archive_stem(&n.to_string_lossy())).unwrap_or_default();
    let stem = safe_stem(&raw);
    let dest = unique_sibling(parent, &stem, "");
    extract_into(archive, &dest)
}

/// Create a non-colliding ZIP beside the sources using `tar.exe` in a private staging folder.
pub fn compress_to_zip(sources: &[PathBuf], destination_dir: &Path) -> Result<PathBuf, ArchiveError> {
    if sources.is_empty() {
        return Err(ArchiveError::Compress("no items selected".into()));
    }
    let parent = sources[0].parent().ok_or_else(|| ArchiveError::Compress("selected item has no parent".into()))?.to_path_buf();
    for s in sources {
        if !s.exists() {
            return Err(ArchiveError::Compress(format!("{}: not found", s.display())));
        }
        if s.parent() != Some(parent.as_path()) {
            return Err(ArchiveError::Compress("select items from one folder".into()));
        }
    }
    check_no_reparse(&parent)?;
    check_no_reparse(destination_dir)?;
    if !destination_dir.is_dir() {
        return Err(ArchiveError::Compress("destination folder not found".into()));
    }
    let base = if sources.len() == 1 {
        let name = sources[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Archive".into());
        let mut stem = archive_stem(&name);
        if sources[0].is_file() && stem == name {
            if let Some(s) = sources[0].file_stem().map(|s| s.to_string_lossy().into_owned()) {
                stem = s;
            }
        }
        safe_stem(&stem)
    } else {
        "Archive".into()
    };
    let dest = unique_sibling(destination_dir, &base, ".zip");
    let stage = unique_stage("compress")?;
    let _guard = StageGuard(stage.clone());
    let tmp = stage.join("output.zip");
    let mut args: Vec<OsString> = vec!["-a".into(), "-c".into(), "-f".into(), tmp.as_os_str().to_os_string(), "--format".into(), "zip".into(), "--".into()];
    for s in sources {
        let name = s.file_name().ok_or_else(|| ArchiveError::Compress("item has no name".into()))?;
        args.push(name.to_os_string());
    }
    let out = tar_output(&args, Some(&parent))?;
    if !out.status.success() {
        if !is_native_crash(&out) {
            return Err(tool_error("compress", &out));
        }
        let _ = fs::remove_file(&tmp);
        write_store_zip(sources, &tmp)?;
    } else if !tmp.is_file() || fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0) == 0 {
        return Err(ArchiveError::Compress("tar.exe produced no archive".into()));
    }
    let mut input = File::open(&tmp).map_err(|e| ArchiveError::Compress(e.to_string()))?;
    let mut output = OpenOptions::new().write(true).create_new(true).open(&dest).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            ArchiveError::Collision(dest.display().to_string())
        } else {
            ArchiveError::Compress(e.to_string())
        }
    })?;
    if let Err(e) = io::copy(&mut input, &mut output) {
        drop(output);
        let _ = fs::remove_file(&dest);
        return Err(ArchiveError::Compress(e.to_string()));
    }
    output.flush().map_err(|e| ArchiveError::Compress(e.to_string()))?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root(tag: &str) -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("target").join("v03-verification").join("archive").join(format!(
            "unit-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn raw_zip(path: &Path, names: &[&str]) {
        let mut z = Vec::new();
        let mut central = Vec::new();
        for name in names {
            let offset = z.len() as u32;
            let data = b"pwn";
            z.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            z.extend_from_slice(&20u16.to_le_bytes());
            z.extend_from_slice(&0x0800u16.to_le_bytes());
            z.extend_from_slice(&0u16.to_le_bytes());
            z.extend_from_slice(&0u16.to_le_bytes());
            z.extend_from_slice(&0x0021u16.to_le_bytes());
            z.extend_from_slice(&0u32.to_le_bytes());
            z.extend_from_slice(&(data.len() as u32).to_le_bytes());
            z.extend_from_slice(&(data.len() as u32).to_le_bytes());
            z.extend_from_slice(&(name.len() as u16).to_le_bytes());
            z.extend_from_slice(&0u16.to_le_bytes());
            z.extend_from_slice(name.as_bytes());
            z.extend_from_slice(data);
            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0x0800u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0x0021u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd_offset = z.len() as u32;
        let cd_size = central.len() as u32;
        z.extend_from_slice(&central);
        z.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&(names.len() as u16).to_le_bytes());
        z.extend_from_slice(&(names.len() as u16).to_le_bytes());
        z.extend_from_slice(&cd_size.to_le_bytes());
        z.extend_from_slice(&cd_offset.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        fs::write(path, z).unwrap();
    }

    #[test]
    fn compress_browse_extract_round_trip() {
        let root = test_root("roundtrip");
        let inbox = root.join("inbox");
        let src_parent = root.join("source");
        let src = src_parent.join("docs");
        fs::create_dir_all(src.join("nested")).unwrap();
        fs::create_dir_all(&inbox).unwrap();
        fs::write(src.join("readme.txt"), b"hello archive").unwrap();
        fs::write(src.join("nested").join("নথি.txt"), "বাংলা লেখা".as_bytes()).unwrap();
        let zip = compress_to_zip(std::slice::from_ref(&src), &inbox).unwrap();
        assert_eq!(zip.file_name().unwrap(), "docs.zip");
        assert_eq!(list_zip(&zip, "").unwrap().entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec!["docs"]);
        let docs = list_zip(&zip, "docs").unwrap();
        assert!(docs.entries.iter().any(|e| e.name == "readme.txt" && !e.folder && e.size == 13 && e.compressed > 0));
        assert!(docs.entries.iter().any(|e| e.name == "nested" && e.folder));
        let nested = list_zip(&zip, "docs/nested").unwrap();
        assert!(nested.entries.iter().any(|e| e.name == "নথি.txt" && e.size > 0));
        let out = extract_here(&zip).unwrap();
        assert_eq!(fs::read(out.join("docs").join("readme.txt")).unwrap(), b"hello archive");
        assert_eq!(fs::read_to_string(out.join("docs").join("nested").join("নথি.txt")).unwrap(), "বাংলা লেখা");
        assert!(matches!(extract_here(&zip), Err(ArchiveError::Collision(_))), "second extraction must not overwrite");
        let own = extract_to_own_folder(&zip).unwrap();
        assert_eq!(own.file_name().unwrap(), "docs (2)");
        assert!(own.join("docs").join("readme.txt").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_slip_and_reserved_paths_rejected_before_extraction() {
        let root = test_root("zipslip");
        let inbox = root.join("inbox");
        fs::create_dir_all(&inbox).unwrap();
        for (idx, bad) in ["../escaped.txt", "C:/escaped.txt", "nested/../../escaped.txt", "CON.txt"].iter().enumerate() {
            let zip = inbox.join(format!("evil{idx}.zip"));
            raw_zip(&zip, &[bad]);
            assert!(matches!(list_zip(&zip, ""), Err(ArchiveError::UnsafePath(_))), "browse must reject {bad}");
            assert!(matches!(extract_here(&zip), Err(ArchiveError::UnsafePath(_))), "extract must reject {bad}");
            assert!(!root.join("escaped.txt").exists());
        }
        assert!(!inbox.join("escaped.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn deflate_round_trip_highly_compressible_ascii() {
        use smooth_core::archive::read_zip_listing;
        let root = test_root("deflate");
        let src_parent = root.join("source");
        let src = src_parent.join("logs");
        fs::create_dir_all(&src).unwrap();
        let payload = vec![b'A'; 65_536];
        fs::write(src.join("repeat.txt"), &payload).unwrap();
        let zip = compress_to_zip(std::slice::from_ref(&src), &root).unwrap();
        let mut file = File::open(&zip).unwrap();
        let len = file.metadata().unwrap().len();
        let listing = read_zip_listing(&mut file, len).unwrap();
        let member = listing.entries.iter().find(|e| e.name.ends_with("repeat.txt")).unwrap();
        assert_eq!(member.method, 8, "tar.exe should emit native DEFLATE for ASCII ZIPs");
        assert!(member.compressed < member.size / 4, "repetitive data should compress strongly");
        let listed = list_zip(&zip, "logs").unwrap();
        let row = listed.entries.iter().find(|e| e.name == "repeat.txt").unwrap();
        assert_eq!(row.size, 65_536);
        assert!(row.compressed < row.size / 4);
        let out = extract_here(&zip).unwrap();
        assert_eq!(fs::read(out.join("logs").join("repeat.txt")).unwrap(), payload);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn multiple_sources_collide_safely() {
        let root = test_root("multi");
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a.txt"), b"a").unwrap();
        fs::write(src.join("b.txt"), b"b").unwrap();
        let first = compress_to_zip(&[src.join("a.txt"), src.join("b.txt")], &src).unwrap();
        let second = compress_to_zip(&[src.join("a.txt"), src.join("b.txt")], &src).unwrap();
        assert_eq!(first.file_name().unwrap(), "Archive.zip");
        assert_eq!(second.file_name().unwrap(), "Archive (2).zip");
        let names: Vec<String> = list_zip(&first, "").unwrap().entries.into_iter().map(|e| e.name).collect();
        assert_eq!(names, vec!["a.txt", "b.txt"]);
        let _ = fs::remove_dir_all(&root);
    }
}
