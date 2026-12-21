//! Zero-overhead native Windows system telemetry, weather, MikroTik router-widget
//! client (pure std TcpStream, zero curl spawns), and Movie Night state reader.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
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
            place: read_saved_location().2,
        }
    }
}

pub fn read_saved_location() -> (String, String, String) {
    let mut lat = "-1.216".to_string();
    let mut lon = "36.9".to_string();
    let mut place = "Nairobi, Nairobi County".to_string();
    if let Ok(text) = std::fs::read_to_string(
        r"C:\Users\James\OneDrive\Documentos\Rainmeter\Skins\Catppuccin\@Resources\Location.inc",
    ) {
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
    }
    (lat, lon, place)
}

pub fn fetch_weather() -> Option<WeatherData> {
    let (lat, lon, place) = read_saved_location();
    let url = format!("https://wttr.in/{lat},{lon}?format=%x|%t|%C|%f|%h|%w");
    let out = Command::new("curl.exe")
        .args(["-s", "--max-time", "8", &url])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let body = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let parts: Vec<&str> = body.split('|').collect();
    if parts.len() < 6 {
        return None;
    }
    let clean_t = |s: &str| s.trim().replace('+', "").replace('C', "");
    Some(WeatherData {
        symbol: parts[0].trim().to_string(),
        temp: clean_t(parts[1]),
        condition: parts[2].trim().to_string(),
        feels: clean_t(parts[3]),
        humidity: parts[4].trim().to_string(),
        wind: parts[5].trim().to_string(),
        place,
    })
}

// ---------------------------------------------------------------- MikroTik Router Widget (127.0.0.1:8790)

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

/// Pure std TcpStream GET to `127.0.0.1:8790/widget.txt` (<0.2 ms, zero child processes!).
pub fn fetch_router_widget() -> Option<RouterData> {
    let addr: SocketAddr = ([127, 0, 0, 1], 8790).into();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(250)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    stream
        .write_all(b"GET /widget.txt HTTP/1.1\r\nHost: 127.0.0.1:8790\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut raw = String::new();
    let _ = stream.read_to_string(&mut raw);
    let body = raw.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or(&raw);
    parse_widget_txt(body)
}

pub fn router_post(path: &str) {
    let path = path.to_string();
    let _ = std::thread::spawn(move || {
        let addr: SocketAddr = ([127, 0, 0, 1], 8790).into();
        if let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(400)) {
            let _ = s.set_write_timeout(Some(Duration::from_millis(400)));
            let req = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:8790\r\nX-RW: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = s.write_all(req.as_bytes());
        }
    });
}

pub fn ensure_router_backend() {
    let vbs = r"C:\Users\James\Downloads\router-widget\start-hidden.vbs";
    if std::path::Path::new(vbs).exists() {
        let _ = std::thread::spawn(move || {
            let _ = Command::new("wscript.exe")
                .args(["//B", "//Nologo", vbs])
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

// ---------------------------------------------------------------- Movie Night state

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

pub fn read_movie_night_state() -> MovieNightState {
    let mut st = MovieNightState::default();
    if let Ok(text) = std::fs::read_to_string(
        r"C:\Users\James\OneDrive\Documentos\Rainmeter\Skins\Catppuccin\MovieNight\State.inc",
    ) {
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
    } else if std::path::Path::new(r"C:\Users\James\Scripts\movienight-state.json").exists() {
        st.active = true;
        st.status_line = "Movie Night active · Max battery video mode".into();
    }
    st
}

pub fn toggle_movie_night() {
    let vbs = r"C:\Users\James\Scripts\MovieNight-Toggle.vbs";
    let _ = std::thread::spawn(move || {
        let _ = Command::new("wscript.exe")
            .args(["//B", "//Nologo", vbs])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    });
}
