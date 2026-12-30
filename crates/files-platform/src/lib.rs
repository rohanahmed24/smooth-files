//! Smooth Files platform layer: folder listing/watching, STA file operations, clipboard, small Win32 helpers.
//!
//! Extracted from Smooth's Files feature. GPL-3.0-only; see NOTICE.md.
#![allow(dead_code)]

pub mod archive;
pub mod clipboard;
pub mod fastcopy;
pub mod fileops;
pub mod folder;
pub mod image;
pub mod quicklook;
pub mod search;
pub mod startup;
pub mod stats;
pub mod util;

use std::sync::Arc;

/// How a worker thread reports back.
pub type Post<T> = Arc<dyn Fn(T) + Send + Sync>;

pub use windows::core::{Error, Result};

pub mod dnd;
pub mod undo;

pub mod shell_menu;
