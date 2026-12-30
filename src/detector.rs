use crate::config::{Config, DetectionConfig, QuadZone, RtspMode, SourceMode, ViewTransform};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub enum WatcherEvent {
    Motion { active_zones: Vec<usize> },
    Status(String),
    DisconnectedAlert(String),
    Reconnected,
}

#[derive(Debug, Clone)]
pub struct DetectionOutcome {
    pub triggered: bool,
    pub active_zones: Vec<usize>,
    #[allow(dead_code)]
    pub global_flash: bool,
}

#[derive(Clone)]
pub struct YuvFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

pub type SharedYuvFrame = Arc<Mutex<Option<YuvFrame>>>;

pub struct MotionDetector {
    width: usize,
    height: usize,
    bg: Vec<f32>,
    initialized: bool,
    warmup_remaining: u32,
    zone_hits: Vec<u32>,
    outside_mask: Vec<bool>,
    pixel_active: Vec<bool>,
    cached_zones: Vec<QuadZone>,
    zone_pixels: Vec<Vec<(usize, usize)>>,
}

impl MotionDetector {
    pub fn new(width: usize, height: usize, zones: &[QuadZone]) -> Self {
        let mut det = Self {
            width,
            height,
            bg: vec![0.0; width * height],
            initialized: false,
            warmup_remaining: 8,
            zone_hits: Vec::new(),
            outside_mask: Vec::new(),
            pixel_active: vec![false; width * height],
            cached_zones: Vec::new(),
            zone_pixels: Vec::new(),
        };
        det.rebuild_zone_cache(zones);
        det
    }

    pub fn rebuild_zone_cache(&mut self, zones: &[QuadZone]) {
        if self.cached_zones == zones && !self.outside_mask.is_empty() {
            return;
        }
        self.cached_zones = zones.to_vec();
        self.zone_hits = vec![0; zones.len()];
        self.zone_pixels.clear();
        self.outside_mask = vec![true; self.width * self.height];

        let fw = self.width.max(1) as f32;
        let fh = self.height.max(1) as f32;

        for z in zones {
            let mut sanitized = *z;
            sanitized.sanitize();
            let bbox = sanitized.bounding_box();
            let (px, py, pw, ph) = bbox.to_pixel_rect(self.width as u32, self.height as u32);
            let x0 = px as usize;
            let y0 = py as usize;
            let x1 = (x0 + pw as usize).min(self.width);
            let y1 = (y0 + ph as usize).min(self.height);

            let mut coords = Vec::new();
            for y in y0..y1 {
                let ny = (y as f32 + 0.5) / fh;
                let row = y * self.width;
                for x in x0..x1 {
                    let nx = (x as f32 + 0.5) / fw;
                    if sanitized.contains_norm(nx, ny) {
                        self.outside_mask[row + x] = false;
                        coords.push((x, y));
                    }
                }
            }
            self.zone_pixels.push(coords);
        }
    }

