//! Pure rules shared by inline editing, shell file operations and clipboard codecs.

use std::fmt;

/// Why a file or folder name cannot be used in Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameError {
    Empty,
    TrailingSpaceOrDot,
    ForbiddenChar,
    ControlChar,
    ReservedDevice,
    ReservedDotName,
    TooLong,
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NameError::Empty => "A name is required",
            NameError::TrailingSpaceOrDot => "A name cannot end with a space or dot",
            NameError::ForbiddenChar => "A name cannot contain \\ / : * ? \" < > |",
            NameError::ControlChar => "A name cannot contain control characters",
            NameError::ReservedDevice => "That name is reserved by Windows",
            NameError::ReservedDotName => "A folder cannot be named . or ..",
            NameError::TooLong => "That name is too long",
        })
    }
}

/// Validate one filename component according to Windows rules. Extensions are checked too:
/// `con.txt` is just as reserved as `con`.
pub fn validate_name(name: &str) -> Result<(), NameError> {
    if name.is_empty() {
        return Err(NameError::Empty);
    }
    if name == "." || name == ".." {
        return Err(NameError::ReservedDotName);
    }
    if name.chars().any(|c| (c as u32) < 0x20 || c == '\x7f') {
        return Err(NameError::ControlChar);
    }
    if name.chars().any(|c| matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')) {
        return Err(NameError::ForbiddenChar);
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return Err(NameError::TrailingSpaceOrDot);
    }
    if name.encode_utf16().count() > 255 {
        return Err(NameError::TooLong);
    }
    let upper = name.split('.').next().unwrap_or("").trim_matches(' ').to_ascii_uppercase();
    let numbered = |s: &str, prefix: &str| s.strip_prefix(prefix).is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"));
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered(&upper, "COM") || numbered(&upper, "LPT") {
        return Err(NameError::ReservedDevice);
    }
    Ok(())
}

/// Select the stem (without the final extension) in character indices. Folders, dotfiles and
/// extensionless names select everything; `archive.tar.gz` selects `archive.tar`.
pub fn rename_selection(name: &str, folder: bool) -> (usize, usize) {
    let len = name.chars().count();
    if folder {
        return (0, len);
    }
    let Some(dot) = name.rfind('.') else { return (0, len) };
    if dot == 0 || dot + 1 == name.len() {
        return (0, len);
    }
    (0, name[..dot].chars().count())
}

/// Append ` (n)` before the extension. `attempt` is 1 for the base name, 2 for `(2)`.
pub fn collision_name(name: &str, folder: bool, attempt: usize) -> String {
    if attempt <= 1 {
        return name.to_string();
    }
    let suffix = format!(" ({attempt})");
    let dot = if folder { None } else { name.rfind('.').filter(|&d| d > 0 && d + 1 < name.len()) };
    match dot {
        Some(d) => format!("{}{}{}", &name[..d], suffix, &name[d..]),
        None => format!("{name}{suffix}"),
    }
}

/// Preferred DropEffect encoding; unknown values deliberately decode as Copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropEffect {
    Copy,
    Move,
}

pub fn encode_drop_effect(effect: DropEffect) -> [u8; 4] {
    let value: u32 = match effect {
        DropEffect::Copy => 1,
        DropEffect::Move => 2,
    };
    value.to_le_bytes()
}

pub fn decode_drop_effect(bytes: &[u8]) -> DropEffect {
    match bytes.get(..4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes) {
        Some(2) => DropEffect::Move,
        _ => DropEffect::Copy,
    }
}

/// Build a wide CF_HDROP payload. Paths are UTF-16 code units without interior NUL.
pub fn encode_hdrop(paths: &[Vec<u16>]) -> Option<Vec<u8>> {
    if paths.is_empty() || paths.iter().any(|p| p.is_empty() || p.contains(&0)) {
        return None;
    }
    let mut units = Vec::new();
    for p in paths {
        units.extend_from_slice(p);
        units.push(0);
    }
    units.push(0);
    let mut out = Vec::with_capacity(20 + units.len() * 2);
    out.extend_from_slice(&20u32.to_le_bytes()); // pFiles: header size
    out.extend_from_slice(&[0u8; 8]); // pt
    out.extend_from_slice(&0u32.to_le_bytes()); // fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for u in units {
        out.extend_from_slice(&u.to_le_bytes());
    }
    Some(out)
}

