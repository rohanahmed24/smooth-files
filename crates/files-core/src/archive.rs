//! Pure archive metadata: bounded ZIP/ZIP64 central-directory parsing and shared path safety.

use std::fmt;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub const MAX_ENTRIES: usize = 200_000;
pub const METADATA_BUDGET: usize = 16 * 1024 * 1024;
pub const MAX_NAME_LEN: usize = 4096;
const MAX_EOCD_SEARCH: u64 = 22 + 65_535;
const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_ZIP64_EOCD: u32 = 0x0606_4b50;
const SIG_ZIP64_LOCATOR: u32 = 0x0706_4b50;
const SIG_CENTRAL: u32 = 0x0201_4b50;
const SENTINEL_U16: u16 = 0xFFFF;
const SENTINEL_U32: u32 = 0xFFFF_FFFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveKind {
    Zip,
    SevenZip,
    Tar,
    TarGz,
    Tgz,
    Rar,
    Gz,
}

impl ArchiveKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::SevenZip => "7Z",
            Self::Tar => "TAR",
            Self::TarGz => "TAR.GZ",
            Self::Tgz => "TGZ",
            Self::Rar => "RAR",
            Self::Gz => "GZ",
        }
    }
    pub fn extractable(self) -> bool {
        !matches!(self, Self::Gz)
    }
}

pub fn archive_kind(path: &Path) -> Option<ArchiveKind> {
    let lower = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".tar.gz") {
        Some(ArchiveKind::TarGz)
    } else if lower.ends_with(".zip") {
        Some(ArchiveKind::Zip)
    } else if lower.ends_with(".7z") {
        Some(ArchiveKind::SevenZip)
    } else if lower.ends_with(".tgz") {
        Some(ArchiveKind::Tgz)
    } else if lower.ends_with(".tar") {
        Some(ArchiveKind::Tar)
    } else if lower.ends_with(".rar") {
        Some(ArchiveKind::Rar)
    } else if lower.ends_with(".gz") {
        Some(ArchiveKind::Gz)
    } else {
        None
    }
}

pub fn is_browseable_zip(path: &Path) -> bool {
    archive_kind(path) == Some(ArchiveKind::Zip)
}

/// Strip a known archive suffix for a destination folder or ZIP name.
pub fn archive_stem(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for suffix in [".tar.gz", ".tgz", ".zip", ".7z", ".tar", ".rar", ".gz"] {
        if lower.ends_with(suffix) && name.len() > suffix.len() {
            return name[..name.len() - suffix.len()].to_string();
        }
    }
    name.to_string()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub compressed: u64,
    pub modified: Option<i64>,
    pub crc32: u32,
    pub method: u16,
    pub flags: u16,
    pub external_attr: u32,
    pub local_header_offset: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipListing {
    pub entries: Vec<ZipEntry>,
    pub comment: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZipError {
    NotZip,
    Truncated,
    BadDirectory,
    Unsupported(String),
    TooLarge,
}

impl fmt::Display for ZipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotZip => f.write_str("not a ZIP archive"),
            Self::Truncated => f.write_str("truncated ZIP archive"),
            Self::BadDirectory => f.write_str("invalid ZIP central directory"),
            Self::Unsupported(reason) => write!(f, "unsupported ZIP feature: {reason}"),
            Self::TooLarge => f.write_str("ZIP metadata exceeds safe limits"),
        }
    }
}
impl std::error::Error for ZipError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchivePathError {
    Empty,
    Absolute,
    DrivePrefix,
    Traversal,
    ReservedDevice,
    IllegalCharacter,
    TrailingDotOrSpace,
    TooLong,
}

impl fmt::Display for ArchivePathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "empty archive path",
            Self::Absolute => "absolute archive path",
            Self::DrivePrefix => "drive-prefixed archive path",
            Self::Traversal => "parent traversal in archive path",
            Self::ReservedDevice => "reserved Windows device name in archive path",
            Self::IllegalCharacter => "illegal character in archive path",
            Self::TrailingDotOrSpace => "archive name ends with dot or space",
            Self::TooLong => "archive path is too long",
        })
    }
}
impl std::error::Error for ArchivePathError {}