    pub fn evaluate_frame(&mut self, y_plane: &[u8], cfg: &DetectionConfig) -> DetectionOutcome {
        let total = self.width * self.height;
        assert!(y_plane.len() >= total, "Y plane length mismatch");
        let frame = &y_plane[..total];
        self.rebuild_zone_cache(&cfg.zones);

        if !self.initialized {
            for (i, &px) in frame.iter().enumerate() {
                self.bg[i] = px as f32;
            }
            self.initialized = true;
            return DetectionOutcome {
                triggered: false,
                active_zones: Vec::new(),
                global_flash: false,
            };
        }

        let thresh = cfg.pixel_diff_threshold.max(1) as f32;
        let neighbor_thresh = (thresh * 0.65).max(1.0);

        // 1. Sample OUTSIDE all quadrilateral zones (2x2 stride) to catch lightning / headlights / IR switch.
        let mut outside_samples: usize = 0;
        let mut outside_changed: usize = 0;
        for y in (0..self.height).step_by(2) {
            let row = y * self.width;
            for x in (0..self.width).step_by(2) {
                let idx = row + x;
                if self.outside_mask[idx] {
                    outside_samples += 1;
                    if (frame[idx] as f32 - self.bg[idx]).abs() > thresh {
                        outside_changed += 1;
                    }
                }
            }
        }
        let outside_changed_ratio = if outside_samples > 0 {
            outside_changed as f32 / outside_samples as f32
        } else {
            0.0
        };
        let global_flash = outside_samples > 0 && outside_changed_ratio >= cfg.global_flash_threshold;

        if self.warmup_remaining > 0 || global_flash {
            if self.warmup_remaining > 0 {
                self.warmup_remaining -= 1;
            }
            let alpha = if global_flash { 0.35_f32 } else { 0.25_f32 };
            for i in 0..total {
                self.bg[i] += alpha * (frame[i] as f32 - self.bg[i]);
            }
            self.zone_hits.fill(0);
            return DetectionOutcome {
                triggered: false,
                active_zones: Vec::new(),
                global_flash,
            };
        }

        // 2. Evaluate each precomputed quadrilateral pixel list with 4-neighbor spatial support.
        let mut active_zones = Vec::new();
        self.pixel_active.fill(false);

        for (zi, coords) in self.zone_pixels.iter().enumerate() {
            let area = coords.len();
            if area == 0 {
                continue;
            }
            let mut changed = 0usize;
            for &(x, y) in coords {
                let idx = y * self.width + x;
                let diff = (frame[idx] as f32 - self.bg[idx]).abs();
                if diff > thresh && self.has_neighbor_support(frame, x, y, neighbor_thresh) {
                    changed += 1;
                }
            }
            let ratio = changed as f32 / area as f32;
            if ratio >= cfg.min_changed_ratio {
                self.zone_hits[zi] = self.zone_hits[zi].saturating_add(1);
                for &(x, y) in coords {
                    self.pixel_active[y * self.width + x] = true;
                }
                if self.zone_hits[zi] >= cfg.min_consecutive_hits.max(1) {
                    active_zones.push(zi);
                }
            } else {
                self.zone_hits[zi] = 0;
            }
        }

        // 3. Adapt background slowly; slow down further inside active zones so lingering people don't fade out.
        let base_alpha = cfg.bg_alpha.clamp(0.001, 0.5);
        for i in 0..total {
            let alpha = if self.pixel_active[i] {
                base_alpha * 0.08
            } else {
                base_alpha
            };
            self.bg[i] += alpha * (frame[i] as f32 - self.bg[i]);
        }

        DetectionOutcome {
            triggered: !active_zones.is_empty(),
            active_zones,
            global_flash: false,
        }
    }

    #[inline]
    fn has_neighbor_support(&self, frame: &[u8], x: usize, y: usize, nthresh: f32) -> bool {
        if x > 0 && (frame[y * self.width + (x - 1)] as f32 - self.bg[y * self.width + (x - 1)]).abs() > nthresh {
            return true;
        }
        if x + 1 < self.width && (frame[y * self.width + (x + 1)] as f32 - self.bg[y * self.width + (x + 1)]).abs() > nthresh {
            return true;
        }
        if y > 0 && (frame[(y - 1) * self.width + x] as f32 - self.bg[(y - 1) * self.width + x]).abs() > nthresh {
            return true;
        }
        if y + 1 < self.height && (frame[(y + 1) * self.width + x] as f32 - self.bg[(y + 1) * self.width + x]).abs() > nthresh {
            return true;
        }
        false
    }
}

