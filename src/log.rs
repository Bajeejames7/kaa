//! Tiny append-only log at `%APPDATA%\kaa\kaa.log` (rotated at 256 KB) so
//! crashes and odd behaviour can be diagnosed after the fact.

use std::fs::{self, OpenOptions};
use std::io::Write;

use windows::Win32::System::SystemInformation::GetLocalTime;

const MAX_BYTES: u64 = 256 * 1024;

fn write(level: &str, msg: &str) {
    let dir = crate::config::dir();
    let path = dir.join("kaa.log");
    let _ = fs::create_dir_all(&dir);
    if fs::metadata(&path).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
        let _ = fs::rename(&path, dir.join("kaa.old.log"));
    }
    let t = unsafe { GetLocalTime() };
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} [{level}] pid {} {msg}",
            t.wYear,
            t.wMonth,
            t.wDay,
            t.wHour,
            t.wMinute,
            t.wSecond,
            std::process::id()
        );
    }
}

pub fn info(msg: &str) {
    write("info", msg);
}

pub fn error(msg: &str) {
    write("error", msg);
}
