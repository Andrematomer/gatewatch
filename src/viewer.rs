use crate::config::{Config, SourceMode, WindowGeometry};
use crate::detector::{
    build_ffmpeg_input_args, probe_source_resolution, yuv420_to_bgra_fitted, SharedYuvFrame,
};
use std::ffi::OsStr;
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, SetStretchBltMode, StretchDIBits, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, COLORONCOLOR, DIB_RGB_COLORS, PAINTSTRUCT, SRCCOPY,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetMessageW, GetWindowLongPtrW, LoadCursorW, PostMessageW, PostQuitMessage,
    RegisterClassW, SetLayeredWindowAttributes, SetWindowLongPtrW, ShowWindow, TranslateMessage,
    CREATESTRUCTW, GWLP_USERDATA, IDC_ARROW, LWA_ALPHA, MSG, SW_SHOWNOACTIVATE,
    WM_APP, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const WM_APP_NEW_FRAME: u32 = WM_APP + 10;
const WM_APP_CLOSE_WIN: u32 = WM_APP + 11;
const STILL_ACTIVE_CODE: u32 = 259;

static REGISTER_CLASS: Once = Once::new();

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn ensure_window_class() {
    REGISTER_CLASS.call_once(|| unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class_name = to_wide("GateWatchNativePopupClass");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(viewer_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);
    });
}

struct FrameBuffer {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

struct ViewerShared {
    frame: Mutex<FrameBuffer>,
    hwnd: AtomicIsize,
    alive: AtomicBool,
    stop: AtomicBool,
}

impl ViewerShared {
    fn new(width: u32, height: u32, initial_bgra: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            frame: Mutex::new(FrameBuffer {
                width,
                height,
                bgra: initial_bgra,
            }),
            hwnd: AtomicIsize::new(0),
            alive: AtomicBool::new(true),
            stop: AtomicBool::new(false),
        })
    }

    fn push_frame(&self, width: u32, height: u32, bgra: Vec<u8>) {
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        {
            let mut guard = self.frame.lock().unwrap();
            guard.width = width;
            guard.height = height;
            guard.bgra = bgra;
        }
        let hwnd = self.hwnd.load(Ordering::Relaxed);
        if hwnd != 0 {
            unsafe {
                PostMessageW(hwnd as HWND, WM_APP_NEW_FRAME, 0, 0);
            }
        }
    }

    fn request_close(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let hwnd = self.hwnd.load(Ordering::Relaxed);
        if hwnd != 0 {
            unsafe {
                PostMessageW(hwnd as HWND, WM_APP_CLOSE_WIN, 0, 0);
            }
        }
    }
}

unsafe extern "system" fn viewer_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            let cs = &*(lparam as *const CREATESTRUCTW);
            let raw_ptr = cs.lpCreateParams as *const ViewerShared;
            if !raw_ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr as isize);
                let shared = &*raw_ptr;
                shared.hwnd.store(hwnd as isize, Ordering::Relaxed);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ERASEBKGND => 1,
        WM_APP_NEW_FRAME => {
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_APP_CLOSE_WIN | WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ViewerShared;
            if !ptr.is_null() {
                let shared = &*ptr;
                let mut client = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                GetClientRect(hwnd, &mut client);
                let dst_w = (client.right - client.left).max(1);
                let dst_h = (client.bottom - client.top).max(1);

                let guard = shared.frame.lock().unwrap();
                let expected = (guard.width as usize) * (guard.height as usize) * 4;
                if guard.width > 0 && guard.height > 0 && guard.bgra.len() == expected {
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: guard.width as i32,
                            biHeight: -(guard.height as i32), // Top-down DIB
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB,
                            biSizeImage: 0,
                            biXPelsPerMeter: 0,
                            biYPelsPerMeter: 0,
                            biClrUsed: 0,
                            biClrImportant: 0,
                        },
                        bmiColors: [std::mem::zeroed()],
                    };
                    SetStretchBltMode(hdc, COLORONCOLOR);
                    StretchDIBits(
                        hdc,
                        0,
                        0,
                        dst_w,
                        dst_h,
                        0,
                        0,
                        guard.width as i32,
                        guard.height as i32,
                        guard.bgra.as_ptr() as *const _,
                        &bmi,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                }
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_DESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ViewerShared;
            if !ptr.is_null() {
                let shared = &*ptr;
                shared.alive.store(false, Ordering::Relaxed);
                shared.hwnd.store(0, Ordering::Relaxed);
            }
            PostQuitMessage(0);
            0
        }
        WM_NCDESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ViewerShared;
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Arc::from_raw(ptr));
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn default_popup_geometry(cfg: &Config) -> WindowGeometry {
    cfg.popup.geometry.unwrap_or(WindowGeometry {
        x: 40,
        y: 40,
        width: 640,
        height: 360,
    })
}