/// Converts a YUV420p frame using cover-fill (zero black bars at any window aspect ratio)
/// and optional free rotation (`view.rotation_deg`) to top-down BGRA bytes.
pub fn yuv420_to_bgra_cover(
    yuv: &YuvFrame,
    view: &ViewTransform,
    out_w: u32,
    out_h: u32,
) -> Vec<u8> {
    let ow = out_w.max(2) as usize;
    let oh = out_h.max(2) as usize;
    let mut bgra = vec![20u8; ow * oh * 4];
    for px in bgra.chunks_exact_mut(4) {
        px[0] = 20;
        px[1] = 20;
        px[2] = 20;
        px[3] = 255;
    }

    let sw = yuv.width as usize;
    let sh = yuv.height as usize;
    if sw < 2 || sh < 2 || yuv.data.len() < sw * sh + (sw / 2) * (sh / 2) * 2 {
        return bgra;
    }

    let y_plane = &yuv.data[..sw * sh];
    let u_len = (sw / 2) * (sh / 2);
    let u_plane = &yuv.data[sw * sh..sw * sh + u_len];
    let v_plane = &yuv.data[sw * sh + u_len..sw * sh + 2 * u_len];

    if view.rotation_deg.abs() >= 0.05 {
        let theta = view.rotation_deg.to_radians();
        let cos_t = theta.cos();
        let sin_t = theta.sin();
        let dw_f = ow as f32;
        let dh_f = oh as f32;
        let sw_f = sw as f32;
        let sh_f = sh as f32;

        // Rotated window bounding box in source-aligned coordinates (guarantees zero black bars at zoom = 1.0).
        let rot_bw = dw_f * cos_t.abs() + dh_f * sin_t.abs();
        let rot_bh = dw_f * sin_t.abs() + dh_f * cos_t.abs();
        let base_scale = (sw_f / rot_bw).min(sh_f / rot_bh);
        let z = view.zoom.clamp(1.0, 12.0);
        let inv_scale = base_scale / z;

        let half_bw = rot_bw * inv_scale * 0.5;
        let half_bh = rot_bh * inv_scale * 0.5;
        let cx_px = (view.center_x * sw_f).clamp(half_bw, (sw_f - half_bw).max(half_bw));
        let cy_px = (view.center_y * sh_f).clamp(half_bh, (sh_f - half_bh).max(half_bh));

        let half_dw = dw_f * 0.5;
        let half_dh = dh_f * 0.5;
        let max_sx = (sw - 1) as i32;
        let max_sy = (sh - 1) as i32;

        for dy in 0..oh {
            let py = dy as f32 - half_dh;
            let dst_row = dy * ow;
            for dx in 0..ow {
                let px = dx as f32 - half_dw;
                // Inverse rotation maps destination pixel -> source pixel.
                let rx = px * cos_t + py * sin_t;
                let ry = -px * sin_t + py * cos_t;
                let sx_f = cx_px + rx * inv_scale;
                let sy_f = cy_px + ry * inv_scale;

                let sx = (sx_f.round() as i32).clamp(0, max_sx) as usize;
                let sy = (sy_f.round() as i32).clamp(0, max_sy) as usize;
                let y_val = y_plane[sy * sw + sx] as i32;
                let uv_idx = (sy / 2) * (sw / 2) + (sx / 2);
                let u_val = u_plane[uv_idx] as i32 - 128;
                let v_val = v_plane[uv_idx] as i32 - 128;

                let c = y_val - 16;
                let r = ((298 * c + 409 * v_val + 128) >> 8).clamp(0, 255) as u8;
                let g = ((298 * c - 100 * u_val - 208 * v_val + 128) >> 8).clamp(0, 255) as u8;
                let b = ((298 * c + 516 * u_val + 128) >> 8).clamp(0, 255) as u8;

                let dst = (dst_row + dx) * 4;
                bgra[dst] = b;
                bgra[dst + 1] = g;
                bgra[dst + 2] = r;
                bgra[dst + 3] = 255;
            }
        }
        return bgra;
    }

    let crop = view.cover_crop_rect(yuv.width, yuv.height, out_w, out_h);
    let (px, py, pw, ph) = crop.to_pixel_rect(yuv.width, yuv.height);
    let cx = px as usize;
    let cy = py as usize;
    let cw = pw as usize;
    let ch = ph as usize;

    for dy in 0..oh {
        let sy = (cy + (dy * ch) / oh).min(sh - 1);
        let dst_row = dy * ow;
        let y_row = sy * sw;
        let uv_row = (sy / 2) * (sw / 2);

        for dx in 0..ow {
            let sx = (cx + (dx * cw) / ow).min(sw - 1);
            let y_val = y_plane[y_row + sx] as i32;
            let uv_idx = uv_row + (sx / 2);
            let u_val = u_plane[uv_idx] as i32 - 128;
            let v_val = v_plane[uv_idx] as i32 - 128;

            let c = y_val - 16;
            let r = ((298 * c + 409 * v_val + 128) >> 8).clamp(0, 255) as u8;
            let g = ((298 * c - 100 * u_val - 208 * v_val + 128) >> 8).clamp(0, 255) as u8;
            let b = ((298 * c + 516 * u_val + 128) >> 8).clamp(0, 255) as u8;

            let dst = (dst_row + dx) * 4;
            bgra[dst] = b;
            bgra[dst + 1] = g;
            bgra[dst + 2] = r;
            bgra[dst + 3] = 255;
        }
    }

    bgra
}

