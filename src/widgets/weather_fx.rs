//! Animated weather for the desktop Weather widget: vector icons (sun with
//! turning rays, crescent moon, layered clouds, falling rain and snow, a
//! lightning bolt) plus matching effects behind the card (sun glow, twinkling
//! stars and shooting stars, drifting clouds, fog bands, rain, snow and
//! lightning flashes). Everything is drawn with Direct2D shapes; nothing is
//! allocated per frame beyond a few small path geometries.

use std::f32::consts::PI;
use std::sync::OnceLock;
use std::time::Instant;

use crate::gfx::{Color, Painter, Rect};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sky {
    Clear,
    Partly,
    Cloudy,
    Overcast,
    Fog,
    Drizzle,
    Rain,
    HeavyRain,
    Snow,
    Sleet,
    Thunder,
}

/// Map wttr.in's plain-text symbol (`%x`) and condition text to a sky.
pub fn classify(symbol: &str, condition: &str) -> Sky {
    let c = condition.to_ascii_lowercase();
    let s = symbol.trim();
    if s.contains('!') || c.contains("thunder") {
        return Sky::Thunder;
    }
    if s.contains('x') || c.contains("sleet") || c.contains("ice pellets") || c.contains("freezing") {
        return Sky::Sleet;
    }
    if s.contains('*') || c.contains("snow") || c.contains("blizzard") {
        return Sky::Snow;
    }
    if s == "///" || s == "//" || c.contains("heavy rain") || c.contains("torrential") {
        return Sky::HeavyRain;
    }
    if s == "." || c.contains("drizzle") {
        return Sky::Drizzle;
    }
    if s.contains('/') || c.contains("rain") || c.contains("shower") {
        return Sky::Rain;
    }
    if s == "=" || c.contains("fog") || c.contains("mist") || c.contains("haze") {
        return Sky::Fog;
    }
    if s == "o" || c.contains("sunny") || c.contains("clear") {
        return Sky::Clear;
    }
    if s == "mmm" || c.contains("overcast") || c.contains("very cloudy") {
        return Sky::Overcast;
    }
    if s == "mm" || (c.contains("cloudy") && !c.contains("partly")) {
        return Sky::Cloudy;
    }
    Sky::Partly
}

/// Seconds since the first frame; animation phase for every effect.
pub fn now_t() -> f32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f32()
}

/// Stable pseudo-random 0..1 per particle, so particles keep their identity.
fn rnd(i: u32, salt: u32) -> f32 {
    let mut x = i.wrapping_mul(0x9E37_79B1) ^ salt.wrapping_mul(0x85EB_CA6B).rotate_left(13);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    x = x.wrapping_mul(0x297A_2D39);
    x ^= x >> 15;
    (x & 0xFFFF) as f32 / 65535.0
}

fn fract(v: f32) -> f32 {
    v - v.floor()
}

/// Lightning flash strength 0..1: a double flicker every 6.5 s.
pub fn flash(t: f32) -> f32 {
    let f = t.rem_euclid(6.5);
    if f < 0.07 {
        0.75
    } else if (0.16..0.34).contains(&f) {
        1.0 - (f - 0.16) / 0.18
    } else {
        0.0
    }
}

// ---------------------------------------------------------------- Shapes

/// Cloud as one shape: three domes on a rounded base. About 35*s wide, 21*s tall,
/// centred on (cx, cy).
fn cloud(p: &mut Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let base = Rect::new(cx - 14.0 * s, cy + 0.5 * s, 28.0 * s, 7.5 * s);
    p.fill_blobs(
        &[
            (cx - 8.5 * s, cy + 0.5 * s, 6.5 * s),
            (cx + 0.5 * s, cy - 3.5 * s, 9.0 * s),
            (cx + 9.0 * s, cy + 1.5 * s, 6.0 * s),
            (cx - 14.0 * s, cy + 4.25 * s, 3.75 * s),
            (cx + 14.0 * s, cy + 4.25 * s, 3.75 * s),
        ],
        &[base],
        c,
    );
}