fn solid_dark_bgra(w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![20u8; (w as usize) * (h as usize) * 4];
    for px in out.chunks_exact_mut(4) {
        px[0] = 20;
        px[1] = 20;
        px[2] = 20;
        px[3] = 255;
    }
    out
}

fn build_ffmpeg_scale_crop_filter(cfg: &Config, win_w: u32, win_h: u32, src_res: Option<(u32, u32)>) -> String {
    let mut parts = Vec::new();
    if let Some(crop) = cfg.popup.popup_crop {
        if let Some((mw, mh)) = src_res.or_else(|| cfg.stream.main_resolution.map(|[a, b]| (a, b))) {
            if mw >= 16 && mh >= 16 {
                let (cx, cy, cw, ch) = crop.to_pixel_rect(mw, mh);
                parts.push(format!("crop={cw}:{ch}:{cx}:{cy}"));
            }
        }
    }
    let w = (win_w & !1).max(2);
    let h = (win_h & !1).max(2);
    parts.push(format!(
        "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=#141414,format=bgra"
    ));
    parts.join(",")
}

fn spawn_win32_window_thread(
    shared: Arc<ViewerShared>,
    geom: WindowGeometry,
    borderless_overlay: bool,
    click_through: bool,
    title: String,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        ensure_window_class();
        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let class_name = to_wide("GateWatchNativePopupClass");
            let win_title = to_wide(&title);

            let (ex_style, style, win_x, win_y, win_w, win_h) = if borderless_overlay {
                let mut ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
                if click_through {
                    ex |= WS_EX_TRANSPARENT | WS_EX_LAYERED;
                }
                (
                    ex,
                    WS_POPUP,
                    geom.x,
                    geom.y,
                    geom.width as i32,
                    geom.height as i32,
                )
            } else {
                let ex = WS_EX_TOPMOST;
                let st = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
                let mut r = RECT {
                    left: geom.x,
                    top: geom.y,
                    right: geom.x + geom.width as i32,
                    bottom: geom.y + geom.height as i32,
                };
                AdjustWindowRectEx(&mut r, st, 0, ex);
                (
                    ex,
                    st,
                    r.left,
                    r.top,
                    (r.right - r.left).max(160),
                    (r.bottom - r.top).max(120),
                )
            };

            let raw_param = Arc::into_raw(Arc::clone(&shared));
            let hwnd = CreateWindowExW(
                ex_style,
                class_name.as_ptr(),
                win_title.as_ptr(),
                style,
                win_x,
                win_y,
                win_w,
                win_h,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                raw_param as *const _,
            );

            if hwnd.is_null() {
                drop(Arc::from_raw(raw_param));
                shared.alive.store(false, Ordering::Relaxed);
                return;
            }

            if borderless_overlay && click_through {
                SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            }

            if borderless_overlay {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            } else {
                ShowWindow(hwnd, 5); // SW_SHOW
            }

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    })
}

