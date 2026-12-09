use crate::config::{Config, DetectionConfig, NormRect, SourceMode};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::Path;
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

pub struct MotionDetector {
    width: usize,
    height: usize,
    bg: Vec<f32>,
    initialized: bool,
    warmup_remaining: u32,
    zone_hits: Vec<u32>,
    outside_mask: Vec<bool>,
    cached_zones: Vec<NormRect>,
    pixel_zones: Vec<(usize, usize, usize, usize)>,
}

impl MotionDetector {
    pub fn new(width: usize, height: usize, zones: &[NormRect]) -> Self {
        let mut det = Self {
            width,
            height,
            bg: vec![0.0; width * height],
            initialized: false,
            warmup_remaining: 8,
            zone_hits: Vec::new(),
            outside_mask: Vec::new(),
            cached_zones: Vec::new(),
            pixel_zones: Vec::new(),
        };
        det.rebuild_zone_cache(zones);
        det
    }

    pub fn rebuild_zone_cache(&mut self, zones: &[NormRect]) {
        if self.cached_zones == zones && !self.outside_mask.is_empty() {
            return;
        }
        self.cached_zones = zones.to_vec();
        self.zone_hits = vec![0; zones.len()];
        self.pixel_zones.clear();
        self.outside_mask = vec![true; self.width * self.height];

        for z in zones {
            let (px, py, pw, ph) = z.to_pixel_rect(self.width as u32, self.height as u32);
            let x0 = px as usize;
            let y0 = py as usize;
            let x1 = (x0 + pw as usize).min(self.width);
            let y1 = (y0 + ph as usize).min(self.height);
            self.pixel_zones.push((x0, y0, x1, y1));
            for y in y0..y1 {
                let row = y * self.width;
                for x in x0..x1 {
                    self.outside_mask[row + x] = false;
                }
            }
        }
    }

    pub fn evaluate_frame(&mut self, frame: &[u8], cfg: &DetectionConfig) -> DetectionOutcome {
        let total = self.width * self.height;
        assert_eq!(frame.len(), total, "Frame length mismatch");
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

        // 1. Sample OUTSIDE all zones (2x2 stride) to detect lightning / headlights / IR switch.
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
            let alpha = if global_flash {
                0.35_f32
            } else {
                0.25_f32
            };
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

        // 2. Evaluate each target zone with 4-neighbor spatial support (rejects isolated 1px noise/rain specks).
        let mut active_zones = Vec::new();
        let mut zone_active_flags = vec![false; self.pixel_zones.len()];

        for (zi, &(x0, y0, x1, y1)) in self.pixel_zones.iter().enumerate() {
            let area = (x1.saturating_sub(x0)) * (y1.saturating_sub(y0));
            if area == 0 {
                continue;
            }
            let mut changed = 0usize;
            for y in y0..y1 {
                let row = y * self.width;
                for x in x0..x1 {
                    let idx = row + x;
                    let diff = (frame[idx] as f32 - self.bg[idx]).abs();
                    if diff > thresh && self.has_neighbor_support(frame, x, y, neighbor_thresh) {
                        changed += 1;
                    }
                }
            }
            let ratio = changed as f32 / area as f32;
            if ratio >= cfg.min_changed_ratio {
                self.zone_hits[zi] = self.zone_hits[zi].saturating_add(1);
                zone_active_flags[zi] = true;
                if self.zone_hits[zi] >= cfg.min_consecutive_hits.max(1) {
                    active_zones.push(zi);
                }
            } else {
                self.zone_hits[zi] = 0;
            }
        }

        // 3. Adapt background slowly; freeze/slow down even more inside active zones.
        let base_alpha = cfg.bg_alpha.clamp(0.001, 0.5);
        for i in 0..total {
            let alpha = if self.outside_mask[i] {
                base_alpha
            } else {
                // Inside a zone: check if any zone containing it is currently active
                let y = i / self.width;
                let x = i % self.width;
                let mut is_active = false;
                for (zi, &(x0, y0, x1, y1)) in self.pixel_zones.iter().enumerate() {
                    if zone_active_flags[zi] && x >= x0 && x < x1 && y >= y0 && y < y1 {
                        is_active = true;
                        break;
                    }
                }
                if is_active {
                    base_alpha * 0.08
                } else {
                    base_alpha
                }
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
        let mut count = 0u8;
        if x > 0 {
            let idx = y * self.width + (x - 1);
            if (frame[idx] as f32 - self.bg[idx]).abs() > nthresh {
                count += 1;
            }
        }
        if x + 1 < self.width {
            let idx = y * self.width + (x + 1);
            if (frame[idx] as f32 - self.bg[idx]).abs() > nthresh {
                count += 1;
            }
        }
        if y > 0 {
            let idx = (y - 1) * self.width + x;
            if (frame[idx] as f32 - self.bg[idx]).abs() > nthresh {
                count += 1;
            }
        }
        if y + 1 < self.height {
            let idx = (y + 1) * self.width + x;
            if (frame[idx] as f32 - self.bg[idx]).abs() > nthresh {
                count += 1;
            }
        }
        count >= 1
    }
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
                "tcp".into(),
                "-timeout".into(),
                timeout_us.to_string(),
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
                "tcp".into(),
                "-timeout".into(),
                timeout_us,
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

pub fn capture_snapshot_png(
    ffmpeg_path: &str,
    cfg: &Config,
    out_path: &Path,
) -> Result<(u32, u32), String> {
    if let Some(parent) = out_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let timeout_us = (cfg.stream.stream_timeout_seconds.max(3) * 1_000_000).to_string();
    let mut args = vec!["-y".into(), "-hide_banner".into(), "-loglevel".into(), "error".into()];
    // For snapshot of a video file, don't loop or throttle at -re.
    match cfg.stream.mode {
        SourceMode::VideoFile => {
            let path = cfg.stream.video_file_path.trim();
            if path.is_empty() {
                return Err("Video file path is empty".into());
            }
            args.extend(["-i".into(), path.to_string()]);
        }
        _ => {
            args.extend(build_ffmpeg_input_args(cfg, &timeout_us, true)?);
        }
    }
    args.extend([
        "-frames:v".into(),
        "1".into(),
        "-update".into(),
        "1".into(),
        out_path.to_str().unwrap_or("snapshot.png").to_string(),
    ]);

    let out = Command::new(ffmpeg_path)
        .creation_flags(CREATE_NO_WINDOW)
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("Failed launching ffmpeg for snapshot: {e}"))?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("Snapshot failed: {}", err.trim()));
    }