/// Cloud with a soft drop shadow and a lit top, for the icon.
fn icon_cloud(p: &mut Painter, cx: f32, cy: f32, s: f32, body: Color, top: Color) {
    cloud(p, cx, cy + 1.6, s, Color::hexa(0x0A1830, 0.20));
    cloud(p, cx, cy, s, body);
    // Highlight: a smaller, lighter cloud nudged up-left reads as light from above.
    cloud(p, cx - 1.2 * s, cy - 1.4 * s, s * 0.82, top);
}

fn sun(p: &mut Painter, cx: f32, cy: f32, r: f32, t: f32, alpha: f32) {
    let gold = Color::hex(0xFFD60A);
    let pulse = 0.5 + 0.5 * (t * 1.6).sin();
    p.fill_circle(cx, cy, r + 6.0 + 1.5 * pulse, gold.alpha(0.10 * alpha));
    p.fill_circle(cx, cy, r + 3.0, gold.alpha(0.18 * alpha));
    let spin = t * 0.45;
    for i in 0..8 {
        let a = spin + i as f32 * PI / 4.0;
        let grow = 0.8 * (t * 2.2 + i as f32 * 0.9).sin();
        let (r0, r1) = (r + 3.2, r + 7.0 + grow);
        let (ca, sa) = (a.cos(), a.sin());
        p.line_round(cx + ca * r0, cy + sa * r0, cx + ca * r1, cy + sa * r1, 2.0, Color::hex(0xFFC300).alpha(alpha));
    }
    p.fill_circle(cx, cy, r, gold.alpha(alpha));
    p.fill_circle(cx - r * 0.28, cy - r * 0.30, r * 0.48, Color::hex(0xFFF2A6).alpha(0.65 * alpha));
}

fn twinkle(p: &mut Painter, x: f32, y: f32, size: f32, a: f32) {
    let c = Color::WHITE.alpha(a);
    p.line_round(x - size, y, x + size, y, 1.1, c);
    p.line_round(x, y - size, x, y + size, 1.1, c);
    p.fill_circle(x, y, 0.9, c);
}

fn moon(p: &mut Painter, cx: f32, cy: f32, r: f32, t: f32) {
    let glow = 0.5 + 0.5 * (t * 0.9).sin();
    p.fill_circle(cx, cy, r + 5.0 + glow, Color::hexa(0xC8D8FF, 0.12));
    p.fill_crescent(cx, cy, r, r * 0.62, -r * 0.42, r * 0.86, Color::hex(0xF4F1DC));
    // Two little stars beside the moon.
    let a1 = 0.35 + 0.65 * (0.5 + 0.5 * (t * 2.1).sin());
    let a2 = 0.35 + 0.65 * (0.5 + 0.5 * (t * 1.7 + 2.0).sin());
    twinkle(p, cx + r + 2.5, cy - r + 1.0, 2.4 * a1, a1);
    twinkle(p, cx + r - 1.0, cy + r * 0.2, 1.6 * a2, a2 * 0.85);
}

fn bolt(p: &mut Painter, cx: f32, top: f32, s: f32, c: Color) {
    let pts = [
        (cx + 2.0 * s, top),
        (cx - 4.5 * s, top + 8.5 * s),
        (cx - 0.5 * s, top + 8.5 * s),
        (cx - 2.5 * s, top + 15.5 * s),
        (cx + 4.5 * s, top + 6.0 * s),
        (cx + 0.5 * s, top + 6.0 * s),
        (cx + 2.5 * s, top),
    ];
    p.fill_polygon(&pts, c);
}

// ---------------------------------------------------------------- Icon

