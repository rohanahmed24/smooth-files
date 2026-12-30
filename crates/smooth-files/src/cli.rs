//! Pure CLI and folder-URI parsing. No filesystem or network probes happen here.

use crate::context_menu::MenuKind;
use crate::files_view::WorkspacePreview;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Dark,
    Light,
    Hc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RenderArgs {
    pub out: PathBuf,
    pub theme: Theme,
    pub lang: String,
    pub scale: f32,
    pub glass: bool,
    pub narrow: bool,
    pub menu: Option<MenuKind>,
    pub preview: Option<WorkspacePreview>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cli {
    Help,
    Version,
    Open(Option<PathBuf>),
    Background(Option<PathBuf>),
    Quit,
    Render(RenderArgs),
}

pub fn usage() -> &'static str {
    "Smooth Files — standalone companion file explorer for Smooth\n\n\
     USAGE:\n  smooth-files.exe [folder]\n  smooth-files.exe --background [folder]\n  smooth-files.exe --quit\n  smooth-files.exe --render <out.png> [--theme dark|light|hc] [--lang en|de|ru|bn] [--scale 1.5] [--glass] [--narrow] [--menu item|canvas] [--preview tabs|split|palette|bookmarks|settings|search|quicklook-image|quicklook-text|quicklook-folder|transfer-card|conflict-sheet|grid]\n\n\
     With no folder, Home opens. A folder may be an absolute native path, a UNC path, or a file:/// URI.\n\
     Exit codes: 0 ok, 1 runtime error, 2 invalid arguments."
}

fn decode_percent(s: &str) -> Result<String, String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if i + 2 >= b.len() {
                return Err("Malformed percent escape in file URI".into());
            }
            let h = (b[i + 1] as char).to_digit(16).ok_or_else(|| "Malformed percent escape in file URI".to_string())?;
            let l = (b[i + 2] as char).to_digit(16).ok_or_else(|| "Malformed percent escape in file URI".to_string())?;
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).map_err(|_| "file URI is not valid UTF-8".to_string())?;
    if decoded.contains('\0') {
        return Err("file URI contains a NUL character".into());
    }
    Ok(decoded)
}

fn parse_file_uri(uri: &str) -> Result<PathBuf, String> {
    if !uri.as_bytes().get(..5).is_some_and(|b| b.eq_ignore_ascii_case(b"file:")) {
        return Err("Not a file URI".into());
    }
    let rest = &uri[5..];
    if rest.contains('?') || rest.contains('#') {
        return Err("file URIs with a query or fragment are not supported".into());
    }
    if !rest.starts_with("//") {
        return Err("file URI must begin with file://".into());
    }
    let after = &rest[2..];
    if let Some(path) = after.strip_prefix('/') {
        // file:///C:/... (empty authority) or file:///home/... (local absolute path).
        let decoded = decode_percent(path)?;
        if decoded.is_empty() {
            return Err("file URI has no path".into());
        }
        let mut p = decoded.replace('/', "\\");
        if p.as_bytes().get(1) == Some(&b':') {
            // C:\... is already absolute; a bare `file:///C:` becomes the drive root, not `C:`.
            if p.len() == 2 {
                p.push('\\');
            }
        } else if p.len() >= 3 && p.as_bytes()[0] == b'\\' && p.as_bytes()[1].is_ascii_alphabetic() && p.as_bytes()[2] == b':' {
            p.remove(0);
        } else if !p.starts_with('\\') {
            p.insert(0, '\\');
        }
        return Ok(PathBuf::from(p));
    }
    // file://server/share/path
    let split = after.find('/').ok_or_else(|| "UNC file URI has no share path".to_string())?;
    let auth = &after[..split];
    let path = &after[split..];
    if auth.is_empty() || auth.contains('\\') {
        return Err("Invalid file URI server".into());
    }
    let auth = decode_percent(auth)?;
    let path = decode_percent(path)?;
    if auth.eq_ignore_ascii_case("localhost") {
        let p = path.trim_start_matches('/').replace('/', "\\");
        if p.len() >= 2 && p.as_bytes()[1] == b':' {
            if p.len() == 2 {
                return Ok(PathBuf::from(format!("{p}\\")));
            }
            return Ok(PathBuf::from(p));
        }
        return Err("file://localhost must contain a drive path".into());
    }
    let mut out = format!("\\\\{auth}");
    if !path.is_empty() && path != "/" {
        out.push_str(&path.replace('/', "\\"));
    }
    Ok(PathBuf::from(out))
}