/// Decode a wide CF_HDROP payload. ANSI (`fWide == 0`) is rejected explicitly.
pub fn decode_hdrop(bytes: &[u8]) -> Option<Vec<Vec<u16>>> {
    if bytes.len() < 20 {
        return None;
    }
    let field = |at: usize| -> Option<u32> { Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?)) };
    let start = field(0)? as usize;
    if start < 20 || !start.is_multiple_of(2) || start >= bytes.len() || field(16)? != 1 {
        return None;
    }
    let body = &bytes[start..];
    if !body.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = body.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
    let mut paths = Vec::new();
    let mut current = Vec::new();
    let mut terminated = false;
    for u in units {
        if u == 0 {
            if current.is_empty() {
                terminated = true;
                break;
            }
            paths.push(std::mem::take(&mut current));
        } else {
            current.push(u);
        }
    }
    (terminated && !paths.is_empty()).then_some(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_validation_covers_windows_rules_and_case_insensitive_devices() {
        for ok in ["report.txt", "COM10", "console.txt", "বাংলা.txt", "a b", "LPT1x"] {
            assert_eq!(validate_name(ok), Ok(()), "{ok}");
        }
        assert_eq!(validate_name(""), Err(NameError::Empty));
        assert_eq!(validate_name("a/b"), Err(NameError::ForbiddenChar));
        assert_eq!(validate_name("a\\b"), Err(NameError::ForbiddenChar));
        for c in [':', '*', '?', '"', '<', '>', '|'] {
            assert_eq!(validate_name(&format!("a{c}b")), Err(NameError::ForbiddenChar));
        }
        assert_eq!(validate_name("bad\x01"), Err(NameError::ControlChar));
        assert_eq!(validate_name("trail "), Err(NameError::TrailingSpaceOrDot));
        assert_eq!(validate_name("trail."), Err(NameError::TrailingSpaceOrDot));
        assert_eq!(validate_name("con.txt"), Err(NameError::ReservedDevice));
        assert_eq!(validate_name("  LPT1 .log"), Err(NameError::ReservedDevice));
        assert_eq!(validate_name("COM9"), Err(NameError::ReservedDevice));
        assert_eq!(validate_name("con"), Err(NameError::ReservedDevice));
        assert_eq!(validate_name("COM0"), Ok(()));
        assert_eq!(validate_name("aux.tar.gz"), Err(NameError::ReservedDevice));
        assert_eq!(validate_name(&"a".repeat(256)), Err(NameError::TooLong));
        assert_eq!(validate_name(".."), Err(NameError::ReservedDotName));
    }

    #[test]
    fn rename_selection_uses_stem_rules_in_chars() {
        assert_eq!(rename_selection("report.txt", false), (0, 6));
        assert_eq!(rename_selection("archive.tar.gz", false), (0, 11));
        assert_eq!(rename_selection(".gitignore", false), (0, 10));
        assert_eq!(rename_selection("README", false), (0, 6));
        assert_eq!(rename_selection("নাম.txt", false), (0, 3));
        assert_eq!(rename_selection("my.folder", true), (0, 9));
        assert_eq!(rename_selection("plain", false), (0, 5));
        assert_eq!(rename_selection("x.", false), (0, 2));
        assert_eq!(rename_selection(".env.local", false), (0, 4));
    }

    #[test]
    fn collision_names_preserve_extension_and_folders() {
        assert_eq!(collision_name("report.txt", false, 1), "report.txt");
        assert_eq!(collision_name("report.txt", false, 2), "report (2).txt");
        assert_eq!(collision_name("archive.tar.gz", false, 3), "archive.tar (3).gz");
        assert_eq!(collision_name("README", false, 2), "README (2)");
        assert_eq!(collision_name(".gitignore", false, 2), ".gitignore (2)");
        assert_eq!(collision_name("docs.v2", true, 2), "docs.v2 (2)");
    }

    #[test]
    fn hdrop_round_trip_preserves_unicode_spaces_unc_and_padding() {
        let paths: Vec<Vec<u16>> = ["C:\\Users\\Ada\\hello world.txt", "\\\\server\\share\\বাংলা.txt"].iter().map(|s| s.encode_utf16().collect()).collect();
        let bytes = encode_hdrop(&paths).unwrap();
        assert_eq!(&bytes[0..4], &20u32.to_le_bytes());
        assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 1);
        let mut padded = bytes.clone();
        padded.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(decode_hdrop(&padded), Some(paths));
    }

    #[test]
    fn hdrop_rejects_malformed_empty_ansi_and_unterminated() {
        assert_eq!(encode_hdrop(&[]), None);
        assert_eq!(encode_hdrop(&[vec![]]), None);
        assert_eq!(encode_hdrop(&[vec![65, 0, 66]]), None);
        assert_eq!(decode_hdrop(&[0u8; 19]), None);
        let mut ansi = encode_hdrop(&[vec![65, 66]]).unwrap();
        ansi[16..20].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(decode_hdrop(&ansi), None);
        let wide = encode_hdrop(&[vec![65, 66]]).unwrap();
        assert_eq!(decode_hdrop(&wide[..wide.len() - 2]), None);
        let empty = encode_hdrop(&[vec![65]]).unwrap();
        let mut no_path = empty[..20].to_vec();
        no_path.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(decode_hdrop(&no_path), None);
        let mut bad_start = wide.clone();
        bad_start[0..4].copy_from_slice(&19u32.to_le_bytes());
        assert_eq!(decode_hdrop(&bad_start), None);
    }

    #[test]
    fn drop_effect_is_strict_and_defaults_to_copy() {
        assert_eq!(decode_drop_effect(&encode_drop_effect(DropEffect::Copy)), DropEffect::Copy);
        assert_eq!(decode_drop_effect(&encode_drop_effect(DropEffect::Move)), DropEffect::Move);
        assert_eq!(decode_drop_effect(&[]), DropEffect::Copy);
        assert_eq!(decode_drop_effect(&[2, 0, 1, 0]), DropEffect::Copy);
    }
}
