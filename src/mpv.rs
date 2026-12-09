use crate::config::{Config, SourceMode, WindowGeometry, ZoomConfig};
use serde_json::Value;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClientRect, GetWindow, GetWindowLongPtrW, GetWindowThreadProcessId,
    IsWindowVisible, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE,
    GW_OWNER, HWND_TOPMOST, LWA_ALPHA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct MpvPopup {
    child: Child,
    ipc_pipe: String,
    pub expires_at: Instant,
}

fn build_mpv_source(cfg: &Config) -> Result<(Vec<String>, String), String> {
    match cfg.stream.mode {
        SourceMode::Rtsp => {
            let url = cfg.stream.rtsp_main_url.trim();
            if url.is_empty() {
                return Err("rtsp_main_url is empty".to_string());
            }
            Ok((
                vec!["--profile=low-latency".into(), "--no-cache".into()],
                url.to_string(),
            ))
        }
        SourceMode::Webcam => {
            let dev = cfg.stream.webcam_device.trim();
            if dev.is_empty() {
                return Err("webcam_device is empty".to_string());
            }
            Ok((
                vec!["--profile=low-latency".into(), "--untimed".into()],
                format!("av://dshow:video={dev}"),
            ))
        }
        SourceMode::VideoFile => {
            let path = cfg.stream.video_file_path.trim();
            if path.is_empty() {
                return Err("video_file_path is empty".to_string());
            }
            Ok((
                vec!["--loop-file=inf".into(), "--keep-open=yes".into()],
                path.to_string(),
            ))
        }
    }
}

impl MpvPopup {
    pub fn spawn(cfg: &Config, duration_override: Option<u64>) -> Result<Self, String> {
        let mpv_exe = cfg
            .resolve_mpv()
            .ok_or_else(|| "mpv.exe not found (set mpv_path in config.toml)".to_string())?;
        let (source_args, target) = build_mpv_source(cfg)?;

        let ipc_pipe = format!(r"\\.\pipe\gatewatch-mpv-{}", std::process::id());
        let mut args: Vec<String> = vec![
            "--no-audio".into(),
            format!(
                "--hwdec={}",
                if cfg.popup.hwdec.trim().is_empty() {
                    "auto"
                } else {
                    cfg.popup.hwdec.trim()
                }
            ),
            "--no-border".into(),
            "--no-title-bar".into(),
            "--no-osc".into(),
            "--osd-level=0".into(),
            "--ontop".into(),
            "--focus-on=never".into(),
            "--no-taskbar-progress".into(),
            format!("--input-ipc-server={ipc_pipe}"),
        ];
        args.extend(source_args);

        if let Some(crop_arg) = build_crop_arg(cfg) {
            args.push(crop_arg);
        }
        if cfg.popup.zoom.video_zoom.abs() > 1e-4 {
            args.push(format!("--video-zoom={:.4}", cfg.popup.zoom.video_zoom));
        }
        if cfg.popup.zoom.video_pan_x.abs() > 1e-4 {
            args.push(format!("--video-pan-x={:.4}", cfg.popup.zoom.video_pan_x));
        }
        if cfg.popup.zoom.video_pan_y.abs() > 1e-4 {
            args.push(format!("--video-pan-y={:.4}", cfg.popup.zoom.video_pan_y));
        }
        if let Some(geom) = cfg.popup.geometry {
            args.push(format!("--geometry={}x{}", geom.width.max(120), geom.height.max(90)));
        } else {
            args.push("--geometry=640x360".into());
        }
        args.push(target);

        let child = Command::new(&mpv_exe)
            .creation_flags(CREATE_NO_WINDOW)
            .args(&args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed launching mpv.exe: {e}"))?;

        let pid = child.id();
        let click_through = cfg.popup.click_through;
        let geom = cfg.popup.geometry;

        // Apply Win32 non-focusable, click-through, and exact multi-monitor coordinates as soon as HWND exists.
        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Some(hwnd) = find_hwnd_for_pid(pid) {
                    apply_overlay_styles(hwnd, click_through, geom);
                    // Re-apply shortly after in case mpv adjusts window styles once video frame opens.
                    thread::sleep(Duration::from_millis(250));
                    apply_overlay_styles(hwnd, click_through, geom);
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
        });

        let now = Instant::now();
        let dur_secs = duration_override
            .unwrap_or(cfg.popup.duration_seconds)
            .max(1);
        Ok(Self {
            child,
            ipc_pipe,
            expires_at: now + Duration::from_secs(dur_secs),
        })
    }