pub fn yuv420_to_rgba(yuv: &YuvFrame) -> Vec<u8> {
    let sw = yuv.width as usize;
    let sh = yuv.height as usize;
    let mut rgba = vec![255u8; sw * sh * 4];
    if sw < 2 || sh < 2 || yuv.data.len() < sw * sh + (sw / 2) * (sh / 2) * 2 {
        return rgba;
    }
    let y_plane = &yuv.data[..sw * sh];
    let u_len = (sw / 2) * (sh / 2);
    let u_plane = &yuv.data[sw * sh..sw * sh + u_len];
    let v_plane = &yuv.data[sw * sh + u_len..sw * sh + 2 * u_len];

    for sy in 0..sh {
        let y_row = sy * sw;
        let uv_row = (sy / 2) * (sw / 2);
        for sx in 0..sw {
            let y_val = y_plane[y_row + sx] as i32;
            let uv_idx = uv_row + (sx / 2);
            let u_val = u_plane[uv_idx] as i32 - 128;
            let v_val = v_plane[uv_idx] as i32 - 128;
            let c = y_val - 16;
            let r = ((298 * c + 409 * v_val + 128) >> 8).clamp(0, 255) as u8;
            let g = ((298 * c - 100 * u_val - 208 * v_val + 128) >> 8).clamp(0, 255) as u8;
            let b = ((298 * c + 516 * u_val + 128) >> 8).clamp(0, 255) as u8;
            let dst = (y_row + sx) * 4;
            rgba[dst] = r;
            rgba[dst + 1] = g;
            rgba[dst + 2] = b;
            rgba[dst + 3] = 255;
        }
    }
    rgba
}

pub fn list_dshow_video_devices(ffmpeg_path: &str) -> Vec<String> {
    let Ok(out) = Command::new(ffmpeg_path)
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stderr);
    let mut devices = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.contains("(audio)") || trimmed.contains("Alternative name") {
            continue;
        }
        if !(trimmed.contains("(video)") || trimmed.contains("(none)")) {
            continue;
        }
        if let Some(start) = trimmed.find('"') {
            if let Some(end_rel) = trimmed[start + 1..].find('"') {
                let name = trimmed[start + 1..start + 1 + end_rel].trim().to_string();
                if !name.is_empty() && !devices.contains(&name) {
                    devices.push(name);
                }
            }
        }
    }
    devices
}

pub fn build_ffmpeg_input_args(
    cfg: &Config,
    timeout_us: &str,
    prefer_main: bool,
) -> Result<Vec<String>, String> {
    match cfg.stream.mode {
        SourceMode::Rtsp => {
            let url = if prefer_main && !cfg.stream.rtsp_main_url.trim().is_empty() {
                cfg.stream.rtsp_main_url.trim()
            } else {
                cfg.stream.rtsp_sub_url.trim()
            };
            if url.is_empty() {
                return Err("RTSP URL is empty".into());
            }
            Ok(vec![
                "-rtsp_transport".into(),
                cfg.stream.rtsp_transport.as_ffmpeg_arg().to_string(),
                "-timeout".into(),
                timeout_us.to_string(),
                "-analyzeduration".into(),
                "3000000".into(),
                "-probesize".into(),
                "2000000".into(),
                "-fflags".into(),
                "nobuffer".into(),
                "-flags".into(),
                "low_delay".into(),
                "-i".into(),
                url.to_string(),
            ])
        }
        SourceMode::Webcam => {
            let dev = cfg.stream.webcam_device.trim();
            if dev.is_empty() {
                return Err("Webcam device is empty".into());
            }
            Ok(vec![
                "-f".into(),
                "dshow".into(),
                "-fflags".into(),
                "nobuffer".into(),
                "-flags".into(),
                "low_delay".into(),
                "-i".into(),
                format!("video={dev}"),
            ])
        }
        SourceMode::VideoFile => {
            let path = cfg.stream.video_file_path.trim();
            if path.is_empty() {
                return Err("Video file path is empty".into());
            }
            Ok(vec![
                "-re".into(),
                "-stream_loop".into(),
                "-1".into(),
                "-i".into(),
                path.to_string(),
            ])
        }
    }
}

