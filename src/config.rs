use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct NormPoint {
    pub x: f32,
    pub y: f32,
}

impl NormPoint {
    pub fn clamped(x: f32, y: f32) -> Self {
        Self {
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
        }
    }
}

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

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ViewTransform {
    pub zoom: f32,
    pub center_x: f32,
    pub center_y: f32,
    pub rotation_deg: f32,
}

impl Default for ViewTransform {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            center_x: 0.5,
            center_y: 0.5,
            rotation_deg: 0.0,
        }
    }
}

impl ViewTransform {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn clamp_bounds(&mut self) {
        self.zoom = self.zoom.clamp(1.0, 12.0);
        let half = 0.5 / self.zoom;
        self.center_x = self.center_x.clamp(half, 1.0 - half);
        self.center_y = self.center_y.clamp(half, 1.0 - half);
    }

    pub fn crop_rect(&self) -> NormRect {
        let z = self.zoom.clamp(1.0, 12.0);
        let span = 1.0 / z;
        let half = span * 0.5;
        let cx = self.center_x.clamp(half, 1.0 - half);
        let cy = self.center_y.clamp(half, 1.0 - half);
        NormRect {
            x: (cx - half).clamp(0.0, 1.0 - span),
            y: (cy - half).clamp(0.0, 1.0 - span),
            w: span,
            h: span,
        }
    }

    pub fn zoom_around(&mut self, factor: f32, view_u: f32, view_v: f32) {
        let u = view_u.clamp(0.0, 1.0);
        let v = view_v.clamp(0.0, 1.0);
        let old = self.crop_rect();
        let target_x = old.x + u * old.w;
        let target_y = old.y + v * old.h;

        self.zoom = (self.zoom * factor).clamp(1.0, 12.0);
        let new_span = 1.0 / self.zoom;
        self.center_x = target_x - u * new_span + new_span * 0.5;
        self.center_y = target_y - v * new_span + new_span * 0.5;
        self.clamp_bounds();
    }

    pub fn pan_by_view_delta(&mut self, du: f32, dv: f32) {
        let span = 1.0 / self.zoom.clamp(1.0, 12.0);
        self.center_x -= du * span;
        self.center_y -= dv * span;
        self.clamp_bounds();
    }