fn spawn_lod_and_hd_feeder(
    shared: Arc<ViewerShared>,
    cfg: Config,
    latest_yuv: Option<SharedYuvFrame>,
    out_w: u32,
    out_h: u32,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let w = (out_w & !1).max(2);
        let h = (out_h & !1).max(2);
        let hd_active = Arc::new(AtomicBool::new(false));

        // 1. Live 432p LOD feeder thread (keeps popup animated instantly while 1080p connects,
        //    and also serves as the zero-conflict live feed when in Webcam mode with SharedYuvFrame).
        let lod_handle = if let Some(ref yuv_src) = latest_yuv {
            let shared_lod = Arc::clone(&shared);
            let hd_flag = Arc::clone(&hd_active);
            let yuv_arc = Arc::clone(yuv_src);
            let crop = cfg.popup.popup_crop;
            Some(thread::spawn(move || {
                let mut last_seq = 0u64;
                while !shared_lod.stop.load(Ordering::Relaxed)
                    && shared_lod.alive.load(Ordering::Relaxed)
                    && !hd_flag.load(Ordering::Relaxed)
                {
                    let maybe_frame = {
                        let guard = yuv_arc.lock().unwrap();
                        guard.as_ref().and_then(|f| {
                            if f.seq != last_seq {
                                Some(f.clone())
                            } else {
                                None
                            }
                        })
                    };
                    if let Some(f) = maybe_frame {
                        last_seq = f.seq;
                        let bgra = yuv420_to_bgra_fitted(&f, crop, w, h);
                        shared_lod.push_frame(w, h, bgra);
                    }
                    thread::sleep(Duration::from_millis(20));
                }
            }))
        } else {
            None
        };

        // For Webcam mode when SharedYuvFrame is already streaming live from the daemon, stay on it cleanly.
        if cfg.stream.mode == SourceMode::Webcam && latest_yuv.is_some() {
            if let Some(lh) = lod_handle {
                let _ = lh.join();
            }
            return;
        }

        // 2. High-definition Main Stream ffmpeg pipe (RTSP main / VideoFile / standalone Webcam placement).
        if let Some(ffmpeg) = cfg.resolve_ffmpeg() {
            let timeout_us = (cfg.stream.stream_timeout_seconds.max(3) * 1_000_000).to_string();
            let probed_res = cfg
                .resolve_ffprobe()
                .and_then(|fp| probe_source_resolution(&fp, &cfg, true).ok());

            if let Ok(input_args) = build_ffmpeg_input_args(&cfg, &timeout_us, true) {
                let vf = build_ffmpeg_scale_crop_filter(&cfg, w, h, probed_res);
                let mut args = vec!["-hide_banner".into(), "-loglevel".into(), "error".into()];
                if cfg.stream.mode == SourceMode::Rtsp {
                    args.extend(["-hwaccel".into(), "auto".into()]);
                }
                args.extend(input_args);
                args.extend([
                    "-vf".into(),
                    vf,
                    "-f".into(),
                    "rawvideo".into(),
                    "pipe:1".into(),
                ]);

                if let Ok(mut child) = Command::new(&ffmpeg)
                    .creation_flags(CREATE_NO_WINDOW)
                    .args(&args)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    let mut stdout = child.stdout.take().expect("piped stdout");
                    let byte_len = (w as usize) * (h as usize) * 4;
                    let mut buf = vec![0u8; byte_len];
                    while !shared.stop.load(Ordering::Relaxed) && shared.alive.load(Ordering::Relaxed)
                    {
                        if stdout.read_exact(&mut buf).is_err() {
                            break;
                        }
                        hd_active.store(true, Ordering::Relaxed);
                        shared.push_frame(w, h, buf.clone());
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }

        if let Some(lh) = lod_handle {
            let _ = lh.join();
        }
    })
}

pub struct ViewerPopup {
    shared: Arc<ViewerShared>,
    ui_thread: Option<thread::JoinHandle<()>>,
    feed_thread: Option<thread::JoinHandle<()>>,
    pub expires_at: Instant,
}

impl ViewerPopup {
    pub fn spawn(
        cfg: &Config,
        latest_yuv: Option<SharedYuvFrame>,
        duration_override: Option<u64>,
    ) -> Result<Self, String> {
        if !cfg.stream.is_popup_configured() {
            return Err("Video source is not configured".into());
        }
        if cfg.resolve_ffmpeg().is_none() {
            return Err("ffmpeg.exe not found".into());
        }

        let geom = default_popup_geometry(cfg);
        let w = (geom.width & !1).max(2);
        let h = (geom.height & !1).max(2);

        // Instant Frame-0 LOD image directly from latest sub-stream YUV420 frame!
        let initial_bgra = if let Some(ref yuv_arc) = latest_yuv {
            let guard = yuv_arc.lock().unwrap();
            if let Some(ref f) = *guard {
                yuv420_to_bgra_fitted(f, cfg.popup.popup_crop, w, h)
            } else {
                solid_dark_bgra(w, h)
            }
        } else {
            solid_dark_bgra(w, h)
        };

        let shared = ViewerShared::new(w, h, initial_bgra);
        let ui_thread = spawn_win32_window_thread(
            Arc::clone(&shared),
            WindowGeometry {
                x: geom.x,
                y: geom.y,
                width: w,
                height: h,
            },
            true,
            cfg.popup.click_through,
            "GateWatch".into(),
        );
        let feed_thread = spawn_lod_and_hd_feeder(
            Arc::clone(&shared),
            cfg.clone(),
            latest_yuv,
            w,
            h,
        );

        let dur = duration_override
            .unwrap_or(cfg.popup.duration_seconds)
            .max(1);

        Ok(Self {
            shared,
            ui_thread: Some(ui_thread),
            feed_thread: Some(feed_thread),
            expires_at: Instant::now() + Duration::from_secs(dur),
        })
    }

