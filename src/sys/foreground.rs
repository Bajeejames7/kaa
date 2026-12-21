//! STUB — agy implements: friendly name of the foreground app ("Microsoft Edge",
//! "File Explorer"), from the exe's version-info FileDescription, falling back
//! to the exe stem; ignore kaa's own windows, the desktop and the shell.

/// Friendly name of the app that owns the foreground window.
pub fn app_name() -> Option<String> {
    None
}

/// Install a WinEvent hook so the bar can update instantly on focus change.
/// Calls `on_change` on the UI thread. STUB: no-op (bar also polls).
pub fn watch(_on_change: fn()) {}