pub fn probe_source_resolution(
    ffprobe_path: &str,
    cfg: &Config,
    prefer_main: bool,
) -> Result<(u32, u32), String> {
    let timeout_us = (cfg.stream.stream_timeout_seconds.max(3) * 1_000_000).to_string();
    let mut args: Vec<String> = vec!["-v".into(), "error".into()];
    match cfg.stream.mode {
        SourceMode::Rtsp => {
            let url = if prefer_main && !cfg.stream.rtsp_main_url.trim().is_empty() {
                cfg.stream.rtsp_main_url.trim()
            } else {
                cfg.stream.rtsp_sub_url.trim()
            };
            if url.is_empty() {
                return Err("RTSP URL is empty".into());
            }
            args.extend([
                "-rtsp_transport".into(),
                cfg.stream.rtsp_transport.as_ffmpeg_arg().to_string(),
                "-timeout".into(),
                timeout_us,
                "-analyzeduration".into(),
                "3000000".into(),
                "-probesize".into(),
                "2000000".into(),
                "-select_streams".into(),
                "v:0".into(),
                "-show_entries".into(),
                "stream=width,height".into(),
                "-of".into(),
                "csv=s=x:p=0".into(),
                url.to_string(),
            ]);
        }
        SourceMode::Webcam => {
            let dev = cfg.stream.webcam_device.trim();
            if dev.is_empty() {
                return Err("Webcam device is empty".into());
            }
            args.extend([
                "-f".into(),
                "dshow".into(),
                "-select_streams".into(),
                "v:0".into(),
                "-show_entries".into(),
                "stream=width,height".into(),
                "-of".into(),
                "csv=s=x:p=0".into(),
                "-i".into(),
                format!("video={dev}"),
            ]);
        }
        SourceMode::VideoFile => {
            let path = cfg.stream.video_file_path.trim();
            if path.is_empty() {
                return Err("Video file path is empty".into());
            }
            args.extend([
                "-select_streams".into(),
                "v:0".into(),
                "-show_entries".into(),
                "stream=width,height".into(),
                "-of".into(),
                "csv=s=x:p=0".into(),
                path.to_string(),
            ]);
        }
    }

    let out = Command::new(ffprobe_path)
        .creation_flags(CREATE_NO_WINDOW)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("Failed running ffprobe: {e}"))?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("ffprobe failed: {}", err.trim()));
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next().unwrap_or("").trim();
    let mut parts = line.split('x');
    let w: u32 = parts
        .next()
        .and_then(|s| s.trim().parse().ok())
        .ok_or_else(|| format!("Unexpected ffprobe width output: '{line}'"))?;
    let h: u32 = parts
        .next()
        .and_then(|s| s.trim().parse().ok())
        .ok_or_else(|| format!("Unexpected ffprobe height output: '{line}'"))?;
    Ok((w, h))
}

#[derive(Clone)]
pub struct RgbaFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct LivePreviewSession {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    handle: Option<thread::JoinHandle<()>>,
    pub latest_frame: Arc<Mutex<Option<RgbaFrame>>>,
    pub status: Arc<Mutex<String>>,
}

impl LivePreviewSession {
    pub fn start<F>(cfg: Config, on_frame: F) -> Self
    where
        F: Fn() + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let latest_frame: Arc<Mutex<Option<RgbaFrame>>> = Arc::new(Mutex::new(None));
        let status = Arc::new(Mutex::new("Connecting live preview...".to_string()));

        let stop_c = Arc::clone(&stop);
        let child_c = Arc::clone(&child);
        let frame_c = Arc::clone(&latest_frame);
        let status_c = Arc::clone(&status);