fn looks_like_scheme(s: &str) -> bool {
    let Some(colon) = s.find(':') else { return false };
    if colon < 2 {
        return false; // single-letter drive
    }
    let Some(head) = s.get(..colon) else { return false };
    let mut chars = head.chars();
    let Some(first) = chars.next() else { return false };
    first.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Parse one folder argument. Native arguments stay `OsString`/UTF-16 exact; only URI authorities use
/// percent-decoding. Relative paths and unrelated schemes are rejected rather than silently opening Home.
pub fn parse_folder_arg(arg: &OsStr) -> Result<PathBuf, String> {
    if arg.is_empty() {
        return Err("Folder path is empty".into());
    }
    let s = arg.to_string_lossy();
    if s.as_bytes().get(..5).is_some_and(|b| b.eq_ignore_ascii_case(b"file:")) {
        return parse_file_uri(&s);
    }
    if looks_like_scheme(&s) && !(s.len() >= 3 && s.as_bytes()[1] == b':' && (s.as_bytes()[2] == b'\\' || s.as_bytes()[2] == b'/')) {
        return Err(format!("Unsupported URI scheme in folder argument: {s}"));
    }
    let p = PathBuf::from(arg);
    if !p.is_absolute() {
        return Err(format!("Folder path must be absolute: {}", p.display()));
    }
    Ok(p)
}

fn parse_lang(v: &str) -> Result<String, String> {
    if matches!(v, "en" | "de" | "ru" | "bn") {
        Ok(v.to_owned())
    } else {
        Err(format!("Unsupported render language: {v}"))
    }
}

fn parse_render(args: &[OsString]) -> Result<RenderArgs, String> {
    let mut out: Option<PathBuf> = None;
    let mut theme = Theme::Dark;
    let mut lang = "en".to_string();
    let mut scale = 1.0f32;
    let mut glass = false;
    let mut narrow = false;
    let mut menu: Option<MenuKind> = None;
    let mut preview: Option<WorkspacePreview> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].to_string_lossy();
        match a.as_ref() {
            "--theme" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--theme needs a value".to_string())?.to_string_lossy();
                theme = match v.as_ref() {
                    "dark" => Theme::Dark,
                    "light" => Theme::Light,
                    "hc" | "contrast" => Theme::Hc,
                    _ => return Err(format!("Unsupported theme: {v}")),
                };
            }
            "--lang" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--lang needs a value".to_string())?.to_string_lossy();
                lang = parse_lang(&v)?;
            }
            "--scale" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--scale needs a value".to_string())?.to_string_lossy();
                scale = v.parse::<f32>().map_err(|_| format!("Invalid scale: {v}"))?;
                if !scale.is_finite() || scale <= 0.0 {
                    return Err(format!("Scale must be finite and positive: {v}"));
                }
            }
            "--glass" => glass = true,
            "--narrow" => narrow = true,
            "--menu" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--menu needs a value".to_string())?.to_string_lossy();
                menu = Some(match v.as_ref() {
                    "item" => MenuKind::Item,
                    "canvas" => MenuKind::Canvas,
                    _ => return Err(format!("Unsupported menu preview: {v}")),
                });
            }
            "--preview" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--preview needs a value".to_string())?.to_string_lossy();
                preview = Some(match v.as_ref() {
                    "tabs" => WorkspacePreview::Tabs,
                    "split" => WorkspacePreview::Split,
                    "palette" => WorkspacePreview::Palette,
                    "bookmarks" => WorkspacePreview::Bookmarks,
                    "settings" => WorkspacePreview::Settings,
                    "search" => WorkspacePreview::Search,
                    "quicklook-image" => WorkspacePreview::QuickLookImage,
                    "quicklook-text" => WorkspacePreview::QuickLookText,
                    "quicklook-folder" => WorkspacePreview::QuickLookFolder,
                    "transfer-card" => WorkspacePreview::TransferCard,
                    "conflict-sheet" => WorkspacePreview::ConflictSheet,
                    "dnd-drop-highlight" => WorkspacePreview::DndDropHighlight,
                    "archive" => WorkspacePreview::Archive,
                    "grid" => WorkspacePreview::Grid,
                    _ => return Err(format!("Unsupported workspace preview: {v}")),
                });
            }
            "-h" | "--help" => return Err("HELP".into()),
            x if x.starts_with('-') => return Err(format!("Unknown render option: {x}")),
            _ => {
                if out.is_some() {
                    return Err("--render takes one output path".into());
                }
                out = Some(PathBuf::from(&args[i]));
            }
        }
        i += 1;
    }
    let out = out.ok_or_else(|| "--render needs an output path".to_string())?;
    Ok(RenderArgs { out, theme, lang, scale, glass, narrow, menu, preview })
}