    pub fn extend(&mut self, duration_seconds: u64) {
        self.expires_at = Instant::now() + Duration::from_secs(duration_seconds.max(1));
    }

    pub fn is_expired(&self) -> bool {
        Instant::now() >= self.expires_at
    }

    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::Relaxed)
    }

    pub fn close(mut self) {
        self.shared.request_close();
        if let Some(h) = self.ui_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.feed_thread.take() {
            let _ = h.join();
        }
    }
}

pub struct ViewerPlacementSession {
    shared: Arc<ViewerShared>,
    ui_thread: Option<thread::JoinHandle<()>>,
    feed_thread: Option<thread::JoinHandle<()>>,
    using_webcam_yield: bool,
}

impl ViewerPlacementSession {
    pub fn start(cfg: &Config) -> Result<Self, String> {
        if !cfg.stream.is_popup_configured() {
            return Err("Configure an input source first before placing the window.".into());
        }
        if cfg.resolve_ffmpeg().is_none() {
            return Err("ffmpeg.exe not found".into());
        }

        let using_webcam_yield = cfg.stream.mode == SourceMode::Webcam;
        if using_webcam_yield {
            set_external_webcam_yield(true);
            thread::sleep(Duration::from_millis(260));
        }

        let geom = default_popup_geometry(cfg);
        let w = (geom.width & !1).max(2);
        let h = (geom.height & !1).max(2);
        let shared = ViewerShared::new(w, h, solid_dark_bgra(w, h));

        let ui_thread = spawn_win32_window_thread(
            Arc::clone(&shared),
            WindowGeometry {
                x: geom.x,
                y: geom.y,
                width: w,
                height: h,
            },
            false,
            false,
            "GateWatch Placement — Drag & Resize, then click Save Placement".into(),
        );
        let feed_thread = spawn_lod_and_hd_feeder(
            Arc::clone(&shared),
            cfg.clone(),
            None,
            w,
            h,
        );

        Ok(Self {
            shared,
            ui_thread: Some(ui_thread),
            feed_thread: Some(feed_thread),
            using_webcam_yield,
        })
    }

    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::Relaxed)
    }

    pub fn capture_and_close(mut self) -> Result<WindowGeometry, String> {
        let hwnd = self.shared.hwnd.load(Ordering::Relaxed);
        if hwnd == 0 || !self.shared.alive.load(Ordering::Relaxed) {
            self.cleanup();
            return Err("Placement window was closed before saving.".into());
        }
        let geom = get_client_screen_rect(hwnd)
            .ok_or_else(|| "Failed reading placement window rectangle".to_string())?;
        self.cleanup();
        Ok(geom)
    }

    pub fn cancel(mut self) {
        self.cleanup();
    }

    fn cleanup(&mut self) {
        self.shared.request_close();
        if let Some(h) = self.ui_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.feed_thread.take() {
            let _ = h.join();
        }
        if self.using_webcam_yield {
            set_external_webcam_yield(false);
            self.using_webcam_yield = false;
        }
    }
}

impl Drop for ViewerPlacementSession {
    fn drop(&mut self) {
        self.cleanup();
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
        if windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut top_left) == 0 {
            return None;
        }
        let w = ((rect.right - rect.left).max(120) as u32) & !1;
        let h = ((rect.bottom - rect.top).max(90) as u32) & !1;
        Some(WindowGeometry {
            x: top_left.x,
            y: top_left.y,
            width: w.max(120),
            height: h.max(90),
        })
    }
}

fn webcam_yield_lock_path() -> PathBuf {
    std::env::temp_dir().join("gatewatch-webcam-yield.pid")
}

pub fn set_external_webcam_yield(active: bool) {
    let path = webcam_yield_lock_path();
    if active {
        let _ = std::fs::write(path, std::process::id().to_string());
    } else {
        let _ = std::fs::remove_file(path);
    }
}

pub fn is_external_webcam_yield_active() -> bool {
    let path = webcam_yield_lock_path();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return false;
    };
    let Ok(pid) = raw.trim().parse::<u32>() else {
        let _ = std::fs::remove_file(&path);
        return false;
    };
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            let _ = std::fs::remove_file(&path);
            return false;
        }
        let mut exit_code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut exit_code) != 0;
        CloseHandle(handle);
        if ok && exit_code == STILL_ACTIVE_CODE {
            true
        } else {
            let _ = std::fs::remove_file(&path);
            false
        }
    }
}