        let handle = thread::spawn(move || {
            // 1. Try instant zero-connection feed from daemon's RAM shared memory first!
            if let Some(shm) = crate::shm::ShmReader::open() {
                let mut last_seq = 0u64;
                let mut got_shm_frame = false;
                let start = std::time::Instant::now();
                while !stop_c.load(Ordering::Relaxed) {
                    if let Some(yuv) = shm.try_read_if_newer(last_seq) {
                        last_seq = yuv.seq;
                        if !got_shm_frame {
                            got_shm_frame = true;
                            *status_c.lock().unwrap() = "Live (shared)".into();
                        }
                        let rgba = yuv420_to_rgba(&yuv);
                        *frame_c.lock().unwrap() = Some(RgbaFrame {
                            seq: yuv.seq,
                            width: yuv.width,
                            height: yuv.height,
                            rgba,
                        });
                        on_frame();
                    } else if !got_shm_frame && start.elapsed() > Duration::from_millis(600) {
                        break;
                    } else {
                        thread::sleep(Duration::from_millis(16));
                    }
                }
                if got_shm_frame || stop_c.load(Ordering::Relaxed) {
                    return;
                }
            }

            // 2. Fallback: open ffmpeg directly (e.g. if daemon isn't streaming yet).
            let Some(ffmpeg) = cfg.resolve_ffmpeg() else {
                *status_c.lock().unwrap() = "ffmpeg.exe not found.".into();
                on_frame();
                return;
            };
            let Some(ffprobe) = cfg.resolve_ffprobe() else {
                *status_c.lock().unwrap() = "ffprobe.exe not found.".into();
                on_frame();
                return;
            };

            let use_webcam_yield = cfg.stream.mode == SourceMode::Webcam;
            if use_webcam_yield {
                crate::viewer::set_external_webcam_yield(true);
                thread::sleep(Duration::from_millis(240));
            }

            let prefer_main = cfg.stream.mode == SourceMode::Rtsp
                && !cfg.stream.rtsp_main_url.trim().is_empty();
            let (raw_w, raw_h) = match probe_source_resolution(&ffprobe, &cfg, prefer_main) {
                Ok(res) => res,
                Err(e) => {
                    *status_c.lock().unwrap() = format!("Preview probe failed: {e}");
                    if use_webcam_yield {
                        crate::viewer::set_external_webcam_yield(false);
                    }
                    on_frame();
                    return;
                }
            };

            // Cap preview texture width at 1280px so live Zone Editor drawing stays crisp and super responsive.
            let (w, h) = if raw_w > 1280 {
                let nh = ((raw_h as f32 * (1280.0 / raw_w as f32)).round() as u32) & !1;
                (1280u32, nh.max(2))
            } else {
                ((raw_w & !1).max(2), (raw_h & !1).max(2))
            };

            let timeout_us = (cfg.stream.stream_timeout_seconds.max(3) * 1_000_000).to_string();
            let Ok(input_args) = build_ffmpeg_input_args(&cfg, &timeout_us, prefer_main) else {
                *status_c.lock().unwrap() = "Input source is not configured.".into();
                if use_webcam_yield {
                    crate::viewer::set_external_webcam_yield(false);
                }
                on_frame();
                return;
            };

            let mut args = vec!["-hide_banner".into(), "-loglevel".into(), "error".into()];
            args.extend(input_args);
            args.extend([
                "-vf".into(),
                format!("fps=15,scale={w}:{h},format=rgba"),
                "-f".into(),
                "rawvideo".into(),
                "pipe:1".into(),
            ]);

            let spawned = Command::new(&ffmpeg)
                .creation_flags(CREATE_NO_WINDOW)
                .args(&args)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn();

            let Ok(mut proc_child) = spawned else {
                *status_c.lock().unwrap() = "Failed launching ffmpeg for preview.".into();
                if use_webcam_yield {
                    crate::viewer::set_external_webcam_yield(false);
                }
                on_frame();
                return;
            };

            let mut stdout = proc_child.stdout.take().expect("piped stdout");
            *child_c.lock().unwrap() = Some(proc_child);

            let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
            let mut seq = 0u64;
            while !stop_c.load(Ordering::Relaxed) {
                if stdout.read_exact(&mut buf).is_err() {
                    break;
                }
                seq += 1;
                if seq == 1 {
                    *status_c.lock().unwrap() = format!("Live ({raw_w}x{raw_h})");
                }
                *frame_c.lock().unwrap() = Some(RgbaFrame {
                    seq,
                    width: w,
                    height: h,
                    rgba: buf.clone(),
                });
                on_frame();
            }

            if let Some(mut ch) = child_c.lock().unwrap().take() {
                let _ = ch.kill();
                let _ = ch.wait();
            }
            if use_webcam_yield {
                crate::viewer::set_external_webcam_yield(false);
            }
        });