/// Validate one archive member name and return its normalized `/`-separated virtual path.
/// Fail closed: absolute/UNC/drive paths, `..`, ADS colons, control bytes, reserved device
/// names (even with extensions), and trailing dots/spaces are rejected. Benign `./` and
/// repeated separators are normalized; a single trailing separator marks a directory.
pub fn validate_archive_path(name: &str) -> Result<String, ArchivePathError> {
    if name.is_empty() {
        return Err(ArchivePathError::Empty);
    }
    if name.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(ArchivePathError::IllegalCharacter);
    }
    let bytes = name.as_bytes();
    if bytes[0] == b'/' || bytes[0] == b'\\' {
        return Err(ArchivePathError::Absolute);
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(ArchivePathError::DrivePrefix);
    }
    if name.contains(':') || name.chars().any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*')) {
        return Err(ArchivePathError::IllegalCharacter);
    }
    let mut parts = Vec::new();
    for raw in name.split(['/', '\\']) {
        if raw.is_empty() || raw == "." {
            continue;
        }
        if raw == ".." {
            return Err(ArchivePathError::Traversal);
        }
        if raw.ends_with('.') || raw.ends_with(' ') {
            return Err(ArchivePathError::TrailingDotOrSpace);
        }
        if raw.encode_utf16().count() > 255 {
            return Err(ArchivePathError::TooLong);
        }
        if is_reserved_device(raw) {
            return Err(ArchivePathError::ReservedDevice);
        }
        parts.push(raw);
    }
    if parts.is_empty() {
        return Err(ArchivePathError::Empty);
    }
    let joined = parts.join("/");
    if joined.len() > MAX_NAME_LEN {
        return Err(ArchivePathError::TooLong);
    }
    Ok(joined)
}

fn is_reserved_device(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).trim_end_matches([' ', '.']).to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$") {
        return true;
    }
    let chars: Vec<char> = stem.chars().collect();
    if chars.len() == 4 && (chars[0..3] == ['C', 'O', 'M'] || chars[0..3] == ['L', 'P', 'T']) {
        let tail = chars[3];
        return matches!(tail, '1'..='9' | '¹' | '²' | '³');
    }
    false
}

pub fn dos_to_unix(date: u16, time: u16) -> Option<i64> {
    let year = 1980 + i64::from((date >> 9) & 0x7f);
    let month = i64::from((date >> 5) & 0x0f);
    let day = i64::from(date & 0x1f);
    let hour = i64::from((time >> 11) & 0x1f);
    let minute = i64::from((time >> 5) & 0x3f);
    let second = i64::from(time & 0x1f) * 2;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400 + hour * 3_600 + minute * 60 + second)
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn u64_at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3], b[i + 4], b[i + 5], b[i + 6], b[i + 7]])
}

fn read_exact_at<R: Read + Seek>(r: &mut R, offset: u64, buf: &mut [u8]) -> Result<(), ZipError> {
    r.seek(SeekFrom::Start(offset)).map_err(|_| ZipError::Truncated)?;
    r.read_exact(buf).map_err(|_| ZipError::Truncated)
}

pub fn decode_zip_name(bytes: &[u8], utf8: bool) -> Result<String, ZipError> {
    if utf8 {
        std::str::from_utf8(bytes).map(|s| s.to_string()).map_err(|_| ZipError::Unsupported("invalid UTF-8 entry name".into()))
    } else {
        Ok(cp437_decode(bytes))
    }
}

fn cp437_decode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b < 0x80 {
            out.push(char::from(b));
        } else {
            out.push(CP437_HIGH.chars().nth(usize::from(b - 0x80)).unwrap_or('\u{FFFD}'));
        }
    }
    out
}

const CP437_HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

