use crate::config::{Config, QuadZone};
use crate::detector::{yuv420_to_rgba, YuvFrame};
use image::{Rgba, RgbaImage};
use std::path::PathBuf;
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

fn local_timestamp() -> (String, String) {
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    let display = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    );
    let fname = format!(
        "trigger_{:04}{:02}{:02}_{:02}{:02}{:02}_{:03}.png",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    );
    (display, fname)
}

pub fn save_debug_screenshot(
    cfg: &Config,
    yuv: &YuvFrame,
    active_zones: &[usize],
    max_zone_ratio: f32,
    outside_ratio: f32,
) {
    if !cfg.debug.save_screenshot_on_trigger {
        return;
    }
    let dir = if cfg.debug.screenshot_dir.trim().is_empty() {
        Config::app_dir().join("debug_triggers")
    } else {
        PathBuf::from(cfg.debug.screenshot_dir.trim())
    };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }

    let (ts_display, fname) = local_timestamp();
    let path = dir.join(fname);
    let rgba = yuv420_to_rgba(yuv);
    let Some(mut img) = RgbaImage::from_raw(yuv.width, yuv.height, rgba) else {
        return;
    };

    if cfg.debug.draw_zones {
        draw_zones(&mut img, &cfg.detection.zones, active_zones);
    }

    if cfg.debug.burn_metadata {
        let zlist = if active_zones.is_empty() {
            "-".to_string()
        } else {
            active_zones
                .iter()
                .map(|z| format!("#{}", z + 1))
                .collect::<Vec<_>>()
                .join(",")
        };
        let line1 = format!(
            "{}  ZONE {}  CHG:{:.1}% (MIN {:.1}%)  OUT:{:.1}% (GRD {:.1}%)  DIFF:{}  HITS:{}",
            ts_display,
            zlist,
            max_zone_ratio * 100.0,
            cfg.detection.min_changed_ratio * 100.0,
            outside_ratio * 100.0,
            cfg.detection.global_flash_threshold * 100.0,
            cfg.detection.pixel_diff_threshold,
            cfg.detection.min_consecutive_hits
        );
        burn_banner_text(&mut img, &line1);
    }

    let _ = img.save(path);
}

fn draw_zones(img: &mut RgbaImage, zones: &[QuadZone], active_zones: &[usize]) {
    let w = img.width() as f32;
    let h = img.height() as f32;
    for (zi, z) in zones.iter().enumerate() {
        let is_active = active_zones.contains(&zi);
        let color = if is_active {
            Rgba([250, 204, 21, 255]) // bright yellow for triggered zone
        } else {
            Rgba([248, 80, 80, 255]) // red for other zones
        };
        let pts: Vec<(i32, i32)> = z
            .points
            .iter()
            .map(|p| ((p.x * w).round() as i32, (p.y * h).round() as i32))
            .collect();
        for k in 0..4 {
            let (x0, y0) = pts[k];
            let (x1, y1) = pts[(k + 1) % 4];
            draw_thick_line(img, x0, y0, x1, y1, color);
        }
    }
}

fn draw_thick_line(img: &mut RgbaImage, x0: i32, y0: i32, x1: i32, y1: i32, color: Rgba<u8>) {
    let mut x = x0;
    let mut y = y0;
    let dx = (x1 - x0).abs();
    let dy = -(y1 - y0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    let iw = img.width() as i32;
    let ih = img.height() as i32;

    loop {
        for oy in -1..=1 {
            for ox in -1..=1 {
                let px = x + ox;
                let py = y + oy;
                if px >= 0 && py >= 0 && px < iw && py < ih {
                    img.put_pixel(px as u32, py as u32, color);
                }
            }
        }
        if x == x1 && y == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

fn burn_banner_text(img: &mut RgbaImage, text: &str) {
    let scale = if img.width() >= 1200 { 2usize } else { 1usize };
    let char_w = 6 * scale;
    let char_h = 8 * scale;
    let pad_x = 8 * scale;
    let pad_y = 6 * scale;
    let bar_h = (char_h + pad_y * 2).min(img.height() as usize);
    let bar_w = ((text.len() * char_w) + pad_x * 2).min(img.width() as usize);

    for y in 0..bar_h {
        for x in 0..bar_w {
            let p = img.get_pixel_mut(x as u32, y as u32);
            p[0] = ((p[0] as u16 * 3) / 10) as u8;
            p[1] = ((p[1] as u16 * 3) / 10) as u8;
            p[2] = ((p[2] as u16 * 3) / 10) as u8;
            p[3] = 255;
        }
    }

    let mut cur_x = pad_x as i32;
    let cur_y = pad_y as i32;
    let iw = img.width() as i32;
    let ih = img.height() as i32;

    for ch in text.chars() {
        let glyph = glyph_5x7(ch.to_ascii_uppercase());
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits & (1 << (4 - col))) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = cur_x + (col * scale + sx) as i32;
                            let py = cur_y + (row * scale + sy) as i32;
                            if px >= 0 && py >= 0 && px < iw && py < ih {
                                img.put_pixel(px as u32, py as u32, Rgba([245, 248, 255, 255]));
                            }
                        }
                    }
                }
            }
        }
        cur_x += char_w as i32;
        if cur_x >= iw {
            break;
        }
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        ':' => [0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        ',' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100, 0b01000],
        '%' => [0b11001, 0b11010, 0b00010, 0b00100, 0b01000, 0b01011, 0b10011],
        '#' => [0b01010, 0b11111, 0b01010, 0b01010, 0b11111, 0b01010, 0b00000],
        '(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        ')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        _ => [0; 7],
    }
}
