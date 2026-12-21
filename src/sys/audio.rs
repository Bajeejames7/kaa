//! STUB — panels agent implements with IAudioEndpointVolume (default render device).

/// 0.0..=1.0
pub fn volume() -> Option<f32> {
    None
}
pub fn set_volume(_v: f32) {}
pub fn muted() -> bool {
    false
}
pub fn set_muted(_m: bool) {}