/// Animated icon centred on (cx, cy), about 38 DIP square.
pub fn paint_icon(p: &mut Painter, cx: f32, cy: f32, sky: Sky, night: bool, t: f32) {
    let bob = (t * 1.3).sin() * 1.2;
    let white = Color::hex(0xF7F9FF);
    let white_top = Color::hex(0xFFFFFF);
    let grey = Color::hex(0xD5DCE7);
    let grey_top = Color::hex(0xE9EDF4);
    let storm = Color::hex(0x9AA6BA);
    let storm_top = Color::hex(0xB3BDCD);
    match sky {
        Sky::Clear => {
            if night {
                moon(p, cx, cy, 11.0, t);
            } else {
                sun(p, cx, cy, 9.0, t, 1.0);
            }
        }
        Sky::Partly => {
            if night {
                moon(p, cx - 4.0, cy - 5.0, 8.5, t);
            } else {
                sun(p, cx - 5.0, cy - 5.0, 7.0, t, 1.0);
            }
            icon_cloud(p, cx + 3.0 + (t * 0.5).sin() * 1.0, cy + 5.0 + bob, 0.62, white, white_top);
        }
        Sky::Cloudy | Sky::Overcast => {
            let (back, front, front_top) =
                if sky == Sky::Overcast { (storm, grey, grey_top) } else { (Color::hex(0xBFCADA), white, white_top) };
            cloud(p, cx - 6.0 + (t * 0.6).sin() * 1.6, cy - 4.0, 0.5, back);
            icon_cloud(p, cx + 3.0 + (t * 0.45).cos() * 1.0, cy + 3.0 + bob, 0.66, front, front_top);
        }
        Sky::Fog => {
            icon_cloud(p, cx, cy - 5.0 + bob * 0.5, 0.62, grey, grey_top);
            for i in 0..3 {
                let y = cy + 9.0 + i as f32 * 4.2;
                let w = [22.0, 15.0, 19.0][i];
                let dx = (t * 1.1 + i as f32 * 1.7).sin() * 3.0;
                p.line_round(cx - w / 2.0 + dx, y, cx + w / 2.0 + dx, y, 2.0, Color::WHITE.alpha(0.80));
            }
        }
        Sky::Drizzle | Sky::Rain | Sky::HeavyRain | Sky::Sleet | Sky::Snow | Sky::Thunder => {
            let (body, top) = match sky {
                Sky::Thunder => (storm, storm_top),
                Sky::HeavyRain => (grey, grey_top),
                _ => (white, white_top),
            };
            let cloud_y = cy - 6.0 + bob * 0.5;
            if sky == Sky::Thunder {
                let f = flash(t);
                bolt(p, cx + 1.0, cloud_y + 5.0, 1.0, Color::hex(0xFFD60A).alpha(0.55 + 0.45 * f));
                if f > 0.0 {
                    p.fill_circle(cx + 1.0, cloud_y + 13.0, 9.0, Color::hex(0xFFE66D).alpha(0.22 * f));
                }
            }
            // Precipitation falls from under the cloud and fades out.
            let cols: &[f32] = match sky {
                Sky::HeavyRain => &[-10.0, -5.0, 0.0, 5.0, 10.0],
                Sky::Thunder => &[-9.0, 10.0],
                _ => &[-8.0, 0.0, 8.0],
            };
            let speed = match sky {
                Sky::Snow => 0.55,
                Sky::Drizzle => 1.2,
                Sky::HeavyRain => 2.4,
                _ => 1.7,
            };
            for (i, &col) in cols.iter().enumerate() {
                let ph = fract(t * speed + i as f32 * 0.37 + rnd(i as u32, 7) * 0.2);
                let y = cloud_y + 11.0 + ph * 13.0;
                let a = (1.0 - ph) * 0.95;
                let flake = sky == Sky::Snow || (sky == Sky::Sleet && i % 2 == 1);
                if flake {
                    let x = cx + col + (t * 2.0 + i as f32).sin() * 1.6;
                    p.fill_circle(x, y, 1.7, Color::WHITE.alpha(a));
                } else {
                    let len = if sky == Sky::Drizzle { 2.5 } else { 4.5 };
                    let x = cx + col - ph * 2.0;
                    p.line_round(x + 0.9, y, x - 0.6, y + len, 2.0, Color::hex(0x64D2FF).alpha(a));
                }
            }
            icon_cloud(p, cx, cloud_y, 0.66, body, top);
        }
    }
}

