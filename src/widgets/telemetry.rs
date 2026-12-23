//! Zero-overhead native Windows system telemetry, weather (`wttr.in`),
//! optional local router monitor client (pure std TcpStream), and optional
//! custom Focus/Movie Night state reader.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::SystemInformation::{
    GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::gfx::Color;
use crate::sys::battery::{self, Battery};

const CREATE_NO_WINDOW: u32 = 0x08000000;

// ---------------------------------------------------------------- CPU / RAM / Disk / Uptime

#[derive(Clone, Copy, Default)]
pub struct CpuSample {
    idle: u64,
    kernel: u64,
    user: u64,
}

#[derive(Clone, Debug, Default)]
pub struct SysStats {
    pub cpu_pct: f32,
    pub ram_pct: f32,
    pub ram_used_gb: f32,
    pub ram_total_gb: f32,
    pub disk_pct: f32,
    pub battery: Option<Battery>,
    pub uptime_text: String,
}

fn ft_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

pub fn sample_cpu(prev: &mut CpuSample) -> f32 {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_err() {
            return 0.0;
        }
    }
    let cur = CpuSample { idle: ft_u64(idle), kernel: ft_u64(kernel), user: ft_u64(user) };
    let di = cur.idle.saturating_sub(prev.idle);
    let dk = cur.kernel.saturating_sub(prev.kernel);
    let du = cur.user.saturating_sub(prev.user);
    *prev = cur;
    let total = dk.saturating_add(du);
    if total == 0 {
        return 0.0;
    }
    let busy = total.saturating_sub(di);
    ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
}

pub fn query_sys_stats(prev_cpu: &mut CpuSample) -> SysStats {
    let cpu_pct = sample_cpu(prev_cpu);

    let mut mem = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    let (ram_pct, ram_used_gb, ram_total_gb) = unsafe {
        if GlobalMemoryStatusEx(&mut mem).is_ok() && mem.ullTotalPhys > 0 {
            let total = mem.ullTotalPhys as f64;
            let used = (mem.ullTotalPhys.saturating_sub(mem.ullAvailPhys)) as f64;
            let gb = 1024.0 * 1024.0 * 1024.0;
            (((used / total) * 100.0) as f32, (used / gb) as f32, (total / gb) as f32)
        } else {
            (0.0, 0.0, 0.0)
        }
    };

    let disk_pct = unsafe {
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        if GetDiskFreeSpaceExW(w!("C:\\"), Some(&mut avail), Some(&mut total), Some(&mut free)).is_ok() && total > 0 {
            let used = total.saturating_sub(free);
            ((used as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
        } else {
            0.0
        }
    };

    let ms = unsafe { GetTickCount64() };
    let mins = ms / 60_000;
    let days = mins / (60 * 24);
    let hours = (mins / 60) % 24;
    let m = mins % 60;
    let uptime_text = if days > 0 {
        format!("up {days}d {hours}h {m}m")
    } else if hours > 0 {
        format!("up {hours}h {m}m")
    } else {
        format!("up {m}m")
    };

    SysStats { cpu_pct, ram_pct, ram_used_gb, ram_total_gb, disk_pct, battery: battery::battery(), uptime_text }
}

// ---------------------------------------------------------------- Weather (wttr.in)

#[derive(Clone, Debug)]
pub struct WeatherData {
    pub symbol: String,
    pub temp: String,
    pub condition: String,
    pub feels: String,
    pub humidity: String,
    pub wind: String,
    pub place: String,
}

impl Default for WeatherData {
    fn default() -> Self {
        WeatherData {
            symbol: "m".into(),
            temp: "--°".into(),
            condition: "Loading weather…".into(),
            feels: "--°".into(),
            humidity: "--%".into(),
            wind: "--".into(),
            place: "Local".into(),
        }
    }
}

pub fn resolve_location(weather_location: &str, location_file: &str) -> (String, Option<String>) {
    if !location_file.is_empty() {
        if let Ok(text) = std::fs::read_to_string(location_file) {
            let (mut lat, mut lon, mut place) = (String::new(), String::new(), String::new());
            for line in text.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    match k.trim() {
                        "Lat" => lat = v.trim().to_string(),
                        "Lon" => lon = v.trim().to_string(),
                        "Place" => place = v.trim().to_string(),
                        _ => {}
                    }
                }
            }
            if !lat.is_empty() && !lon.is_empty() {
                let p = (!place.is_empty()).then_some(place);
                return (format!("{lat},{lon}"), p);
            }
        }
    }
    let trimmed = weather_location.trim();
    if !trimmed.is_empty() {
        return (trimmed.replace(' ', "+"), Some(trimmed.to_string()));
    }
    (String::new(), None)
}

