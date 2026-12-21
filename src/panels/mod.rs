//! STUB — panels agent implements Control Centre and the power menu here.
//! Each popup is a hidden Surface (+ Glass) that listens for its
//! `AppEvent::Toggle*` and `ClosePopups`, and hides on `Deactivated`.

use windows::core::Result;

pub fn create() -> Result<()> {
    Ok(())
}