// ---------------------------------------------------------------- Card background

/// Grey or storm wash laid over the sky gradient for heavy skies.
pub fn wash(sky: Sky, night: bool) -> Option<Color> {
    let k = if night { 0.6 } else { 1.0 };
    match sky {
        Sky::Overcast => Some(Color::hexa(0x4A5568, 0.34 * k)),
        Sky::Cloudy => Some(Color::hexa(0x5A6B82, 0.18 * k)),
        Sky::Fog => Some(Color::hexa(0x8A96A8, 0.30 * k)),
        Sky::Drizzle | Sky::Rain => Some(Color::hexa(0x3B4A60, 0.34 * k)),
        Sky::HeavyRain => Some(Color::hexa(0x2A3446, 0.46 * k)),
        Sky::Thunder => Some(Color::hexa(0x1E2433, 0.55 * k)),
        Sky::Snow | Sky::Sleet => Some(Color::hexa(0x9AAAC2, 0.26 * k)),
        _ => None,
    }
}

/// Effects behind the card's text. The caller clips to the card's rounded rect.
/// `sun_at` is the icon centre, so the day glow radiates from the sun.
pub fn paint_background(p: &mut Painter, card: Rect, radius: f32, sky: Sky, night: bool, t: f32, sun_at: (f32, f32)) {
    if let Some(c) = wash(sky, night) {
        p.fill_rrect(card, radius, c);
    }
    let (w, h) = (card.w, card.h);

    // Sun glow and slow light rays on clear and partly cloudy days.
    if !night && matches!(sky, Sky::Clear | Sky::Partly) {
        let (sx, sy) = sun_at;
        let pulse = 1.0 + 0.05 * (t * 0.8).sin();
        let k = if sky == Sky::Clear { 1.0 } else { 0.6 };
        p.fill_circle(sx, sy, 78.0 * pulse, Color::hexa(0xFFF1B0, 0.05 * k));
        p.fill_circle(sx, sy, 54.0 * pulse, Color::hexa(0xFFE680, 0.06 * k));
        p.fill_circle(sx, sy, 34.0 * pulse, Color::hexa(0xFFD60A, 0.07 * k));
        for i in 0..6 {
            let a = PI * 0.55 + i as f32 * 0.21 + (t * 0.12 + i as f32).sin() * 0.05;
            let len = 120.0 + 25.0 * (t * 0.5 + i as f32 * 1.3).sin();
            p.line_grad(
                sx,
                sy,
                sx + a.cos() * len,
                sy + a.sin() * len,
                10.0 + (i % 3) as f32 * 5.0,
                &[(0.0, Color::hexa(0xFFF4C2, 0.10 * k)), (1.0, Color::hexa(0xFFF4C2, 0.0))],
            );
        }
    }

    // Stars at night when the sky is not covered.
    if night && matches!(sky, Sky::Clear | Sky::Partly | Sky::Cloudy) {
        let n = if sky == Sky::Clear { 26 } else { 14 };
        for i in 0..n {
            let x = card.x + 8.0 + rnd(i, 1) * (w - 16.0);
            let y = card.y + 6.0 + rnd(i, 2) * (h * 0.72);
            let tw = 0.5 + 0.5 * (t * (0.8 + rnd(i, 3) * 2.2) + rnd(i, 4) * 6.28).sin();
            let r = 0.55 + rnd(i, 5) * 0.85;
            p.fill_circle(x, y, r, Color::WHITE.alpha(0.18 + 0.62 * tw));
        }
        // A shooting star every 11 s.
        let ph = t.rem_euclid(11.0);
        if ph < 0.9 && sky == Sky::Clear {
            let cycle = (t / 11.0).floor() as u32;
            let k = ph / 0.9;
            let x0 = card.x + w * (0.35 + 0.5 * rnd(cycle, 9));
            let y0 = card.y + 10.0 + 20.0 * rnd(cycle, 10);
            let (hx, hy) = (x0 - 110.0 * k, y0 + 45.0 * k);
            let fade = (1.0 - k) * 0.9;
            p.line_grad(
                hx + 34.0,
                hy - 14.0,
                hx,
                hy,
                1.4,
                &[(0.0, Color::WHITE.alpha(0.0)), (1.0, Color::WHITE.alpha(fade))],
            );
        }
    }

    // Drifting clouds.
    let (count, alpha) = match sky {
        Sky::Partly => (2u32, 0.10),
        Sky::Cloudy => (3, 0.13),
        Sky::Overcast => (4, 0.15),
        Sky::Rain | Sky::Drizzle | Sky::HeavyRain | Sky::Thunder | Sky::Snow | Sky::Sleet => (3, 0.11),
        _ => (0, 0.0),
    };
    for i in 0..count {
        let s = 1.4 + rnd(i, 11) * 0.9;
        let speed = 4.0 + rnd(i, 12) * 6.0;
        let span = w + 150.0;
        let x = card.x - 75.0 + (rnd(i, 13) * span + t * speed).rem_euclid(span);
        let y = card.y + 12.0 + rnd(i, 14) * 54.0;
        let tint = if matches!(sky, Sky::Thunder | Sky::HeavyRain | Sky::Overcast) { 0xD0D8E6 } else { 0xFFFFFF };
        cloud(p, x, y, s, Color::hexa(tint, alpha));
    }

    // Fog bands sliding sideways.
    if sky == Sky::Fog {
        for i in 0..4 {
            let y = card.y + 28.0 + i as f32 * 27.0;
            let dx = (t * 0.22 + i as f32 * 1.4).sin() * 34.0;
            p.fill_rrect(Rect::new(card.x - 30.0 + dx, y, w * 0.85, 13.0), 6.5, Color::WHITE.alpha(0.08));
        }
    }

    // Rain streaks, slanting slightly with the wind.
    let (drops, speed, len, a) = match sky {
        Sky::Drizzle => (18u32, 170.0, 7.0, 0.22),
        Sky::Rain => (30, 300.0, 13.0, 0.28),
        Sky::HeavyRain => (48, 380.0, 17.0, 0.32),
        Sky::Thunder => (40, 360.0, 16.0, 0.30),
        Sky::Sleet => (16, 260.0, 10.0, 0.24),
        _ => (0, 0.0, 0.0, 0.0),
    };
    let slant = 0.2;
    for i in 0..drops {
        let sp = speed * (0.85 + rnd(i, 21) * 0.3);
        let span = h + len + 10.0;
        let y = card.y - len + (rnd(i, 22) * span + t * sp).rem_euclid(span);
        let x = card.x + rnd(i, 23) * (w + 30.0) - (y - card.y) * slant;
        p.line_grad(
            x + len * slant,
            y - len,
            x,
            y,
            1.1,
            &[(0.0, Color::WHITE.alpha(0.0)), (1.0, Color::WHITE.alpha(a))],
        );
    }

    // Snowflakes drifting down.
    let flakes = match sky {
        Sky::Snow => 34u32,
        Sky::Sleet => 14,
        _ => 0,
    };
    for i in 0..flakes {
        let sp = 16.0 + rnd(i, 31) * 20.0;
        let span = h + 10.0;
        let y = card.y - 5.0 + (rnd(i, 32) * span + t * sp).rem_euclid(span);
        let x = card.x + rnd(i, 33) * w + (t * (0.6 + rnd(i, 34)) + rnd(i, 35) * 6.28).sin() * 7.0;
        let r = 1.0 + rnd(i, 36) * 1.5;
        p.fill_circle(x, y, r, Color::WHITE.alpha(0.45 + 0.4 * rnd(i, 37)));
    }

    // Lightning lights up the whole card.
    if sky == Sky::Thunder {
        let f = flash(t);
        if f > 0.0 {
            p.fill_rrect(card, radius, Color::hexa(0xE8EEFF, 0.26 * f));
        }
    }
}