/// A temperature string like `23°`, `-5°` or `73°F` with a plausible value.
fn plausible_temp(t: &str) -> bool {
    let t = t.trim();
    let (num, lo, hi) = match t.strip_suffix('F') {
        Some(rest) => (rest, -130.0f32, 160.0f32),
        None => (t, -90.0f32, 70.0f32),
    };
    let num = num.trim().trim_end_matches('°').trim();
    !num.is_empty() && num.parse::<f32>().map(|v| v.is_finite() && v >= lo && v <= hi).unwrap_or(false)
}

pub fn fetch_weather(weather_location: &str, location_file: &str) -> Option<WeatherData> {
    let (query, explicit_place) = resolve_location(weather_location, location_file);
    let url = format!("https://wttr.in/{query}?format=%x|%t|%C|%f|%h|%w|%l");
    let out = Command::new("curl.exe")
        .args(["-fsS", "--globoff", "--max-time", "8", &url])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let body = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if body.is_empty() || body.contains('<') || body.lines().count() > 1 {
        return None;
    }
    let parts: Vec<&str> = body.split('|').collect();
    if parts.len() < 6 {
        return None;
    }
    let clean_t = |s: &str| s.trim().replace('+', "").replace('C', "");
    let temp = clean_t(parts[1]);
    let feels = clean_t(parts[3]);
    if !plausible_temp(&temp) {
        return None;
    }
    let feels = if plausible_temp(&feels) { feels } else { temp.clone() };
    let detected = parts.get(6).map(|s| s.trim()).filter(|s| !s.is_empty());
    let place = explicit_place
        .filter(|p| !p.contains(',') || !p.chars().next().map(|c| c.is_ascii_digit() || c == '-').unwrap_or(false))
        .or_else(|| detected.map(ToString::to_string))
        .unwrap_or_else(|| "Local".into());

    Some(WeatherData {
        symbol: parts[0].trim().to_string(),
        temp,
        condition: parts[2].trim().to_string(),
        feels,
        humidity: parts[4].trim().to_string(),
        wind: parts[5].trim().to_string(),
        place,
    })
}

// ---------------------------------------------------------------- Optional Local Router Widget