    pub fn extend(&mut self, duration_seconds: u64) {
        self.expires_at = Instant::now() + Duration::from_secs(duration_seconds.max(1));
    }

    pub fn is_expired(&self) -> bool {
        Instant::now() >= self.expires_at
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn close(mut self) {
        let _ = send_ipc_command(&self.ipc_pipe, &["quit"], 1);
        let wait_until = Instant::now() + Duration::from_millis(400);
        while Instant::now() < wait_until {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct MpvPlacementSession {
    child: Child,
    pid: u32,
    ipc_pipe: String,
}

impl MpvPlacementSession {
    pub fn start(cfg: &Config) -> Result<Self, String> {
        let mpv_exe = cfg
            .resolve_mpv()
            .ok_or_else(|| "mpv.exe not found".to_string())?;
        let (source_args, target) = build_mpv_source(cfg)?;

        let ipc_pipe = format!(r"\\.\pipe\gatewatch-place-{}", std::process::id());
        let mut args: Vec<String> = vec![
            "--no-audio".into(),
            format!(
                "--hwdec={}",
                if cfg.popup.hwdec.trim().is_empty() {
                    "auto"
                } else {
                    cfg.popup.hwdec.trim()
                }
            ),
            "--border".into(),
            "--title-bar".into(),
            "--ontop".into(),
            "--force-window=yes".into(),
            "--title=GateWatch Placement — Drag & Resize, then click Save Placement".into(),
            format!("--input-ipc-server={ipc_pipe}"),
        ];
        args.extend(source_args);

        if let Some(crop_arg) = build_crop_arg(cfg) {
            args.push(crop_arg);
        }
        if cfg.popup.zoom.video_zoom.abs() > 1e-4 {
            args.push(format!("--video-zoom={:.4}", cfg.popup.zoom.video_zoom));
        }
        if cfg.popup.zoom.video_pan_x.abs() > 1e-4 {
            args.push(format!("--video-pan-x={:.4}", cfg.popup.zoom.video_pan_x));
        }
        if cfg.popup.zoom.video_pan_y.abs() > 1e-4 {
            args.push(format!("--video-pan-y={:.4}", cfg.popup.zoom.video_pan_y));
        }
        if let Some(geom) = cfg.popup.geometry {
            args.push(format!("--geometry={}x{}", geom.width.max(120), geom.height.max(90)));
        } else {
            args.push("--geometry=640x360".into());
        }
        args.push(target);

        let child = Command::new(&mpv_exe)
            .creation_flags(CREATE_NO_WINDOW)
            .args(&args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed launching mpv.exe: {e}"))?;

        let pid = child.id();
        if let Some(geom) = cfg.popup.geometry {
            thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline {
                    if let Some(hwnd) = find_hwnd_for_pid(pid) {
                        unsafe {
                            SetWindowPos(
                                hwnd as HWND,
                                HWND_TOPMOST,
                                geom.x,
                                geom.y,
                                geom.width as i32,
                                geom.height as i32,
                                SWP_NOACTIVATE,
                            );
                        }
                        break;
                    }
                    thread::sleep(Duration::from_millis(30));
                }
            });
        }

        Ok(Self {
            child,
            pid,
            ipc_pipe,
        })
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn capture_and_close(mut self) -> Result<(WindowGeometry, ZoomConfig), String> {
        let hwnd = find_hwnd_for_pid(self.pid)
            .ok_or_else(|| "Could not find mpv placement window (did you close it?)".to_string())?;
        let geom = get_client_screen_rect(hwnd)
            .ok_or_else(|| "Failed reading mpv client window rect".to_string())?;

        let zoom = ZoomConfig {
            video_zoom: get_ipc_f64(&self.ipc_pipe, "video-zoom").unwrap_or(0.0),
            video_pan_x: get_ipc_f64(&self.ipc_pipe, "video-pan-x").unwrap_or(0.0),
            video_pan_y: get_ipc_f64(&self.ipc_pipe, "video-pan-y").unwrap_or(0.0),
        };

        let _ = send_ipc_command(&self.ipc_pipe, &["quit"], 1);
        let _ = self.child.kill();
        let _ = self.child.wait();
        Ok((geom, zoom))
    }

    pub fn cancel(mut self) {
        let _ = send_ipc_command(&self.ipc_pipe, &["quit"], 1);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn build_crop_arg(cfg: &Config) -> Option<String> {
    let crop = cfg.popup.popup_crop?;
    let [mw, mh] = cfg.stream.main_resolution?;
    if mw < 16 || mh < 16 {
        return None;
    }
    let (px, py, pw, ph) = crop.to_pixel_rect(mw, mh);
    Some(format!("--video-crop={pw}x{ph}+{px}+{py}"))
}

fn send_ipc_command(pipe_path: &str, cmd: &[&str], req_id: u64) -> Result<Value, String> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe_path)
        .map_err(|e| format!("IPC open failed: {e}"))?;

    let payload = serde_json::json!({
        "command": cmd,
        "request_id": req_id
    });
    let line = format!("{payload}\n");
    file.write_all(line.as_bytes())
        .map_err(|e| format!("IPC write failed: {e}"))?;
    let _ = file.flush();

    let mut reader = BufReader::new(file);
    for _ in 0..32 {
        let mut resp = String::new();
        if reader.read_line(&mut resp).is_err() || resp.is_empty() {
            break;
        }
        if let Ok(val) = serde_json::from_str::<Value>(&resp) {
            if val.get("request_id").and_then(|v| v.as_u64()) == Some(req_id) {
                return Ok(val);
            }
        }
    }
    Err("No matching IPC response".into())
}

fn get_ipc_f64(pipe_path: &str, prop: &str) -> Option<f64> {
    let val = send_ipc_command(pipe_path, &["get_property", prop], 42).ok()?;
    val.get("data")?.as_f64()
}

struct EnumSearch {
    target_pid: u32,
    found_hwnd: isize,
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam as *mut EnumSearch);
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == state.target_pid
        && IsWindowVisible(hwnd) != 0
        && GetWindow(hwnd, GW_OWNER).is_null()
    {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetClientRect(hwnd, &mut rect) != 0 && (rect.right - rect.left) > 20 && (rect.bottom - rect.top) > 20 {
            state.found_hwnd = hwnd as isize;
            return 0;
        }
    }
    1
}

pub fn find_hwnd_for_pid(pid: u32) -> Option<isize> {
    let mut search = EnumSearch {
        target_pid: pid,
        found_hwnd: 0,
    };
    unsafe {
        EnumWindows(Some(enum_windows_cb), (&mut search as *mut EnumSearch) as LPARAM);
    }
    if search.found_hwnd != 0 {
        Some(search.found_hwnd)
    } else {
        None
    }
}

pub fn apply_overlay_styles(hwnd: isize, click_through: bool, geom: Option<WindowGeometry>) {
    unsafe {
        let hwnd = hwnd as HWND;
        let mut ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        ex |= WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        if click_through {
            ex |= WS_EX_TRANSPARENT | WS_EX_LAYERED;
        }
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex as isize);
        if click_through {
            SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
        }

        if let Some(g) = geom {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                g.x,
                g.y,
                g.width as i32,
                g.height as i32,
                SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        } else {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

pub fn get_client_screen_rect(hwnd: isize) -> Option<WindowGeometry> {
    unsafe {
        let hwnd = hwnd as HWND;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetClientRect(hwnd, &mut rect) == 0 {
            return None;
        }
        let mut top_left = POINT {
            x: rect.left,
            y: rect.top,
        };
        if ClientToScreen(hwnd, &mut top_left) == 0 {
            return None;
        }
        let w = (rect.right - rect.left).max(120) as u32;
        let h = (rect.bottom - rect.top).max(90) as u32;
        Some(WindowGeometry {
            x: top_left.x,
            y: top_left.y,
            width: w,
            height: h,
        })
    }
}
