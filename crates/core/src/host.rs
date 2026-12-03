//! The small shell-integration surface exposed to scripts.
//!
//! `quicktools-core` does not depend on COM. The Explorer extension supplies a
//! host backed by the active `IShellView`; the launcher and background scripts
//! use fallbacks that open a folder window instead.

use crate::platform;
use std::path::Path;

pub trait Host {
    /// Enters inline rename mode. Returns `true` when the active Explorer view
    /// was reused, `false` when a folder window was opened instead.
    fn begin_rename(&self, path: &Path) -> Result<bool, String>;

    /// Selects a path, reusing the active view when possible. Returns `true`
    /// when the active view was reused, `false` when a folder window was
    /// opened instead.
    fn select(&self, path: &Path) -> Result<bool, String>;

    fn copy_text(&self, text: &str) -> Result<(), String>;
}

/// A host that has no Explorer site. It uses shell APIs for everything.
#[derive(Clone, Copy, Debug, Default)]
pub struct HeadlessHost;

impl Host for HeadlessHost {
    fn begin_rename(&self, path: &Path) -> Result<bool, String> {
        platform::open_and_select(path, true)
    }

    fn select(&self, path: &Path) -> Result<bool, String> {
        platform::open_and_select(path, false)
    }

    fn copy_text(&self, text: &str) -> Result<(), String> {
        platform::set_clipboard_text(text)
    }
}
