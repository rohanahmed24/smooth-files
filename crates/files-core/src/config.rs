//! Persistent local configuration for Smooth Files.
//!
//! Pure, zero-dependency TOML serialization and parsing so the standalone binary stays small
//! and deterministic. Unknown keys are ignored and invalid values fall back to safe defaults.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemePreference {
    #[default]
    System,
    Dark,
    Light,
}

impl ThemePreference {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn from_str_lossy(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" => Some(Self::System),
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Glass {
    #[default]
    Live,
    Wallpaper,
    Solid,
}

impl Glass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Wallpaper => "wallpaper",
            Self::Solid => "solid",
        }
    }

    pub fn from_str_lossy(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "live" | "on" | "true" => Some(Self::Live),
            "wallpaper" => Some(Self::Wallpaper),
            "solid" | "off" | "false" => Some(Self::Solid),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum StartupMode {
    #[default]
    RestoreSession,
    Home,
    Custom(PathBuf),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TransferVerify {
    #[default]
    Off,
    Quick,
}

impl TransferVerify {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Quick => "quick",
        }
    }

    pub fn from_str_lossy(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "false" => Some(Self::Off),
            "quick" | "on" | "true" => Some(Self::Quick),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TransferConcurrency {
    #[default]
    Auto,
    Low,
    Balanced,
    High,
}

impl TransferConcurrency {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Low => "low",
            Self::Balanced => "balanced",
            Self::High => "high",
        }
    }

    pub fn from_str_lossy(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "low" => Some(Self::Low),
            "balanced" => Some(Self::Balanced),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    /// Worker thread override passed to `fastcopy::TransferOptions::threads`.
    pub fn threads(self) -> Option<usize> {
        match self {
            Self::Auto => None,
            Self::Low => Some(2),
            Self::Balanced => Some(4),
            Self::High => Some(8),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppConfig {
    pub theme: ThemePreference,
    pub glass: Glass,
    pub startup: StartupMode,
    pub show_hidden: bool,
    pub transfer_verify: TransferVerify,
    pub transfer_concurrency: TransferConcurrency,
    pub win_e_background: bool,
}

impl AppConfig {
    /// Serialize to a clean, human-editable TOML file with section comments.
    pub fn to_toml(&self) -> String {
        let mut out = String::with_capacity(512);
        out.push_str("# Smooth Files configuration\n\n");

        out.push_str("[appearance]\n");
        out.push_str("# theme: \"system\" | \"dark\" | \"light\"\n");
        out.push_str("theme = \"");
        out.push_str(self.theme.as_str());
        out.push_str("\"\n");
        out.push_str("# glass: \"live\" | \"wallpaper\" | \"solid\"\n");
        out.push_str("glass = \"");
        out.push_str(self.glass.as_str());
        out.push_str("\"\n\n");

        out.push_str("[browsing]\n");
        out.push_str("# startup: \"restore_session\" | \"home\" | \"custom\"\n");
        match &self.startup {
            StartupMode::RestoreSession => {
                out.push_str("startup = \"restore_session\"\n");
            }
            StartupMode::Home => {
                out.push_str("startup = \"home\"\n");
            }
            StartupMode::Custom(path) => {
                out.push_str("startup = \"custom\"\n");
                out.push_str("startup_path = \"");
                out.push_str(&escape_toml_string(&path.to_string_lossy()));
                out.push_str("\"\n");
            }
        }
        out.push_str("show_hidden = ");
        out.push_str(if self.show_hidden { "true" } else { "false" });
        out.push_str("\n\n");

        out.push_str("[transfers]\n");
        out.push_str("# verify: \"off\" | \"quick\"\n");
        out.push_str("verify = \"");
        out.push_str(self.transfer_verify.as_str());
        out.push_str("\"\n");
        out.push_str("# concurrency: \"auto\" | \"low\" | \"balanced\" | \"high\"\n");
        out.push_str("concurrency = \"");
        out.push_str(self.transfer_concurrency.as_str());
        out.push_str("\"\n\n");

        out.push_str("[behavior]\n");
        out.push_str("win_e_background = ");
        out.push_str(if self.win_e_background { "true" } else { "false" });
        out.push('\n');
        out
    }

    /// Parse TOML configuration. Unknown sections/keys are ignored and invalid values
    /// fall back to their safe defaults without failing the rest of the file.
    pub fn from_toml(text: &str) -> Self {
        let mut cfg = Self::default();
        let mut section = String::new();
        let mut startup_kind: Option<String> = None;
        let mut startup_path: Option<String> = None;

        let clean = text.strip_prefix('\u{feff}').unwrap_or(text);
        for raw_line in clean.lines() {
            let line = strip_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].trim().to_ascii_lowercase();
                continue;
            }
            let Some((raw_key, raw_val)) = line.split_once('=') else {
                continue;
            };
            let key = raw_key.trim().to_ascii_lowercase();
            let val = raw_val.trim();
            if key.is_empty() || val.is_empty() {
                continue;
            }

            match (section.as_str(), key.as_str()) {
                ("" | "appearance", "theme") => {
                    if let Some(s) = parse_string(val) {
                        if let Some(v) = ThemePreference::from_str_lossy(&s) {
                            cfg.theme = v;
                        }
                    }
                }
                ("" | "appearance", "glass") => {
                    if let Some(s) = parse_string(val) {
                        if let Some(v) = Glass::from_str_lossy(&s) {
                            cfg.glass = v;
                        }
                    } else if let Some(b) = parse_bool(val) {
                        cfg.glass = if b { Glass::Live } else { Glass::Solid };
                    }
                }
                ("" | "browsing", "startup") => {
                    if let Some(s) = parse_string(val) {
                        startup_kind = Some(s.trim().to_ascii_lowercase());
                    }
                }
                ("" | "browsing", "startup_path") => {
                    if let Some(s) = parse_string(val) {
                        if !s.trim().is_empty() {
                            startup_path = Some(s);
                        }
                    }
                }
                ("" | "browsing", "show_hidden") => {
                    if let Some(b) = parse_bool(val) {
                        cfg.show_hidden = b;
                    }
                }
                ("" | "transfers", "verify") | ("" | "transfers", "transfer_verify") => {
                    if let Some(s) = parse_string(val) {
                        if let Some(v) = TransferVerify::from_str_lossy(&s) {
                            cfg.transfer_verify = v;
                        }
                    }
                }
                ("" | "transfers", "concurrency") | ("" | "transfers", "transfer_concurrency") => {
                    if let Some(s) = parse_string(val) {
                        if let Some(v) = TransferConcurrency::from_str_lossy(&s) {
                            cfg.transfer_concurrency = v;
                        }
                    }
                }
                ("" | "behavior", "win_e_background") => {
                    if let Some(b) = parse_bool(val) {
                        cfg.win_e_background = b;
                    }
                }
                _ => {}
            }
        }

        if let Some(kind) = startup_kind {
            cfg.startup = match kind.as_str() {
                "restore_session" | "restore" | "session" => StartupMode::RestoreSession,
                "home" => StartupMode::Home,
                "custom" => match startup_path {
                    Some(p) if !p.trim().is_empty() => StartupMode::Custom(PathBuf::from(p)),
                    _ => StartupMode::RestoreSession,
                },
                _ => StartupMode::RestoreSession,
            };
        }

        cfg
    }
}

fn escape_toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

/// Remove `#` comments outside double-quoted or single-quoted strings.
fn strip_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn parse_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next()? {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    _ => return None,
                }
            } else {
                out.push(ch);
            }
        }
        return Some(out);
    }
    if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        return Some(trimmed[1..trimmed.len() - 1].to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_round_trip_cleanly() {
        let cfg = AppConfig::default();
        let toml = cfg.to_toml();
        assert!(toml.contains("[appearance]"));
        assert!(toml.contains("[browsing]"));
        assert!(toml.contains("[transfers]"));
        assert!(toml.contains("[behavior]"));
        assert_eq!(AppConfig::from_toml(&toml), cfg);
    }

    #[test]
    fn custom_values_and_unicode_windows_paths_round_trip() {
        let cfg = AppConfig {
            theme: ThemePreference::Light,
            glass: Glass::Solid,
            startup: StartupMode::Custom(PathBuf::from(r#"C:\Users\Ada\প্রকল্প "v1"\dir#2"#)),
            show_hidden: true,
            transfer_verify: TransferVerify::Quick,
            transfer_concurrency: TransferConcurrency::High,
            win_e_background: true,
        };
        let toml = cfg.to_toml();
        assert_eq!(AppConfig::from_toml(&toml), cfg);
    }

    #[test]
    fn unknown_keys_comments_bom_and_crlf_are_handled_gracefully() {
        let raw = "\u{feff}# leading comment\r\n\
            [unknown_section]\r\n\
            mystery = 123\r\n\
            [appearance]\r\n\
            theme = \"dark\" # inline comment\r\n\
            glass = \"wallpaper\"\r\n\
            extra_flag = true\r\n\
            [browsing]\r\n\
            startup = 'custom'\r\n\
            startup_path = 'C:\\Work\\Folder #1'\r\n\
            show_hidden = true\r\n\
            [transfers]\r\n\
            verify = \"quick\"\r\n\
            concurrency = \"low\"\r\n\
            [behavior]\r\n\
            win_e_background = true\r\n";
        let cfg = AppConfig::from_toml(raw);
        assert_eq!(cfg.theme, ThemePreference::Dark);
        assert_eq!(cfg.glass, Glass::Wallpaper);
        assert_eq!(cfg.startup, StartupMode::Custom(PathBuf::from(r"C:\Work\Folder #1")));
        assert!(cfg.show_hidden);
        assert_eq!(cfg.transfer_verify, TransferVerify::Quick);
        assert_eq!(cfg.transfer_concurrency, TransferConcurrency::Low);
        assert!(cfg.win_e_background);
    }

    #[test]
    fn invalid_values_fall_back_to_safe_defaults() {
        let raw = r#"
[appearance]
theme = "neon"
glass = "crystal"

[browsing]
startup = "custom"
startup_path = "   "
show_hidden = "maybe"

[transfers]
verify = "sha512"
concurrency = "ludicrous"

[behavior]
win_e_background = 42
"#;
        let cfg = AppConfig::from_toml(raw);
        assert_eq!(cfg, AppConfig::default());
    }

    #[test]
    fn valid_siblings_survive_invalid_neighbor_and_malformed_lines() {
        let raw = r#"
not even a key value line
[appearance]
theme = "invalid"
glass = "solid"
[browsing]
startup = "home"
show_hidden = true
[transfers]
verify = "quick"
concurrency = "balanced"
"#;
        let cfg = AppConfig::from_toml(raw);
        assert_eq!(cfg.theme, ThemePreference::System);
        assert_eq!(cfg.glass, Glass::Solid);
        assert_eq!(cfg.startup, StartupMode::Home);
        assert!(cfg.show_hidden);
        assert_eq!(cfg.transfer_verify, TransferVerify::Quick);
        assert_eq!(cfg.transfer_concurrency, TransferConcurrency::Balanced);
        assert!(!cfg.win_e_background);
    }

    #[test]
    fn concurrency_maps_to_expected_thread_counts() {
        assert_eq!(TransferConcurrency::Auto.threads(), None);
        assert_eq!(TransferConcurrency::Low.threads(), Some(2));
        assert_eq!(TransferConcurrency::Balanced.threads(), Some(4));
        assert_eq!(TransferConcurrency::High.threads(), Some(8));
    }
}
