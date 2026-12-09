use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct NormRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl NormRect {
    pub fn normalized(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        let min_x = x0.min(x1).clamp(0.0, 1.0);
        let max_x = x0.max(x1).clamp(0.0, 1.0);
        let min_y = y0.min(y1).clamp(0.0, 1.0);
        let max_y = y0.max(y1).clamp(0.0, 1.0);
        Self {
            x: min_x,
            y: min_y,
            w: (max_x - min_x).clamp(0.0, 1.0 - min_x),
            h: (max_y - min_y).clamp(0.0, 1.0 - min_y),
        }
    }

    pub fn to_pixel_rect(self, frame_w: u32, frame_h: u32) -> (u32, u32, u32, u32) {
        let fw = frame_w.max(2) as f32;
        let fh = frame_h.max(2) as f32;
        let px = ((self.x.clamp(0.0, 1.0) * fw).round() as u32).min(frame_w - 2);
        let py = ((self.y.clamp(0.0, 1.0) * fh).round() as u32).min(frame_h - 2);
        let max_w = frame_w.saturating_sub(px).max(2);
        let max_h = frame_h.saturating_sub(py).max(2);
        let pw = ((self.w.clamp(0.0, 1.0) * fw).round() as u32).clamp(2, max_w);
        let ph = ((self.h.clamp(0.0, 1.0) * fh).round() as u32).clamp(2, max_h);
        (px, py, pw, ph)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PathsConfig {
    pub ffmpeg_path: String,
    pub mpv_path: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SourceMode {
    #[default]
    Rtsp,
    Webcam,
    VideoFile,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamConfig {
    pub mode: SourceMode,
    pub rtsp_sub_url: String,
    pub rtsp_main_url: String,
    pub webcam_device: String,
    pub video_file_path: String,
    pub main_resolution: Option<[u32; 2]>,
    pub stream_timeout_seconds: u64,
    pub reconnect_notify_after: u32,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            mode: SourceMode::Rtsp,
            rtsp_sub_url: String::new(),
            rtsp_main_url: String::new(),
            webcam_device: String::new(),
            video_file_path: String::new(),
            main_resolution: None,
            stream_timeout_seconds: 10,
            reconnect_notify_after: 3,
        }
    }
}

impl StreamConfig {
    pub fn is_watcher_configured(&self) -> bool {
        match self.mode {
            SourceMode::Rtsp => !self.rtsp_sub_url.trim().is_empty(),
            SourceMode::Webcam => !self.webcam_device.trim().is_empty(),
            SourceMode::VideoFile => !self.video_file_path.trim().is_empty(),
        }
    }

    pub fn is_popup_configured(&self) -> bool {
        match self.mode {
            SourceMode::Rtsp => !self.rtsp_main_url.trim().is_empty(),
            SourceMode::Webcam => !self.webcam_device.trim().is_empty(),
            SourceMode::VideoFile => !self.video_file_path.trim().is_empty(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DetectionConfig {
    pub check_fps: u32,
    pub pixel_diff_threshold: u8,
    pub min_changed_ratio: f32,
    pub min_consecutive_hits: u32,
    pub global_flash_threshold: f32,
    pub bg_alpha: f32,
    pub zones: Vec<NormRect>,
}

impl Default for DetectionConfig {
    fn default() -> Self {
        Self {
            check_fps: 10,
            pixel_diff_threshold: 24,
            min_changed_ratio: 0.045,
            min_consecutive_hits: 2,
            global_flash_threshold: 0.28,
            bg_alpha: 0.04,
            zones: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct ZoomConfig {
    pub video_zoom: f64,
    pub video_pan_x: f64,
    pub video_pan_y: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PopupConfig {
    pub duration_seconds: u64,
    pub extend_on_motion: bool,
    pub cooldown_seconds: u64,
    pub click_through: bool,
    pub hwdec: String,
    pub popup_crop: Option<NormRect>,
    pub geometry: Option<WindowGeometry>,
    pub zoom: ZoomConfig,
}

impl Default for PopupConfig {
    fn default() -> Self {
        Self {
            duration_seconds: 12,
            extend_on_motion: true,
            cooldown_seconds: 2,
            click_through: true,
            hwdec: "auto".to_string(),
            popup_crop: None,
            geometry: None,
            zoom: ZoomConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub paths: PathsConfig,
    pub stream: StreamConfig,
    pub detection: DetectionConfig,
    pub popup: PopupConfig,
}

impl Config {
    pub fn app_dir() -> PathBuf {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                return parent.to_path_buf();
            }
        }
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    }

    pub fn config_path() -> PathBuf {
        let cwd_cfg = std::env::current_dir()
            .ok()
            .map(|d| d.join("config.toml"));
        let exe_cfg = Self::app_dir().join("config.toml");

        if exe_cfg.exists() {
            return exe_cfg;
        }
        if let Some(ref c) = cwd_cfg {
            if c.exists() {
                return c.clone();
            }
        }
        // When running via `cargo run` from project root, prefer project root if Cargo.toml is there.
        if let Ok(cwd) = std::env::current_dir() {
            if cwd.join("Cargo.toml").exists() {
                return cwd.join("config.toml");
            }
        }
        exe_cfg
    }

    pub fn load_or_create_default() -> (Self, PathBuf) {
        let path = Self::config_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(cfg) = toml::from_str::<Config>(&raw) {
                return (cfg, path);
            }
        }
        let mut cfg = Config::default();
        if let Some(ff) = discover_binary("ffmpeg.exe", &common_ffmpeg_candidates()) {
            cfg.paths.ffmpeg_path = ff;
        }
        if let Some(mpv) = discover_binary("mpv.exe", &common_mpv_candidates()) {
            cfg.paths.mpv_path = mpv;
        }
        let _ = cfg.save_to(&path);
        (cfg, path)
    }

    pub fn load_from(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|e| format!("Failed reading config: {e}"))?;
        toml::from_str::<Config>(&raw).map_err(|e| format!("Invalid config.toml: {e}"))
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let body = toml::to_string_pretty(self).map_err(|e| format!("Serialize error: {e}"))?;
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(path, body).map_err(|e| format!("Write error: {e}"))
    }

    pub fn resolve_ffmpeg(&self) -> Option<String> {
        let trimmed = self.paths.ffmpeg_path.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
        discover_binary("ffmpeg.exe", &common_ffmpeg_candidates())
    }

    pub fn resolve_ffprobe(&self) -> Option<String> {
        if let Some(ffmpeg) = self.resolve_ffmpeg() {
            let p = PathBuf::from(&ffmpeg);
            if let Some(parent) = p.parent() {
                let candidate = parent.join("ffprobe.exe");
                if candidate.exists() {
                    return Some(candidate.to_string_lossy().to_string());
                }
            }
        }
        discover_binary("ffprobe.exe", &[])
    }

    pub fn resolve_mpv(&self) -> Option<String> {
        let trimmed = self.paths.mpv_path.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
        discover_binary("mpv.exe", &common_mpv_candidates())
    }
}

pub fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

fn discover_binary(exe_name: &str, extra_candidates: &[PathBuf]) -> Option<String> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().to_string());
            }
        }
    }
    for candidate in extra_candidates {
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

fn common_ffmpeg_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(profile) = std::env::var("USERPROFILE") {
        out.push(PathBuf::from(&profile).join(r"scoop\shims\ffmpeg.exe"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        out.push(PathBuf::from(&pf).join(r"ffmpeg\bin\ffmpeg.exe"));
    }
    out
}

fn common_mpv_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(pf) = std::env::var("ProgramFiles") {
        out.push(PathBuf::from(&pf).join(r"mpv\mpv.exe"));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        out.push(PathBuf::from(&local).join(r"Programs\mpv\mpv.exe"));
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        out.push(PathBuf::from(&profile).join(r"scoop\shims\mpv.exe"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_rect_clamps_and_converts() {
        let r = NormRect::normalized(0.9, 0.8, 0.1, 0.2);
        assert!((r.x - 0.1).abs() < 1e-5);
        assert!((r.y - 0.2).abs() < 1e-5);
        assert!((r.w - 0.8).abs() < 1e-5);
        assert!((r.h - 0.6).abs() < 1e-5);

        let (px, py, pw, ph) = r.to_pixel_rect(1920, 1080);
        assert_eq!((px, py, pw, ph), (192, 216, 1536, 648));
    }
}
