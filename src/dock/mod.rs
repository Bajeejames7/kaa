//! STUB — dock agent implements the macOS-style dock here.

use windows::core::Result;

use crate::config::DockConfig;

pub struct DockHandle;

impl DockHandle {
    /// Called on exit: restore anything changed (e.g. the Windows taskbar).
    pub fn shutdown(&self) {}
}

pub fn create(_cfg: &DockConfig) -> Result<Option<DockHandle>> {
    Ok(None)
}