#[derive(Clone, Debug, PartialEq)]
pub struct RouterRow {
    pub mac: String,
    pub name: String,
    pub activity: String,
    pub down: String,
    pub up: String,
    pub cap: String,
    pub color: Color,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RouterPort {
    pub id: String,
    pub name: String,
    pub status: String,
    pub cap: String,
    pub color: Color,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RouterData {
    pub online: bool,
    pub tot_down: String,
    pub tot_up: String,
    pub status: String,
    pub dot_colors: [Color; 3],
    pub labels: [String; 3],
    pub cable_title: String,
    pub rows: Vec<RouterRow>,
    pub ports: Vec<RouterPort>,
}

fn parse_rgb(s: &str) -> Color {
    let nums: Vec<u8> = s.split(',').filter_map(|p| p.trim().parse::<u8>().ok()).collect();
    if nums.len() >= 3 {
        Color {
            r: nums[0] as f32 / 255.0,
            g: nums[1] as f32 / 255.0,
            b: nums[2] as f32 / 255.0,
            a: 1.0,
        }
    } else {
        Color::hex(0x89B4FA)
    }
}

fn parse_router_endpoint(url: &str) -> Option<(String, SocketAddr)> {
    let stripped = url
        .trim()
        .strip_prefix("http://")
        .or_else(|| url.trim().strip_prefix("https://"))
        .unwrap_or(url.trim());
    let host_port = stripped.split('/').next()?.trim();
    if host_port.is_empty() {
        return None;
    }
    let with_port = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:80")
    };
    let addr = with_port.to_socket_addrs().ok()?.next()?;
    Some((host_port.to_string(), addr))
}

/// Read a whole HTTP/1.0 response (the server closes the connection) and
/// return the body when the status is 2xx.
fn read_http_body(stream: &mut TcpStream) -> Option<String> {
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > 256 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n")?;
    let status_ok = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .map(|code| code.starts_with('2'))
        .unwrap_or(false);
    status_ok.then(|| body.to_string())
}

/// Pure std TcpStream GET to `<router_url>/widget.txt` (zero child processes).
/// Uses HTTP/1.0 so the reply is never chunked. Blocking: call off the UI thread.
pub fn fetch_router_widget(router_url: &str) -> Option<RouterData> {
    let (host_hdr, addr) = parse_router_endpoint(router_url)?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(250)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(600)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    let req = format!("GET /widget.txt HTTP/1.0\r\nHost: {host_hdr}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).ok()?;
    let body = read_http_body(&mut stream)?;
    parse_widget_txt(&body)
}

/// Blocking POST to the router backend; drains the reply so the action has
/// completed before the caller fetches fresh widget data. Call off the UI thread.
pub fn router_post(router_url: &str, path: &str) -> bool {
    let Some((host_hdr, addr)) = parse_router_endpoint(router_url) else { return false };
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(400)) else { return false };
    let _ = s.set_write_timeout(Some(Duration::from_millis(400)));
    let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
    let req = format!(
        "POST {path} HTTP/1.0\r\nHost: {host_hdr}\r\nX-RW: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    read_http_body(&mut s).is_some()
}

pub fn ensure_router_backend(script_path: &str) {
    if !script_path.is_empty() && std::path::Path::new(script_path).exists() {
        let vbs = script_path.to_string();
        let _ = std::thread::spawn(move || {
            let _ = Command::new("wscript.exe")
                .args(["//B", "//Nologo", &vbs])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        });
    }
}

fn parse_widget_txt(body: &str) -> Option<RouterData> {
    let mut data = RouterData { online: true, ..Default::default() };
    let mut got_hdr = false;
    for line in body.lines() {
        let parts: Vec<&str> = line.split('|').collect();
        match parts.first().copied() {
            Some("hdr") if parts.len() >= 12 => {
                got_hdr = true;
                data.tot_down = parts[1].trim().to_string();
                data.tot_up = parts[2].trim().to_string();
                data.status = parts[3].trim().to_string();
                data.dot_colors = [parse_rgb(parts[4]), parse_rgb(parts[5]), parse_rgb(parts[6])];
                data.labels = [
                    parts[8].trim().to_string(),
                    parts[9].trim().to_string(),
                    parts[10].trim().to_string(),
                ];
                data.cable_title = parts[11].trim().to_string();
            }
            Some("row") if parts.len() >= 8 => {
                let mac = parts[1].trim();
                let name = parts[2].trim();
                if !mac.is_empty() || !name.is_empty() {
                    data.rows.push(RouterRow {
                        mac: mac.to_string(),
                        name: name.to_string(),
                        activity: parts[3].trim().to_string(),
                        down: parts[4].trim().to_string(),
                        up: parts[5].trim().to_string(),
                        cap: parts[6].trim().to_string(),
                        color: parse_rgb(parts[7]),
                    });
                }
            }
            Some("ports") if parts.len() >= 11 => {
                for base in [1usize, 6usize] {
                    let id = parts[base].trim();
                    let name = parts[base + 1].trim();
                    if !name.is_empty() {
                        data.ports.push(RouterPort {
                            id: id.to_string(),
                            name: name.to_string(),
                            status: parts[base + 2].trim().to_string(),
                            cap: parts[base + 3].trim().to_string(),
                            color: parse_rgb(parts[base + 4]),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    if got_hdr { Some(data) } else { None }
}

// ---------------------------------------------------------------- Optional Movie Night state

#[derive(Clone, Debug, PartialEq)]
pub struct MovieNightState {
    pub active: bool,
    pub status_line: String,
    pub sub_hint: String,
}

impl Default for MovieNightState {
    fn default() -> Self {
        MovieNightState {
            active: false,
            status_line: "Normal mode · Speakers ready for offline video".into(),
            sub_hint: "Cuts Wi-Fi, BT, background apps & caps CPU for max battery".into(),
        }
    }
}

pub fn read_movie_night_state(state_file: &str) -> MovieNightState {
    let mut st = MovieNightState::default();
    if !state_file.is_empty() {
        if let Ok(text) = std::fs::read_to_string(state_file) {
            for line in text.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    match k.trim() {
                        "BadgeText" => st.active = v.trim().eq_ignore_ascii_case("ON"),
                        "StatusLine" => st.status_line = v.trim().to_string(),
                        "SubHint" => st.sub_hint = v.trim().to_string(),
                        _ => {}
                    }
                }
            }
        }
    }
    st
}

pub fn toggle_movie_night(script_path: &str) {
    if script_path.is_empty() {
        return;
    }
    let vbs = script_path.to_string();
    let _ = std::thread::spawn(move || {
        let _ = Command::new("wscript.exe")
            .args(["//B", "//Nologo", &vbs])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    });
}