/// Parse full argv (without the executable name).
pub fn parse<I: IntoIterator<Item = OsString>>(args: I) -> Result<Cli, String> {
    let args: Vec<OsString> = args.into_iter().collect();
    if args.is_empty() {
        return Ok(Cli::Open(None));
    }
    let first = args[0].to_string_lossy();
    match first.as_ref() {
        "-h" | "--help" | "/?" => Ok(Cli::Help),
        "--version" | "-V" => Ok(Cli::Version),
        "--quit" => {
            if args.len() != 1 {
                return Err("--quit takes no arguments".into());
            }
            Ok(Cli::Quit)
        }
        "--background" => {
            if args.len() > 2 {
                return Err("--background takes at most one folder".into());
            }
            let folder = match args.get(1) {
                Some(arg) => Some(parse_folder_arg(arg)?),
                None => None,
            };
            Ok(Cli::Background(folder))
        }
        "--render" => parse_render(&args[1..]).map(Cli::Render),
        x if x.starts_with('-') => Err(format!("Unknown option: {x}")),
        _ => {
            if args.len() != 1 {
                return Err("Only one folder argument is accepted".into());
            }
            parse_folder_arg(&args[0]).map(|p| Cli::Open(Some(p)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &str) -> OsString {
        OsString::from(v)
    }

    #[test]
    fn no_args_opens_home() {
        assert_eq!(parse(Vec::<OsString>::new()).unwrap(), Cli::Open(None));
    }

    #[test]
    fn native_paths_spaces_bengali_and_trailing_slash() {
        for p in [r"D:\Projects\My Folder", r"C:\Users\রহন\Documents", r"\\server\share\বাংলা\", r"C:\"] {
            assert_eq!(parse([os(p)]).unwrap(), Cli::Open(Some(PathBuf::from(p))));
        }
    }

    #[test]
    fn file_uris_decode_local_and_unc() {
        assert_eq!(parse_folder_arg(OsStr::new("file:///C:/My%20Folder/%E0%A6%AC%E0%A6%BE%E0%A6%82%E0%A6%B2%E0%A6%BE")).unwrap(), PathBuf::from(r"C:\My Folder\বাংলা"));
        assert_eq!(parse_folder_arg(OsStr::new("FILE://server/share/a%20b")).unwrap(), PathBuf::from(r"\\server\share\a b"));
        assert!(parse_folder_arg(OsStr::new("file:///C:/bad%2")).is_err());
        assert!(parse_folder_arg(OsStr::new("file:///C:/bad%ZZ")).is_err());
        assert!(parse_folder_arg(OsStr::new("file:///C:/nul%00x")).is_err());
        assert!(parse_folder_arg(OsStr::new("file://")).is_err());
        assert_eq!(parse_folder_arg(OsStr::new("file:///C:")).unwrap(), PathBuf::from(r"C:\"));
        assert_eq!(parse_folder_arg(OsStr::new("file://localhost/C:/A%20B")).unwrap(), PathBuf::from(r"C:\A B"));
    }

    #[test]
    fn unicode_relative_argument_is_rejected_without_panicking() {
        assert!(parse([os("বাংলা")]).is_err());
        assert!(parse([os("fi")]).is_err());
    }

    #[test]
    fn relative_and_other_schemes_fail() {
        assert!(parse([os("relative\\folder")]).is_err());
        assert!(parse([os("https://example.com/x")]).is_err());
        assert!(parse([os("C:\\a"), os("C:\\b")]).is_err());
        assert!(parse_folder_arg(OsStr::new("")).is_err());
    }

    #[test]
    fn render_options_validate() {
        let c = parse(["--render", "out.png", "--theme", "light", "--lang", "bn", "--scale", "1.5", "--glass", "--narrow", "--menu", "item", "--preview", "palette"].map(os)).unwrap();
        assert_eq!(
            c,
            Cli::Render(RenderArgs {
                out: "out.png".into(),
                theme: Theme::Light,
                lang: "bn".into(),
                scale: 1.5,
                glass: true,
                narrow: true,
                menu: Some(MenuKind::Item),
                preview: Some(WorkspacePreview::Palette),
            })
        );
        let p = parse(["--render", "out.png", "--preview", "split"].map(os)).unwrap();
        assert_eq!(
            p,
            Cli::Render(RenderArgs { out: "out.png".into(), theme: Theme::Dark, lang: "en".into(), scale: 1.0, glass: false, narrow: false, menu: None, preview: Some(WorkspacePreview::Split) })
        );
        let bm = parse(["--render", "out.png", "--preview", "bookmarks", "--scale", "1.5", "--glass"].map(os)).unwrap();
        assert_eq!(
            bm,
            Cli::Render(RenderArgs { out: "out.png".into(), theme: Theme::Dark, lang: "en".into(), scale: 1.5, glass: true, narrow: false, menu: None, preview: Some(WorkspacePreview::Bookmarks) })
        );
        let st = parse(["--render", "out.png", "--preview", "settings", "--theme", "hc", "--lang", "bn", "--scale", "1.5"].map(os)).unwrap();
        assert_eq!(
            st,
            Cli::Render(RenderArgs { out: "out.png".into(), theme: Theme::Hc, lang: "bn".into(), scale: 1.5, glass: false, narrow: false, menu: None, preview: Some(WorkspacePreview::Settings) })
        );
        let sr = parse(["--render", "out.png", "--preview", "search", "--scale", "1.5", "--glass"].map(os)).unwrap();
        assert_eq!(
            sr,
            Cli::Render(RenderArgs { out: "out.png".into(), theme: Theme::Dark, lang: "en".into(), scale: 1.5, glass: true, narrow: false, menu: None, preview: Some(WorkspacePreview::Search) })
        );
        assert!(parse(["--render", "out.png", "--scale", "0"].map(os)).is_err());
        assert!(parse(["--render", "out.png", "--preview", "other"].map(os)).is_err());
        assert!(parse(["--render", "out.png", "--scale", "NaN"].map(os)).is_err());
        assert!(parse(["--render", "out.png", "--lang", "xx"].map(os)).is_err());
        assert!(parse(["--render", "--theme", "dark"].map(os)).is_err());
        assert!(parse(["--render", "out.png", "--menu", "other"].map(os)).is_err());
    }

    #[test]
    fn background_and_quit_parse() {
        assert_eq!(parse(["--background"].map(os)).unwrap(), Cli::Background(None));
        assert_eq!(parse(["--background", r"C:\Temp\Fixture"].map(os)).unwrap(), Cli::Background(Some(PathBuf::from(r"C:\Temp\Fixture"))));
        assert_eq!(parse(["--quit"].map(os)).unwrap(), Cli::Quit);
        assert!(parse(["--background", r"C:\a", r"C:\b"].map(os)).is_err());
        assert!(parse(["--quit", "now"].map(os)).is_err());
    }
}