        Self {
            stop,
            child,
            handle: Some(handle),
            latest_frame,
            status,
        }
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(mut ch) = self.child.lock().unwrap().take() {
            let _ = ch.kill();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for LivePreviewSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(mut ch) = self.child.lock().unwrap().take() {
            let _ = ch.kill();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub struct WatcherControl {
    pub paused: Arc<AtomicBool>,
    pub yield_for_external: Arc<AtomicBool>,
    pub stop: Arc<AtomicBool>,
    pub reload: Arc<AtomicBool>,
    pub config: Arc<Mutex<Config>>,
    pub latest_yuv: SharedYuvFrame,
}

pub fn spawn_watcher(ctrl: Arc<WatcherControl>, tx: Sender<WatcherEvent>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut backoff_secs = 1u64;
        let mut consecutive_failures = 0u32;
        let mut notified_outage = false;
        let mut seq_counter = 0u64;
        let mut shm_writer = crate::shm::ShmWriter::create();

        while !ctrl.stop.load(Ordering::Relaxed) {
            if ctrl.paused.load(Ordering::Relaxed) {
                let _ = tx.send(WatcherEvent::Status("Paused".to_string()));
                while ctrl.paused.load(Ordering::Relaxed) && !ctrl.stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(250));
                }
                consecutive_failures = 0;
                notified_outage = false;
                backoff_secs = 1;
                continue;
            }
            if ctrl.yield_for_external.load(Ordering::Relaxed) {
                while ctrl.yield_for_external.load(Ordering::Relaxed)
                    && !ctrl.stop.load(Ordering::Relaxed)
                {
                    thread::sleep(Duration::from_millis(150));
                }
                continue;
            }

            let cfg = ctrl.config.lock().unwrap().clone();
            ctrl.reload.store(false, Ordering::Relaxed);

            if !cfg.stream.is_watcher_configured() {
                let _ = tx.send(WatcherEvent::Status("Waiting for source config (open Visual Picker)".into()));
                wait_or_signal(&ctrl, Duration::from_secs(2));
                continue;
            }
            if cfg.detection.zones.is_empty() {
                let _ = tx.send(WatcherEvent::Status("No detection zones configured".into()));
                wait_or_signal(&ctrl, Duration::from_secs(2));
                continue;
            }

            let Some(ffmpeg) = cfg.resolve_ffmpeg() else {
                let _ = tx.send(WatcherEvent::Status("ffmpeg.exe not found".into()));
                wait_or_signal(&ctrl, Duration::from_secs(3));
                continue;
            };
            let Some(ffprobe) = cfg.resolve_ffprobe() else {
                let _ = tx.send(WatcherEvent::Status("ffprobe.exe not found".into()));
                wait_or_signal(&ctrl, Duration::from_secs(3));
                continue;
            };

            let timeout_secs = cfg.stream.stream_timeout_seconds.max(3);
            let timeout_us = (timeout_secs * 1_000_000).to_string();
            let notify_after = cfg.stream.reconnect_notify_after.max(1);
            let prefer_main = cfg.stream.mode == SourceMode::Rtsp
                && cfg.stream.rtsp_mode == RtspMode::SingleMain;

            let _ = tx.send(WatcherEvent::Status("Connecting to video source...".into()));
            let (raw_w, raw_h) = match probe_source_resolution(&ffprobe, &cfg, prefer_main) {
                Ok(res) => res,
                Err(e) => {
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    let _ = tx.send(WatcherEvent::Status(format!(
                        "Reconnect {consecutive_failures}/{notify_after}: {e}"
                    )));
                    if consecutive_failures >= notify_after && !notified_outage {
                        notified_outage = true;
                        let _ = tx.send(WatcherEvent::DisconnectedAlert(format!(
                            "Video source unreachable after {consecutive_failures} attempts ({e}). Retrying in background."
                        )));
                    }
                    wait_or_signal(&ctrl, Duration::from_secs(backoff_secs));
                    backoff_secs = (backoff_secs * 2).min(15);
                    continue;
                }
            };

            // Ensure even dimensions for YUV420p
            let width = (raw_w & !1).max(2);
            let height = (raw_h & !1).max(2);

            let input_args = match build_ffmpeg_input_args(&cfg, &timeout_us, prefer_main) {
                Ok(a) => a,
                Err(e) => {
                    let _ = tx.send(WatcherEvent::Status(e));
                    wait_or_signal(&ctrl, Duration::from_secs(2));
                    continue;
                }
            };

            let fps = cfg.detection.check_fps.clamp(1, 30);
            let vf = format!("fps={fps},scale={width}:{height},format=yuv420p");
            let mut args = vec!["-hide_banner".into(), "-loglevel".into(), "error".into()];
            args.extend(input_args);
            args.extend([
                "-vf".into(),
                vf,
                "-f".into(),
                "rawvideo".into(),
                "pipe:1".into(),
            ]);

            let mut child: Child = match Command::new(&ffmpeg)
                .creation_flags(CREATE_NO_WINDOW)
                .args(&args)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(c) => c,
                Err(e) => {
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    let _ = tx.send(WatcherEvent::Status(format!("Failed spawning ffmpeg: {e}")));
                    if consecutive_failures >= notify_after && !notified_outage {
                        notified_outage = true;
                        let _ = tx.send(WatcherEvent::DisconnectedAlert(format!(
                            "Failed launching ffmpeg after {consecutive_failures} attempts: {e}"
                        )));
                    }
                    wait_or_signal(&ctrl, Duration::from_secs(backoff_secs));
                    backoff_secs = (backoff_secs * 2).min(15);
                    continue;
                }
            };

            let _ = tx.send(WatcherEvent::Status(format!(
                "Monitoring {}x{} @ {}fps ({} zones)",
                width,
                height,
                fps,
                cfg.detection.zones.len()
            )));

            let mut stdout = child.stdout.take().expect("piped stdout");
            let y_len = (width * height) as usize;
            let frame_len = y_len + (y_len / 2);
            let mut frame = vec![0u8; frame_len];
            let mut detector = MotionDetector::new(width as usize, height as usize, &cfg.detection.zones);
            let mut got_frame = false;

            while !ctrl.stop.load(Ordering::Relaxed)
                && !ctrl.paused.load(Ordering::Relaxed)
                && !ctrl.yield_for_external.load(Ordering::Relaxed)
                && !ctrl.reload.load(Ordering::Relaxed)
            {
                if stdout.read_exact(&mut frame).is_err() {
                    break;
                }
                seq_counter = seq_counter.wrapping_add(1);
                let yuv = YuvFrame {
                    seq: seq_counter,
                    width,
                    height,
                    data: frame.clone(),
                };
                if let Some(ref mut writer) = shm_writer {
                    writer.publish(&yuv);
                }
                {
                    let mut guard = ctrl.latest_yuv.lock().unwrap();
                    *guard = Some(yuv);
                }

                if !got_frame {
                    got_frame = true;
                    consecutive_failures = 0;
                    backoff_secs = 1;
                    if notified_outage {
                        notified_outage = false;
                        let _ = tx.send(WatcherEvent::Reconnected);
                    }
                }
                let live_cfg = ctrl.config.lock().unwrap().detection.clone();
                let outcome = detector.evaluate_frame(&frame[..y_len], &live_cfg);
                if outcome.triggered {
                    let _ = tx.send(WatcherEvent::Motion {
                        active_zones: outcome.active_zones,
                    });
                }
            }

            let _ = child.kill();
            let _ = child.wait();

            if !ctrl.stop.load(Ordering::Relaxed)
                && !ctrl.paused.load(Ordering::Relaxed)
                && !ctrl.yield_for_external.load(Ordering::Relaxed)
                && !ctrl.reload.load(Ordering::Relaxed)
            {
                consecutive_failures = consecutive_failures.saturating_add(1);
                let _ = tx.send(WatcherEvent::Status(format!(
                    "Stream dropped — reconnecting ({consecutive_failures}/{notify_after})..."
                )));
                if consecutive_failures >= notify_after && !notified_outage {
                    notified_outage = true;
                    let _ = tx.send(WatcherEvent::DisconnectedAlert(format!(
                        "Video source disconnected and failed {consecutive_failures} reconnect attempts. Retrying in background."
                    )));
                }
                wait_or_signal(&ctrl, Duration::from_secs(backoff_secs));
                backoff_secs = (backoff_secs * 2).min(15);
            }
        }
    })
}