    let img = image::open(out_path).map_err(|e| format!("Invalid snapshot image: {e}"))?;
    Ok((img.width(), img.height()))
}

pub struct WatcherControl {
    pub paused: Arc<AtomicBool>,
    pub yield_for_popup: Arc<AtomicBool>,
    pub stop: Arc<AtomicBool>,
    pub reload: Arc<AtomicBool>,
    pub config: Arc<Mutex<Config>>,
}

pub fn spawn_watcher(ctrl: Arc<WatcherControl>, tx: Sender<WatcherEvent>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut backoff_secs = 1u64;
        let mut consecutive_failures = 0u32;
        let mut notified_outage = false;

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
            if ctrl.yield_for_popup.load(Ordering::Relaxed) {
                while ctrl.yield_for_popup.load(Ordering::Relaxed)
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

            let _ = tx.send(WatcherEvent::Status("Connecting to video source...".into()));
            let (width, height) = match probe_source_resolution(&ffprobe, &cfg, false) {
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

            let input_args = match build_ffmpeg_input_args(&cfg, &timeout_us, false) {
                Ok(a) => a,
                Err(e) => {
                    let _ = tx.send(WatcherEvent::Status(e));
                    wait_or_signal(&ctrl, Duration::from_secs(2));
                    continue;
                }
            };

            let fps = cfg.detection.check_fps.clamp(1, 30);
            let vf = format!("fps={fps},format=gray");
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
            let mut frame = vec![0u8; (width * height) as usize];
            let mut detector = MotionDetector::new(width as usize, height as usize, &cfg.detection.zones);
            let mut got_frame = false;

            while !ctrl.stop.load(Ordering::Relaxed)
                && !ctrl.paused.load(Ordering::Relaxed)
                && !ctrl.yield_for_popup.load(Ordering::Relaxed)
                && !ctrl.reload.load(Ordering::Relaxed)
            {
                if stdout.read_exact(&mut frame).is_err() {
                    break;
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
                let outcome = detector.evaluate_frame(&frame, &live_cfg);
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
                && !ctrl.yield_for_popup.load(Ordering::Relaxed)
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
            || ctrl.yield_for_popup.load(Ordering::Relaxed)
        {
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg() -> DetectionConfig {
        DetectionConfig {
            check_fps: 10,
            pixel_diff_threshold: 20,
            min_changed_ratio: 0.15,
            min_consecutive_hits: 2,
            global_flash_threshold: 0.30,
            bg_alpha: 0.05,
            zones: vec![NormRect {
                x: 0.1,
                y: 0.1,
                w: 0.2,
                h: 0.2,
            }],
        }
    }

    #[test]
    fn requires_consecutive_hits_and_ignores_single_frame_rain_speck() {
        let cfg = test_cfg();
        let w = 100usize;
        let h = 100usize;
        let mut det = MotionDetector::new(w, h, &cfg.zones);
        let dark = vec![40u8; w * h];

        // Init + warmup (9 frames)
        for _ in 0..10 {
            let out = det.evaluate_frame(&dark, &cfg);
            assert!(!out.triggered);
        }

        // Single-frame change inside zone -> should NOT trigger (min_consecutive_hits = 2)
        let mut hand = dark.clone();
        for y in 12..28 {
            for x in 12..28 {
                hand[y * w + x] = 200;
            }
        }
        let out1 = det.evaluate_frame(&hand, &cfg);
        assert!(!out1.triggered);

        // Next frame returns to normal (like a 1-frame rain streak) -> resets
        let out_reset = det.evaluate_frame(&dark, &cfg);
        assert!(!out_reset.triggered);

        // Two consecutive frames inside zone -> triggers!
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

        // Lightning lights up the ENTIRE frame for 3 frames
        let bright = vec![230u8; w * h];
        for _ in 0..3 {
            let out = det.evaluate_frame(&bright, &cfg);
            assert!(out.global_flash);
            assert!(!out.triggered);
        }
    }
}
