//! Smooth Files pure core: no Windows calls.
//!
//! Extracted from Smooth's Files feature. GPL-3.0-only; see NOTICE.md.
#![allow(dead_code)]

pub mod archive;
pub mod bookmarks;
pub mod config;
pub mod date;
pub mod files;
pub mod i18n;
pub mod quicklook;
pub mod workspace;

pub use smooth_shapes::{color, geom, rect, Rect};