    /// Computes normalized crop rect that fills `dst_w x dst_h` completely (zero black bars) when unrotated.
    pub fn cover_crop_rect(&self, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> NormRect {
        let sw = src_w.max(1) as f32;
        let sh = src_h.max(1) as f32;
        let dw = dst_w.max(1) as f32;
        let dh = dst_h.max(1) as f32;
        let src_ar = sw / sh;
        let dst_ar = dw / dh;

        let (base_w, base_h) = if src_ar > dst_ar {
            (dst_ar / src_ar, 1.0_f32)
        } else {
            (1.0_f32, src_ar / dst_ar)
        };

        let z = self.zoom.clamp(1.0, 12.0);
        let cw = (base_w / z).clamp(0.05, 1.0);
        let ch = (base_h / z).clamp(0.05, 1.0);
        let cx = self.center_x.clamp(cw * 0.5, 1.0 - cw * 0.5);
        let cy = self.center_y.clamp(ch * 0.5, 1.0 - ch * 0.5);
        NormRect {
            x: (cx - cw * 0.5).clamp(0.0, 1.0 - cw),
            y: (cy - ch * 0.5).clamp(0.0, 1.0 - ch),
            w: cw,
            h: ch,
        }
    }

    /// Exact inverse scale (source pixels per destination pixel) matching `yuv420_to_bgra_cover`.
    pub fn inv_scale(&self, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> f32 {
        let sw = src_w.max(1) as f32;
        let sh = src_h.max(1) as f32;
        let dw = dst_w.max(1) as f32;
        let dh = dst_h.max(1) as f32;
        let theta = self.rotation_deg.to_radians();
        let cos_a = theta.cos().abs();
        let sin_a = theta.sin().abs();
        let rot_bw = dw * cos_a + dh * sin_a;
        let rot_bh = dw * sin_a + dh * cos_a;
        let base_scale = (sw / rot_bw).min(sh / rot_bh);
        base_scale / self.zoom.clamp(1.0, 12.0)
    }

    /// Pans the video by exact destination pixel delta `(dx, dy)` so the grabbed point stays locked under the cursor at ANY zoom & rotation.
    pub fn pan_by_screen_px(&mut self, dx: f32, dy: f32, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) {
        let sw = src_w.max(1) as f32;
        let sh = src_h.max(1) as f32;
        let dw = dst_w.max(1) as f32;
        let dh = dst_h.max(1) as f32;
        let theta = self.rotation_deg.to_radians();
        let cos_t = theta.cos();
        let sin_t = theta.sin();
        let inv = self.inv_scale(src_w, src_h, dst_w, dst_h);

        // Rotate screen drag vector into source-aligned coordinates (inverse of forward rotation).
        let rx = dx * cos_t + dy * sin_t;
        let ry = -dx * sin_t + dy * cos_t;

        self.center_x -= (rx * inv) / sw;
        self.center_y -= (ry * inv) / sh;

        let rot_bw = dw * cos_t.abs() + dh * sin_t.abs();
        let rot_bh = dw * sin_t.abs() + dh * cos_t.abs();
        let half_w = (rot_bw * inv * 0.5 / sw).min(0.5);
        let half_h = (rot_bh * inv * 0.5 / sh).min(0.5);
        self.center_x = self.center_x.clamp(half_w, 1.0 - half_w);
        self.center_y = self.center_y.clamp(half_h, 1.0 - half_h);
    }

    pub fn zoom_around_screen_px(
        &mut self,
        factor: f32,
        cursor_x: f32,
        cursor_y: f32,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) {
        let sw = src_w.max(1) as f32;
        let sh = src_h.max(1) as f32;
        let dw = dst_w.max(1) as f32;
        let dh = dst_h.max(1) as f32;
        let theta = self.rotation_deg.to_radians();
        let cos_t = theta.cos();
        let sin_t = theta.sin();

        let px = cursor_x - dw * 0.5;
        let py = cursor_y - dh * 0.5;
        let rx = px * cos_t + py * sin_t;
        let ry = -px * sin_t + py * cos_t;

        let old_inv = self.inv_scale(src_w, src_h, dst_w, dst_h);
        let target_sx = self.center_x * sw + rx * old_inv;
        let target_sy = self.center_y * sh + ry * old_inv;

        self.zoom = (self.zoom * factor).clamp(1.0, 12.0);
        let new_inv = self.inv_scale(src_w, src_h, dst_w, dst_h);
        self.center_x = (target_sx - rx * new_inv) / sw;
        self.center_y = (target_sy - ry * new_inv) / sh;

        let rot_bw = dw * cos_t.abs() + dh * sin_t.abs();
        let rot_bh = dw * sin_t.abs() + dh * cos_t.abs();
        let half_w = (rot_bw * new_inv * 0.5 / sw).min(0.5);
        let half_h = (rot_bh * new_inv * 0.5 / sh).min(0.5);
        self.center_x = self.center_x.clamp(half_w, 1.0 - half_w);
        self.center_y = self.center_y.clamp(half_h, 1.0 - half_h);
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct QuadZone {
    pub points: [NormPoint; 4],
}

impl QuadZone {
    pub fn from_points_sanitized(mut pts: [NormPoint; 4]) -> Self {
        for p in &mut pts {
            *p = NormPoint::clamped(p.x, p.y);
        }
        let cx = pts.iter().map(|p| p.x).sum::<f32>() * 0.25;
        let cy = pts.iter().map(|p| p.y).sum::<f32>() * 0.25;
        pts.sort_by(|a, b| {
            let ang_a = (a.y - cy).atan2(a.x - cx);
            let ang_b = (b.y - cy).atan2(b.x - cx);
            ang_a.partial_cmp(&ang_b).unwrap_or(std::cmp::Ordering::Equal)
        });
        Self { points: pts }
    }

    pub fn sanitize(&mut self) {
        *self = Self::from_points_sanitized(self.points);
    }

    pub fn contains_norm(&self, px: f32, py: f32) -> bool {
        let mut inside = false;
        let mut j = 3;
        for i in 0..4 {
            let xi = self.points[i].x;
            let yi = self.points[i].y;
            let xj = self.points[j].x;
            let yj = self.points[j].y;
            let intersect = ((yi > py) != (yj > py))
                && (px < (xj - xi) * (py - yi) / ((yj - yi) + 1e-12) + xi);
            if intersect {
                inside = !inside;
            }
            j = i;
        }
        inside
    }

    pub fn translate_clamped(&mut self, mut dx: f32, mut dy: f32) {
        let min_x = self.points.iter().map(|p| p.x).fold(1.0_f32, f32::min);
        let max_x = self.points.iter().map(|p| p.x).fold(0.0_f32, f32::max);
        let min_y = self.points.iter().map(|p| p.y).fold(1.0_f32, f32::min);
        let max_y = self.points.iter().map(|p| p.y).fold(0.0_f32, f32::max);
        dx = dx.clamp(-min_x, 1.0 - max_x);
        dy = dy.clamp(-min_y, 1.0 - max_y);
        for p in &mut self.points {
            p.x = (p.x + dx).clamp(0.0, 1.0);
            p.y = (p.y + dy).clamp(0.0, 1.0);
        }
    }

    pub fn bounding_box(&self) -> NormRect {
        let min_x = self.points.iter().map(|p| p.x).fold(1.0_f32, f32::min);
        let max_x = self.points.iter().map(|p| p.x).fold(0.0_f32, f32::max);
        let min_y = self.points.iter().map(|p| p.y).fold(1.0_f32, f32::min);
        let max_y = self.points.iter().map(|p| p.y).fold(0.0_f32, f32::max);
        NormRect::normalized(min_x, min_y, max_x, max_y)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PathsConfig {
    pub ffmpeg_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamConfig {
    #[serde(alias = "rtsp_main_url")]
    pub rtsp_url: String,
    pub stream_timeout_seconds: u64,
    pub reconnect_notify_after: u32,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            rtsp_url: String::new(),
            stream_timeout_seconds: 10,
            reconnect_notify_after: 3,
        }
    }
}

impl StreamConfig {
    pub fn is_configured(&self) -> bool {
        !self.rtsp_url.trim().is_empty()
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
    #[serde(deserialize_with = "deserialize_zones")]
    pub zones: Vec<QuadZone>,
}

fn deserialize_zones<'de, D>(deserializer: D) -> Result<Vec<QuadZone>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum ZoneCompat {
        Quad(QuadZone),
        Rect(NormRect),
    }

    let items = Vec::<ZoneCompat>::deserialize(deserializer)?;
    Ok(items
        .into_iter()
        .map(|item| match item {
            ZoneCompat::Quad(mut q) => {
                q.sanitize();
                q
            }
            ZoneCompat::Rect(r) => QuadZone::from_points_sanitized([
                NormPoint::clamped(r.x, r.y),
                NormPoint::clamped(r.x + r.w, r.y),
                NormPoint::clamped(r.x + r.w, r.y + r.h),
                NormPoint::clamped(r.x, r.y + r.h),
            ]),
        })
        .collect())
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RatioGeometry {
    pub monitor_device: String,
    pub rel_x: f32,
    pub rel_y: f32,
    pub rel_w: f32,
    pub rel_h: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PopupConfig {
    pub duration_seconds: u64,
    pub extend_on_motion: bool,
    pub cooldown_seconds: u64,
    pub click_through: bool,
    pub fade_enabled: bool,
    pub geometry: Option<WindowGeometry>,
    pub ratio_geometry: Option<RatioGeometry>,
    pub view: ViewTransform,
}

impl Default for PopupConfig {
    fn default() -> Self {
        Self {
            duration_seconds: 12,
            extend_on_motion: true,
            cooldown_seconds: 2,
            click_through: true,
            fade_enabled: true,
            geometry: None,
            ratio_geometry: None,
            view: ViewTransform::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DebugConfig {
    pub save_screenshot_on_trigger: bool,
    pub screenshot_dir: String,
    pub burn_metadata: bool,
    pub draw_zones: bool,
}

impl Default for DebugConfig {
    fn default() -> Self {
        let default_dir = Config::app_dir()
            .join("debug_triggers")
            .to_string_lossy()
            .to_string();
        Self {
            save_screenshot_on_trigger: false,
            screenshot_dir: default_dir,
            burn_metadata: true,
            draw_zones: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub scale: f32,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self { scale: 1.0 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub paths: PathsConfig,
    pub stream: StreamConfig,
    pub detection: DetectionConfig,
    pub popup: PopupConfig,
    pub debug: DebugConfig,
    pub ui: UiConfig,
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
        let cwd_cfg = std::env::current_dir().ok().map(|d| d.join("config.toml"));
        let exe_cfg = Self::app_dir().join("config.toml");

        if exe_cfg.exists() {
            return exe_cfg;
        }
        if let Some(ref c) = cwd_cfg {
            if c.exists() {
                return c.clone();
            }
        }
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

    #[test]
    fn quad_sanitizes_bowtie_order_and_contains_center() {
        let q = QuadZone::from_points_sanitized([
            NormPoint::clamped(0.1, 0.1),
            NormPoint::clamped(0.5, 0.5),
            NormPoint::clamped(0.5, 0.1),
            NormPoint::clamped(0.1, 0.5),
        ]);
        assert!(q.contains_norm(0.3, 0.3));
        assert!(!q.contains_norm(0.05, 0.05));
    }

    #[test]
    fn migrates_legacy_rect_zones_from_toml() {
        let toml_str = r#"
[detection]
zones = [{ x = 0.1, y = 0.2, w = 0.3, h = 0.4 }]
"#;
        let cfg: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(cfg.detection.zones.len(), 1);
        assert!(cfg.detection.zones[0].contains_norm(0.25, 0.4));
    }

    #[test]
    fn view_transform_zoom_keeps_center_clamped() {
        let mut vt = ViewTransform::default();
        vt.zoom_around(2.0, 0.5, 0.5);
        assert!((vt.zoom - 2.0).abs() < 1e-5);
        let c = vt.crop_rect();
        assert!((c.x - 0.25).abs() < 1e-4);
        assert!((c.y - 0.25).abs() < 1e-4);
        assert!((c.w - 0.5).abs() < 1e-4);
    }

    #[test]
    fn cover_crop_fills_square_window_without_black_bars() {
        let vt = ViewTransform::default();
        let c = vt.cover_crop_rect(1920, 1080, 500, 500);
        assert!((c.h - 1.0).abs() < 1e-4);
        assert!((c.w - (1080.0 / 1920.0)).abs() < 1e-3);
        assert!((c.x - (1.0 - c.w) * 0.5).abs() < 1e-3);
    }

    #[test]
    fn pan_by_screen_px_tracks_rotated_video_without_offset() {
        let mut vt = ViewTransform {
            zoom: 2.0,
            center_x: 0.5,
            center_y: 0.5,
            rotation_deg: 90.0,
        };
        let inv = vt.inv_scale(1920, 1080, 640, 360);
        vt.pan_by_screen_px(50.0, 0.0, 1920, 1080, 640, 360);
        // At +90deg rotation, dragging screen +X moves source along -Y (so center_y increases).
        assert!((vt.center_x - 0.5).abs() < 1e-4);
        assert!((vt.center_y - (0.5 + (50.0 * inv) / 1080.0)).abs() < 1e-4);
    }
}