/// Read a ZIP central directory using bounded seeks. Supports classic ZIP and ZIP64 EOCD,
/// locator, and `0x0001` extra fields. Rejects multi-disk and encrypted archives.
pub fn read_zip_listing<R: Read + Seek>(r: &mut R, file_len: u64) -> Result<ZipListing, ZipError> {
    if file_len < 22 {
        return Err(ZipError::NotZip);
    }
    let tail_len = file_len.min(MAX_EOCD_SEARCH) as usize;
    let tail_start = file_len - tail_len as u64;
    let mut tail = vec![0u8; tail_len];
    read_exact_at(r, tail_start, &mut tail)?;
    let mut eocd_at = None;
    for i in (0..=tail_len - 22).rev() {
        if u32_at(&tail, i) == SIG_EOCD && i + 22 + usize::from(u16_at(&tail, i + 20)) == tail_len {
            eocd_at = Some(i);
            break;
        }
    }
    let eocd = eocd_at.ok_or(ZipError::NotZip)?;
    let eocd_pos = tail_start + eocd as u64;
    let disk = u16_at(&tail, eocd + 4);
    let cd_disk = u16_at(&tail, eocd + 6);
    let disk_entries = u16_at(&tail, eocd + 8);
    let total_entries = u16_at(&tail, eocd + 10);
    let cd_size = u64::from(u32_at(&tail, eocd + 12));
    let cd_offset = u64::from(u32_at(&tail, eocd + 16));
    let comment_len = usize::from(u16_at(&tail, eocd + 20));
    let comment_bytes = tail.get(eocd + 22..eocd + 22 + comment_len).ok_or(ZipError::BadDirectory)?;
    let comment = String::from_utf8_lossy(comment_bytes).into_owned();

    let needs_zip64 =
        disk == SENTINEL_U16 || cd_disk == SENTINEL_U16 || disk_entries == SENTINEL_U16 || total_entries == SENTINEL_U16 || cd_size == u64::from(SENTINEL_U32) || cd_offset == u64::from(SENTINEL_U32);
    let mut directory_limit = eocd_pos;
    let (entries_total, cd_size, cd_offset) = if needs_zip64 {
        if eocd_pos < 20 {
            return Err(ZipError::BadDirectory);
        }
        let mut loc = [0u8; 20];
        read_exact_at(r, eocd_pos - 20, &mut loc)?;
        if u32_at(&loc, 0) != SIG_ZIP64_LOCATOR || u32_at(&loc, 4) != 0 || u32_at(&loc, 16) != 1 {
            return Err(ZipError::Unsupported("missing or multi-disk ZIP64 locator".into()));
        }
        let z64_pos = u64_at(&loc, 8);
        directory_limit = z64_pos;
        if z64_pos.checked_add(56).is_none_or(|end| end > file_len) {
            return Err(ZipError::Truncated);
        }
        let mut z = [0u8; 56];
        read_exact_at(r, z64_pos, &mut z)?;
        if u32_at(&z, 0) != SIG_ZIP64_EOCD {
            return Err(ZipError::BadDirectory);
        }
        let record_size = u64_at(&z, 4);
        if record_size < 44 || z64_pos.checked_add(12).and_then(|v| v.checked_add(record_size)).is_none_or(|end| end > eocd_pos - 20) {
            return Err(ZipError::BadDirectory);
        }
        if u32_at(&z, 16) != 0 || u32_at(&z, 20) != 0 {
            return Err(ZipError::Unsupported("multi-disk ZIP64 archive".into()));
        }
        let d_entries = u64_at(&z, 24);
        let t_entries = u64_at(&z, 32);
        if d_entries != t_entries {
            return Err(ZipError::Unsupported("multi-disk ZIP64 archive".into()));
        }
        (t_entries, u64_at(&z, 40), u64_at(&z, 48))
    } else {
        if disk != 0 || cd_disk != 0 || disk_entries != total_entries {
            return Err(ZipError::Unsupported("multi-disk ZIP archive".into()));
        }
        (u64::from(total_entries), cd_size, cd_offset)
    };
    if entries_total > MAX_ENTRIES as u64 {
        return Err(ZipError::TooLarge);
    }
    if cd_offset.checked_add(cd_size).is_none_or(|end| end > file_len || end > directory_limit) {
        return Err(ZipError::Truncated);
    }
    let mut entries = Vec::with_capacity(entries_total as usize);
    let mut pos = cd_offset;
    let mut name_budget = 0usize;
    let cd_end = cd_offset + cd_size;
    for _ in 0..entries_total {
        if pos.checked_add(46).is_none_or(|end| end > cd_end) {
            return Err(ZipError::Truncated);
        }
        let mut h = [0u8; 46];
        read_exact_at(r, pos, &mut h)?;
        if u32_at(&h, 0) != SIG_CENTRAL {
            return Err(ZipError::BadDirectory);
        }
        let flags = u16_at(&h, 8);
        let method = u16_at(&h, 10);
        let time = u16_at(&h, 12);
        let date = u16_at(&h, 14);
        let crc32 = u32_at(&h, 16);
        let mut csize = u64::from(u32_at(&h, 20));
        let mut usize_ = u64::from(u32_at(&h, 24));
        let name_len = usize::from(u16_at(&h, 28));
        let extra_len = usize::from(u16_at(&h, 30));
        let comment_len_e = usize::from(u16_at(&h, 32));
        let mut start_disk = u16_at(&h, 34);
        let external_attr = u32_at(&h, 38);
        let mut local_offset = u64::from(u32_at(&h, 42));
        if name_len == 0 || name_len > MAX_NAME_LEN || extra_len > 65_535 || comment_len_e > 65_535 {
            return Err(ZipError::BadDirectory);
        }
        if flags & 1 != 0 {
            return Err(ZipError::Unsupported("encrypted ZIP entry".into()));
        }
        let var_len = name_len + extra_len + comment_len_e;
        let var_start = pos + 46;
        if var_start.checked_add(var_len as u64).is_none_or(|end| end > cd_end) {
            return Err(ZipError::Truncated);
        }
        let mut var = vec![0u8; var_len];
        read_exact_at(r, var_start, &mut var)?;
        name_budget = name_budget.saturating_add(name_len);
        if name_budget > METADATA_BUDGET {
            return Err(ZipError::TooLarge);
        }
        let name_bytes = &var[..name_len];
        let name = decode_zip_name(name_bytes, flags & 0x0800 != 0)?;
        let extra = &var[name_len..name_len + extra_len];
        let mut epos = 0usize;
        let mut need_size = usize_ == u64::from(SENTINEL_U32);
        let mut need_csize = csize == u64::from(SENTINEL_U32);
        let mut need_offset = local_offset == u64::from(SENTINEL_U32);
        let mut need_disk = start_disk == SENTINEL_U16;
        while epos + 4 <= extra.len() {
            let id = u16_at(extra, epos);
            let sz = usize::from(u16_at(extra, epos + 2));
            epos += 4;
            if epos + sz > extra.len() {
                return Err(ZipError::BadDirectory);
            }
            if id == 0x0001 {
                let mut q = epos;
                let end = epos + sz;
                if need_size {
                    if q + 8 > end {
                        return Err(ZipError::BadDirectory);
                    }
                    usize_ = u64_at(extra, q);
                    q += 8;
                    need_size = false;
                }
                if need_csize {
                    if q + 8 > end {
                        return Err(ZipError::BadDirectory);
                    }
                    csize = u64_at(extra, q);
                    q += 8;
                    need_csize = false;
                }
                if need_offset {
                    if q + 8 > end {
                        return Err(ZipError::BadDirectory);
                    }
                    local_offset = u64_at(extra, q);
                    q += 8;
                    need_offset = false;
                }
                if need_disk {
                    if q + 4 > end {
                        return Err(ZipError::BadDirectory);
                    }
                    start_disk = if u32_at(extra, q) == 0 { 0 } else { 1 };
                    q += 4;
                    need_disk = false;
                }
                let _ = q;
            }
            epos += sz;
        }
        if need_size || need_csize || need_offset || need_disk {
            return Err(ZipError::Unsupported("missing ZIP64 extended information".into()));
        }
        if start_disk != 0 {
            return Err(ZipError::Unsupported("multi-disk ZIP entry".into()));
        }
        if local_offset >= cd_offset || local_offset >= file_len {
            return Err(ZipError::BadDirectory);
        }
        let is_dir = name.ends_with('/') || name.ends_with('\\') || (external_attr & 0x10 != 0) || (((external_attr >> 16) & 0o170000) == 0o040000);
        entries.push(ZipEntry { name, is_dir, size: usize_, compressed: csize, modified: dos_to_unix(date, time), crc32, method, flags, external_attr, local_header_offset: local_offset });
        pos = var_start + var_len as u64;
    }
    Ok(ZipListing { entries, comment })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn put16(v: &mut Vec<u8>, x: u16) {
        v.extend_from_slice(&x.to_le_bytes());
    }
    fn put32(v: &mut Vec<u8>, x: u32) {
        v.extend_from_slice(&x.to_le_bytes());
    }
    fn put64(v: &mut Vec<u8>, x: u64) {
        v.extend_from_slice(&x.to_le_bytes());
    }

    #[test]
    fn cp437_table_is_complete() {
        assert_eq!(CP437_HIGH.chars().count(), 128);
        assert_eq!(cp437_decode(&[0x82, 0x4d, 0x9c]), "éM£");
    }

    #[test]
    fn unsafe_member_names_are_rejected() {
        for bad in [
            "../evil.txt",
            "a/../../evil",
            "C:\\evil.txt",
            "C:evil",
            "/etc/passwd",
            "\\\\server\\share\\x",
            "\\root",
            "a/aux.txt",
            "CON",
            "nul.tar.gz",
            "COM1.log",
            "lpt9",
            "file.txt:ads",
            "bad\x01name",
            "trailing. ",
            "x/name.",
            "",
        ] {
            assert!(validate_archive_path(bad).is_err(), "must reject {bad:?}");
        }
        for (input, expected) in [("./docs/readme.txt", "docs/readme.txt"), ("docs\\readme.txt", "docs/readme.txt"), ("docs/", "docs"), ("bn/নথি.txt", "bn/নথি.txt"), ("a//b.txt", "a/b.txt")]
        {
            assert_eq!(validate_archive_path(input).unwrap(), expected);
        }
    }

    #[test]
    fn archive_kinds_and_stems() {
        assert_eq!(archive_kind(Path::new("A.TAR.GZ")), Some(ArchiveKind::TarGz));
        assert_eq!(archive_kind(Path::new("b.zip")), Some(ArchiveKind::Zip));
        assert_eq!(archive_stem("photos.tar.gz"), "photos");
        assert_eq!(archive_stem("bundle.zip"), "bundle");
        assert!(is_browseable_zip(Path::new("x.ZIP")));
        assert!(!is_browseable_zip(Path::new("x.7z")));
    }

    #[test]
    fn zip64_eocd_and_entry_extra_parse() {
        let mut z = Vec::new();
        let name = b"hello.txt";
        put32(&mut z, 0x0403_4b50);
        put16(&mut z, 45);
        put16(&mut z, 0x0800);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put16(&mut z, 0x0021);
        put32(&mut z, 0);
        put32(&mut z, 0);
        put32(&mut z, 0);
        put16(&mut z, name.len() as u16);
        put16(&mut z, 0);
        z.extend_from_slice(name);
        let cd_offset = z.len() as u64;
        let cd_start = z.len();
        put32(&mut z, SIG_CENTRAL);
        put16(&mut z, 45);
        put16(&mut z, 45);
        put16(&mut z, 0x0800);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put16(&mut z, 0x0021);
        put32(&mut z, 0);
        put32(&mut z, SENTINEL_U32);
        put32(&mut z, SENTINEL_U32);
        put16(&mut z, name.len() as u16);
        put16(&mut z, 28);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put32(&mut z, 0);
        put32(&mut z, SENTINEL_U32);
        z.extend_from_slice(name);
        put16(&mut z, 1);
        put16(&mut z, 24);
        put64(&mut z, 0);
        put64(&mut z, 0);
        put64(&mut z, 0);
        put32(&mut z, 0);
        let cd_size = (z.len() - cd_start) as u64;
        let z64_pos = z.len() as u64;
        put32(&mut z, SIG_ZIP64_EOCD);
        put64(&mut z, 44);
        put16(&mut z, 45);
        put16(&mut z, 45);
        put32(&mut z, 0);
        put32(&mut z, 0);
        put64(&mut z, 1);
        put64(&mut z, 1);
        put64(&mut z, cd_size);
        put64(&mut z, cd_offset);
        put32(&mut z, SIG_ZIP64_LOCATOR);
        put32(&mut z, 0);
        put64(&mut z, z64_pos);
        put32(&mut z, 1);
        put32(&mut z, SIG_EOCD);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put16(&mut z, 0xFFFF);
        put16(&mut z, 0xFFFF);
        put32(&mut z, SENTINEL_U32);
        put32(&mut z, SENTINEL_U32);
        put16(&mut z, 0);
        let len = z.len() as u64;
        let listing = read_zip_listing(&mut Cursor::new(z), len).unwrap();
        assert_eq!(listing.entries.len(), 1);
        let e = &listing.entries[0];
        assert_eq!(e.name, "hello.txt");
        assert_eq!(e.size, 0);
        assert_eq!(e.compressed, 0);
        assert_eq!(e.modified, Some(315_532_800));
        assert!(!e.is_dir);
    }

    #[test]
    fn unix_permission_bits_do_not_mark_regular_file_as_directory() {
        let mut z = Vec::new();
        let name = b"regular.txt";
        put32(&mut z, 0x0403_4b50);
        put16(&mut z, 20);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put16(&mut z, 0x0021);
        put32(&mut z, 0);
        put32(&mut z, 0);
        put32(&mut z, 0);
        put16(&mut z, name.len() as u16);
        put16(&mut z, 0);
        z.extend_from_slice(name);
        let cd_offset = z.len() as u64;
        put32(&mut z, SIG_CENTRAL);
        put16(&mut z, 20);
        put16(&mut z, 20);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put16(&mut z, 0x0021);
        put32(&mut z, 0);
        put32(&mut z, 0);
        put32(&mut z, 0);
        put16(&mut z, name.len() as u16);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put32(&mut z, 0x01B0_0000);
        put32(&mut z, 0);
        z.extend_from_slice(name);
        let cd_size = (z.len() as u64) - cd_offset;
        put32(&mut z, SIG_EOCD);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put16(&mut z, 1);
        put16(&mut z, 1);
        put32(&mut z, cd_size as u32);
        put32(&mut z, cd_offset as u32);
        put16(&mut z, 0);
        let len = z.len() as u64;
        let listing = read_zip_listing(&mut Cursor::new(z), len).unwrap();
        assert!(!listing.entries[0].is_dir, "Unix 0660 permissions in high word must not imply directory");
    }

    #[test]
    fn truncated_and_multi_disk_archives_fail_closed() {
        let mut z = Vec::new();
        put32(&mut z, SIG_EOCD);
        put16(&mut z, 1);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put16(&mut z, 0);
        put32(&mut z, 0);
        put32(&mut z, 0);
        put16(&mut z, 0);
        assert!(read_zip_listing(&mut Cursor::new(z), 22).is_err());
        assert_eq!(read_zip_listing(&mut Cursor::new(Vec::<u8>::new()), 0), Err(ZipError::NotZip));
    }
}