fn wait_or_signal(ctrl: &WatcherControl, duration: Duration) {
    let steps = (duration.as_millis() / 200).max(1);
    for _ in 0..steps {
        if ctrl.stop.load(Ordering::Relaxed)
            || ctrl.reload.load(Ordering::Relaxed)
            || ctrl.paused.load(Ordering::Relaxed)
            || ctrl.yield_for_external.load(Ordering::Relaxed)
        {
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::NormPoint;

    fn test_cfg() -> DetectionConfig {
        DetectionConfig {
            check_fps: 10,
            pixel_diff_threshold: 20,
            min_changed_ratio: 0.15,
            min_consecutive_hits: 2,
            global_flash_threshold: 0.30,
            bg_alpha: 0.05,
            zones: vec![QuadZone::from_points_sanitized([
                NormPoint::clamped(0.1, 0.1),
                NormPoint::clamped(0.3, 0.1),
                NormPoint::clamped(0.3, 0.3),
                NormPoint::clamped(0.1, 0.3),
            ])],
        }
    }

    #[test]
    fn requires_consecutive_hits_and_ignores_single_frame_rain_speck() {
        let cfg = test_cfg();
        let w = 100usize;
        let h = 100usize;
        let mut det = MotionDetector::new(w, h, &cfg.zones);
        let dark = vec![40u8; w * h];

        for _ in 0..10 {
            let out = det.evaluate_frame(&dark, &cfg);
            assert!(!out.triggered);
        }

        let mut hand = dark.clone();
        for y in 12..28 {
            for x in 12..28 {
                hand[y * w + x] = 200;
            }
        }
        let out1 = det.evaluate_frame(&hand, &cfg);
        assert!(!out1.triggered);

        let out_reset = det.evaluate_frame(&dark, &cfg);
        assert!(!out_reset.triggered);

        assert!(!det.evaluate_frame(&hand, &cfg).triggered);
        let out2 = det.evaluate_frame(&hand, &cfg);
        assert!(out2.triggered);
        assert_eq!(out2.active_zones, vec![0]);
    }

    #[test]
    fn suppresses_global_lightning_flash() {
        let cfg = test_cfg();
        let w = 100usize;
        let h = 100usize;
        let mut det = MotionDetector::new(w, h, &cfg.zones);
        let dark = vec![40u8; w * h];

        for _ in 0..10 {
            det.evaluate_frame(&dark, &cfg);
        }

        let bright = vec![230u8; w * h];
        for _ in 0..3 {
            let out = det.evaluate_frame(&bright, &cfg);
            assert!(out.global_flash);
            assert!(!out.triggered);
        }
    }
}
