//! Minimal look configuration used by the standalone Files window.
//!
//! Upstream `smooth-core::config` carries the complete shell settings. Smooth Files needs only the
//! live-glass switch today, so the unrelated settings tree is deliberately not imported.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Glass {
    #[default]
    Live,
    Wallpaper,
    Solid,
}
