use crate::config::{Config, RatioGeometry, ViewTransform, WindowGeometry};
use crate::detector::{
    build_ffmpeg_rtsp_tcp_args, probe_rtsp_resolution, yuv420_to_bgra_cover, SharedYuvFrame,
    YuvFrame,
};
use crate::shm::ShmReader;
use std::ffi::OsStr;
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    EnumDisplayMonitors, FillRect, GetMonitorInfoW, InvalidateRect, MonitorFromWindow,
    ScreenToClient, SetBkMode, SetStretchBltMode, SetTextColor, StretchDIBits, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, COLORONCOLOR, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    HDC, HMONITOR, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY,
    TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_RBUTTON};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, GetWindowLongPtrW, GetWindowRect, KillTimer, LoadCursorW, PostMessageW,
    PostQuitMessage, RegisterClassW, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, HTBOTTOM,
    HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
    IDC_ARROW, LWA_ALPHA, MSG, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNOACTIVATE,
    WM_APP, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY,
    WM_NCHITTEST, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SIZE, WM_TIMER, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const WM_APP_NEW_FRAME: u32 = WM_APP + 10;
const WM_APP_CLOSE_WIN: u32 = WM_APP + 11;
const WM_APP_FADE_OUT: u32 = WM_APP + 12;
const FADE_TIMER_ID: usize = 99;
const FADE_IN_MS: f32 = 180.0;
const FADE_OUT_MS: f32 = 240.0;
const RESIZE_BORDER_PX: i32 = 8;
const MK_RBUTTON_FLAG: usize = 0x0002;
const MK_MBUTTON_FLAG: usize = 0x0010;
const MK_CONTROL_FLAG: usize = 0x0008;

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum FadePhase {
    None,
    FadeIn,
    FadeOut,
}

struct FadeState {
    enabled: bool,
    phase: FadePhase,
    started_at: Instant,
    start_alpha: u8,
    current_alpha: u8,
}

struct FrameBuffer {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NavDragMode {
    None,
    MoveWindow,
    PanVideo,
    Zoom,
    Rotate,
}

struct PlacementNavState {
    interactive: bool,
    view: ViewTransform,
    source_yuv: Option<YuvFrame>,
    drag_mode: NavDragMode,
    last_client_x: i32,
    last_client_y: i32,
    last_screen_x: i32,
    last_screen_y: i32,
    anchor_px_x: f32,
    anchor_px_y: f32,
}

struct ViewerShared {
    frame: Mutex<FrameBuffer>,
    nav: Mutex<PlacementNavState>,
    fade: Mutex<FadeState>,
    status_text: Mutex<String>,
    children: Mutex<Vec<Child>>,
    hwnd: AtomicIsize,
    alive: AtomicBool,
    stop: AtomicBool,
}

impl ViewerShared {
    fn new(
        width: u32,
        height: u32,
        initial_bgra: Vec<u8>,
        interactive: bool,
        view: ViewTransform,
        fade_enabled: bool,
    ) -> Arc<Self> {
        let use_fade = fade_enabled && !interactive;
        Arc::new(Self {
            frame: Mutex::new(FrameBuffer {
                width,
                height,
                bgra: initial_bgra,
            }),
            nav: Mutex::new(PlacementNavState {
                interactive,
                view,
                source_yuv: None,
                drag_mode: NavDragMode::None,
                last_client_x: 0,
                last_client_y: 0,
                last_screen_x: 0,
                last_screen_y: 0,
                anchor_px_x: width as f32 * 0.5,
                anchor_px_y: height as f32 * 0.5,
            }),
            fade: Mutex::new(FadeState {
                enabled: use_fade,
                phase: if use_fade {
                    FadePhase::FadeIn
                } else {
                    FadePhase::None
                },
                started_at: Instant::now(),
                start_alpha: if use_fade { 0 } else { 255 },
                current_alpha: if use_fade { 0 } else { 255 },
            }),
            status_text: Mutex::new("Connecting to stream...".to_string()),
            children: Mutex::new(Vec::new()),
            hwnd: AtomicIsize::new(0),
            alive: AtomicBool::new(true),
            stop: AtomicBool::new(false),
        })
    }

    fn set_status(&self, text: impl Into<String>) {
        *self.status_text.lock().unwrap() = text.into();
        let hwnd = self.hwnd.load(Ordering::Relaxed);
        if hwnd != 0 {
            unsafe {
                PostMessageW(hwnd as HWND, WM_APP_NEW_FRAME, 0, 0);
            }
        }
    }

    fn register_child(&self, child: Child) {
        if self.stop.load(Ordering::Relaxed) {
            let mut c = child;
            let _ = c.kill();
            let _ = c.wait();
            return;
        }
        self.children.lock().unwrap().push(child);
    }

    fn kill_all_children(&self) {
        let mut list = self.children.lock().unwrap();
        for mut ch in list.drain(..) {
            let _ = ch.kill();
            let _ = ch.wait();
        }
    }

    fn push_bgra_frame(&self, width: u32, height: u32, bgra: Vec<u8>) {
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

    fn push_placement_yuv(&self, yuv: YuvFrame) {
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        {
            let mut nav = self.nav.lock().unwrap();
            nav.source_yuv = Some(yuv);
        }
        let hwnd = self.hwnd.load(Ordering::Relaxed);
        if hwnd != 0 {
            unsafe {
                PostMessageW(hwnd as HWND, WM_APP_NEW_FRAME, 0, 0);
            }
        }
    }

    fn request_close(&self, allow_fade: bool) {
        self.stop.store(true, Ordering::Relaxed);
        self.kill_all_children();
        let hwnd = self.hwnd.load(Ordering::Relaxed);
        if hwnd != 0 {
            let fade_enabled = self.fade.lock().unwrap().enabled;
            unsafe {
                if allow_fade && fade_enabled {
                    PostMessageW(hwnd as HWND, WM_APP_FADE_OUT, 0, 0);
                } else {
                    PostMessageW(hwnd as HWND, WM_APP_CLOSE_WIN, 0, 0);
                }
            }
        }
    }
}

unsafe fn set_capture(hwnd: HWND) {
    #[link(name = "user32")]
    extern "system" {
        fn SetCapture(hWnd: HWND) -> HWND;
    }
    SetCapture(hwnd);
}

unsafe fn release_capture() {
    #[link(name = "user32")]
    extern "system" {
        fn ReleaseCapture() -> i32;
    }
    ReleaseCapture();
}

unsafe fn hit_test_borderless_resize(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    let sx = (lparam & 0xFFFF) as i16 as i32;
    let sy = ((lparam >> 16) & 0xFFFF) as i16 as i32;
    let mut r = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    GetWindowRect(hwnd, &mut r);
    let left = sx - r.left < RESIZE_BORDER_PX;
    let right = r.right - sx < RESIZE_BORDER_PX;
    let top = sy - r.top < RESIZE_BORDER_PX;
    let bottom = r.bottom - sy < RESIZE_BORDER_PX;

    if top && left {
        HTTOPLEFT as LRESULT
    } else if top && right {
        HTTOPRIGHT as LRESULT
    } else if bottom && left {
        HTBOTTOMLEFT as LRESULT
    } else if bottom && right {
        HTBOTTOMRIGHT as LRESULT
    } else if left {
        HTLEFT as LRESULT
    } else if right {
        HTRIGHT as LRESULT
    } else if top {
        HTTOP as LRESULT
    } else if bottom {
        HTBOTTOM as LRESULT
    } else {
        HTCLIENT as LRESULT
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
        WM_NCHITTEST => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ViewerShared;
            if !ptr.is_null() {
                let is_interactive = (*ptr).nav.lock().unwrap().interactive;
                if is_interactive {
                    return hit_test_borderless_resize(hwnd, lparam);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ERASEBKGND => 1,
        WM_SIZE | WM_APP_NEW_FRAME => {
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_APP_FADE_OUT => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ViewerShared;
            if !ptr.is_null() {
                let shared = &*ptr;
                let mut f = shared.fade.lock().unwrap();
                f.phase = FadePhase::FadeOut;
                f.started_at = Instant::now();
                f.start_alpha = f.current_alpha;
                SetTimer(hwnd, FADE_TIMER_ID, 16, None);
            } else {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_TIMER => {
            if wparam == FADE_TIMER_ID {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ViewerShared;
                if !ptr.is_null() {
                    let shared = &*ptr;
                    let mut should_destroy = false;
                    let mut should_kill_timer = false;
                    let new_alpha = {
                        let mut f = shared.fade.lock().unwrap();
                        let elapsed = f.started_at.elapsed().as_secs_f32() * 1000.0;
                        match f.phase {
                            FadePhase::FadeIn => {
                                let t = (elapsed / FADE_IN_MS).clamp(0.0, 1.0);
                                let a = (f.start_alpha as f32 + (255.0 - f.start_alpha as f32) * t)
                                    .round() as u8;
                                f.current_alpha = a;
                                if t >= 1.0 {
                                    f.phase = FadePhase::None;
                                    should_kill_timer = true;
                                }
                                a
                            }
                            FadePhase::FadeOut => {
                                let t = (elapsed / FADE_OUT_MS).clamp(0.0, 1.0);
                                let a = (f.start_alpha as f32 * (1.0 - t)).round() as u8;
                                f.current_alpha = a;
                                if t >= 1.0 {
                                    f.phase = FadePhase::None;
                                    should_kill_timer = true;
                                    should_destroy = true;
                                }
                                a
                            }
                            FadePhase::None => {
                                should_kill_timer = true;
                                f.current_alpha
                            }
                        }
                    };
                    SetLayeredWindowAttributes(hwnd, 0, new_alpha, LWA_ALPHA);
                    if should_kill_timer {
                        KillTimer(hwnd, FADE_TIMER_ID);
                    }
                    if should_destroy {
                        DestroyWindow(hwnd);
                    }
                }
            }
            0
        }
        WM_APP_CLOSE_WIN | WM_CLOSE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ViewerShared;
            if !ptr.is_null() {
                let shared = &*ptr;
                shared.stop.store(true, Ordering::Relaxed);
                shared.kill_all_children();
            }
            DestroyWindow(hwnd);
            0
        }
        WM_MOUSEWHEEL => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ViewerShared;
            if !ptr.is_null() {
                let shared = &*ptr;
                let delta = ((wparam >> 16) as i16) as f32 / 120.0;
                let mut pt = POINT {
                    x: (lparam & 0xFFFF) as i16 as i32,
                    y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
                };
                ScreenToClient(hwnd, &mut pt);
                let mut client = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                GetClientRect(hwnd, &mut client);
                let dst_w = (client.right - client.left).max(1) as u32;
                let dst_h = (client.bottom - client.top).max(1) as u32;
                let mut nav = shared.nav.lock().unwrap();
                if nav.interactive {
                    let factor = 1.15_f32.powf(delta);
                    if let Some((sw, sh)) = nav.source_yuv.as_ref().map(|y| (y.width, y.height)) {
                        nav.view.zoom_around_screen_px(
                            factor,
                            pt.x as f32,
                            pt.y as f32,
                            sw,
                            sh,
                            dst_w,
                            dst_h,
                        );
                    }
                    drop(nav);
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
            }
            0
        }
        WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ViewerShared;
            if !ptr.is_null() {
                let shared = &*ptr;
                let mx = (lparam & 0xFFFF) as i16 as i32;
                let my = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let mut spt = POINT { x: mx, y: my };
                ClientToScreen(hwnd, &mut spt);
                let ctrl_down = (wparam & MK_CONTROL_FLAG) != 0
                    || (GetAsyncKeyState(VK_CONTROL as i32) as u16 & 0x8000) != 0;
                let rbtn_down = (wparam & MK_RBUTTON_FLAG) != 0
                    || (GetAsyncKeyState(VK_RBUTTON as i32) as u16 & 0x8000) != 0;

                let mut nav = shared.nav.lock().unwrap();
                if nav.interactive {
                    nav.drag_mode = if ctrl_down {
                        NavDragMode::Zoom
                    } else if msg == WM_RBUTTONDOWN || rbtn_down {
                        NavDragMode::Rotate
                    } else if msg == WM_MBUTTONDOWN || (wparam & MK_MBUTTON_FLAG) != 0 {
                        NavDragMode::PanVideo
                    } else {
                        NavDragMode::MoveWindow
                    };
                    nav.last_client_x = mx;
                    nav.last_client_y = my;
                    nav.last_screen_x = spt.x;
                    nav.last_screen_y = spt.y;
                    nav.anchor_px_x = mx as f32;
                    nav.anchor_px_y = my as f32;
                    drop(nav);
                    set_capture(hwnd);
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ViewerShared;
            if !ptr.is_null() {
                let shared = &*ptr;
                let mx = (lparam & 0xFFFF) as i16 as i32;
                let my = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let mut spt = POINT { x: mx, y: my };
                ClientToScreen(hwnd, &mut spt);
                let mut client = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                GetClientRect(hwnd, &mut client);
                let dst_w = (client.right - client.left).max(1) as u32;
                let dst_h = (client.bottom - client.top).max(1) as u32;

                let ctrl_down = (wparam & MK_CONTROL_FLAG) != 0
                    || (GetAsyncKeyState(VK_CONTROL as i32) as u16 & 0x8000) != 0;
                // Pen barrel button mapped to right-click can arrive via MK_RBUTTON/VK_RBUTTON
                // even when Windows Ink routed the initial down through WM_LBUTTONDOWN.
                let rbtn_down = (wparam & MK_RBUTTON_FLAG) != 0
                    || (GetAsyncKeyState(VK_RBUTTON as i32) as u16 & 0x8000) != 0;

                let mut nav = shared.nav.lock().unwrap();
                if nav.interactive {
                    let cdx = (mx - nav.last_client_x) as f32;
                    let cdy = (my - nav.last_client_y) as f32;
                    let sdx = spt.x - nav.last_screen_x;
                    let sdy = spt.y - nav.last_screen_y;
                    nav.last_client_x = mx;
                    nav.last_client_y = my;
                    nav.last_screen_x = spt.x;
                    nav.last_screen_y = spt.y;

                    // Dynamically honor pen barrel-button / right-button even mid-drag
                    let effective_mode = if ctrl_down && (nav.drag_mode != NavDragMode::None || cdy.abs() > 0.0) {
                        NavDragMode::Zoom
                    } else if nav.drag_mode != NavDragMode::None && rbtn_down {
                        NavDragMode::Rotate
                    } else {
                        nav.drag_mode
                    };

                    if effective_mode == NavDragMode::MoveWindow {
                        drop(nav);
                        let mut wr = RECT {
                            left: 0,
                            top: 0,
                            right: 0,
                            bottom: 0,
                        };
                        GetWindowRect(hwnd, &mut wr);
                        let mut cur = POINT { x: 0, y: 0 };
                        GetCursorPos(&mut cur);
                        if sdx != 0 || sdy != 0 {
                            SetWindowPos(
                                hwnd,
                                std::ptr::null_mut(),
                                wr.left + sdx,
                                wr.top + sdy,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                            );
                            // Keep screen tracking synced after moving the window origin.
                            let mut st = (*ptr).nav.lock().unwrap();
                            st.last_screen_x = cur.x;
                            st.last_screen_y = cur.y;
                        }
                    } else if effective_mode != NavDragMode::None {
                        if let Some((sw, sh)) = nav.source_yuv.as_ref().map(|y| (y.width, y.height))
                        {
                            match effective_mode {
                                NavDragMode::PanVideo => {
                                    nav.view.pan_by_screen_px(cdx, cdy, sw, sh, dst_w, dst_h);
                                }
                                NavDragMode::Zoom => {
                                    let factor = (-cdy * 0.008).exp();
                                    let ax = nav.anchor_px_x;
                                    let ay = nav.anchor_px_y;
                                    nav.view.zoom_around_screen_px(
                                        factor, ax, ay, sw, sh, dst_w, dst_h,
                                    );
                                }
                                NavDragMode::Rotate => {
                                    let mut deg = nav.view.rotation_deg + cdx * 0.25;
                                    while deg > 180.0 {
                                        deg -= 360.0;
                                    }
                                    while deg < -180.0 {
                                        deg += 360.0;
                                    }
                                    nav.view.rotation_deg = deg;
                                }
                                NavDragMode::MoveWindow | NavDragMode::None => {}
                            }
                        }
                        drop(nav);
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                }
            }
            0
        }
        WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ViewerShared;
            if !ptr.is_null() {
                let shared = &*ptr;
                let mut nav = shared.nav.lock().unwrap();
                if nav.drag_mode != NavDragMode::None {
                    nav.drag_mode = NavDragMode::None;
                    drop(nav);
                    release_capture();
                }
            }
            0
        }
        WM_KEYDOWN => {
            if wparam == 0x46 {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ViewerShared;
                if !ptr.is_null() {
                    let shared = &*ptr;
                    let mut nav = shared.nav.lock().unwrap();
                    if nav.interactive {
                        nav.view.reset();
                        drop(nav);
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                }
            }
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
                let dst_w = (client.right - client.left).max(1) as u32;
                let dst_h = (client.bottom - client.top).max(1) as u32;

                let (is_interactive, current_zoom, current_rot, interactive_bgra) = {
                    let nav = shared.nav.lock().unwrap();
                    let bgra = if nav.interactive {
                        nav.source_yuv
                            .as_ref()
                            .map(|yuv| yuv420_to_bgra_cover(yuv, &nav.view, dst_w, dst_h))
                    } else {
                        None
                    };
                    (nav.interactive, nav.view.zoom, nav.view.rotation_deg, bgra)
                };

                let mut drew_video = false;
                if let Some(bgra) = interactive_bgra {
                    blit_top_down_bgra(hdc, dst_w, dst_h, dst_w, dst_h, &bgra);
                    drew_video = true;
                } else if !is_interactive {
                    let guard = shared.frame.lock().unwrap();
                    let expected = (guard.width as usize) * (guard.height as usize) * 4;
                    if guard.width > 0 && guard.height > 0 && guard.bgra.len() == expected {
                        blit_top_down_bgra(hdc, dst_w, dst_h, guard.width, guard.height, &guard.bgra);
                        drew_video = true;
                    }
                }

                if !drew_video {
                    let bg_brush = CreateSolidBrush(0x0018_1818);
                    FillRect(hdc, &client, bg_brush);
                    DeleteObject(bg_brush as _);

                    let msg = shared.status_text.lock().unwrap().clone();
                    let mut wmsg = to_wide(&msg);
                    SetBkMode(hdc, TRANSPARENT as i32);
                    SetTextColor(hdc, 0x00F0_F0F0);
                    let mut tr = client;
                    DrawTextW(
                        hdc,
                        wmsg.as_mut_ptr(),
                        -1,
                        &mut tr,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }

                if is_interactive && (client.bottom - client.top) >= 80 {
                    let bar_h = 28;
                    let mut bar = RECT {
                        left: client.left,
                        top: client.bottom - bar_h,
                        right: client.right,
                        bottom: client.bottom,
                    };
                    let bar_brush = CreateSolidBrush(0x0024_1F1C);
                    FillRect(hdc, &bar, bar_brush);
                    DeleteObject(bar_brush as _);

                    let hint = format!(
                        "Drag: Move Window  |  Mid-Drag: Move Video  |  Ctrl+Up/Down: Zoom  |  Right-Drag: Rotate  |  F: Reset  ({current_zoom:.2}x, {current_rot:.1}°)"
                    );
                    let mut whint = to_wide(&hint);
                    SetBkMode(hdc, TRANSPARENT as i32);
                    SetTextColor(hdc, 0x00FA_E5D5);
                    DrawTextW(
                        hdc,
                        whint.as_mut_ptr(),
                        -1,
                        &mut bar,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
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
                shared.stop.store(true, Ordering::Relaxed);
                shared.hwnd.store(0, Ordering::Relaxed);
                shared.kill_all_children();
            }
            KillTimer(hwnd, FADE_TIMER_ID);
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

unsafe fn blit_top_down_bgra(
    hdc: HDC,
    dst_w: u32,
    dst_h: u32,
    src_w: u32,
    src_h: u32,
    bgra: &[u8],
) {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: src_w as i32,
            biHeight: -(src_h as i32),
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
        dst_w as i32,
        dst_h as i32,
        0,
        0,
        src_w as i32,
        src_h as i32,
        bgra.as_ptr() as *const _,
        &bmi,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
}

struct MonitorSearch {
    target_device: String,
    matched_rect: Option<RECT>,
    primary_rect: Option<RECT>,
}

fn wide_z_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

unsafe extern "system" fn enum_monitors_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let state = &mut *(lparam as *mut MonitorSearch);
    let mut info: MONITORINFOEXW = std::mem::zeroed();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(hmon, &mut info as *mut _ as *mut MONITORINFO) != 0 {
        let dev = wide_z_to_string(&info.szDevice);
        if dev == state.target_device {
            state.matched_rect = Some(info.monitorInfo.rcMonitor);
        }
        if (info.monitorInfo.dwFlags & 1) != 0 {
            state.primary_rect = Some(info.monitorInfo.rcMonitor);
        } else if state.primary_rect.is_none() {
            state.primary_rect = Some(info.monitorInfo.rcMonitor);
        }
    }
    1
}

pub fn resolve_popup_geometry(cfg: &Config) -> WindowGeometry {
    if let Some(ref rg) = cfg.popup.ratio_geometry {
        let mut search = MonitorSearch {
            target_device: rg.monitor_device.clone(),
            matched_rect: None,
            primary_rect: None,
        };
        unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(enum_monitors_cb),
                &mut search as *mut _ as LPARAM,
            );
        }
        if let Some(mon) = search.matched_rect.or(search.primary_rect) {
            let mw = (mon.right - mon.left).max(1) as f32;
            let mh = (mon.bottom - mon.top).max(1) as f32;
            let x = mon.left + (rg.rel_x * mw).round() as i32;
            let y = mon.top + (rg.rel_y * mh).round() as i32;
            let w = ((rg.rel_w * mw).round() as u32).max(120) & !1;
            let h = ((rg.rel_h * mh).round() as u32).max(90) & !1;
            return WindowGeometry {
                x,
                y,
                width: w.max(120),
                height: h.max(90),
            };
        }
    }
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

            // Both motion popup AND placement window are borderless WS_POPUP with zero title bar!
            let mut ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
            if borderless_overlay {
                ex |= WS_EX_NOACTIVATE | WS_EX_LAYERED;
                if click_through {
                    ex |= WS_EX_TRANSPARENT;
                }
            }

            let raw_param = Arc::into_raw(Arc::clone(&shared));
            let hwnd = CreateWindowExW(
                ex,
                class_name.as_ptr(),
                win_title.as_ptr(),
                WS_POPUP,
                geom.x,
                geom.y,
                geom.width as i32,
                geom.height as i32,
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

            if borderless_overlay {
                let fade_enabled = shared.fade.lock().unwrap().enabled;
                let start_alpha = if fade_enabled { 0u8 } else { 255u8 };
                SetLayeredWindowAttributes(hwnd, 0, start_alpha, LWA_ALPHA);
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                if fade_enabled {
                    SetTimer(hwnd, FADE_TIMER_ID, 16, None);
                }
            } else {
                ShowWindow(hwnd, 5);
            }

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    })
}

fn spawn_single_rtsp_popup_feeder(
    shared: Arc<ViewerShared>,
    cfg: Config,
    latest_yuv: Option<SharedYuvFrame>,
    out_w: u32,
    out_h: u32,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let w = (out_w & !1).max(2);
        let h = (out_h & !1).max(2);
        let view = cfg.popup.view;

        // 1. Prefer daemon's in-process SharedYuvFrame (instant, 0 extra connections).
        if let Some(ref yuv_src) = latest_yuv {
            let mut last_seq = 0u64;
            while !shared.stop.load(Ordering::Relaxed) && shared.alive.load(Ordering::Relaxed) {
                let maybe_frame = {
                    let guard = yuv_src.lock().unwrap();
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
                    let bgra = yuv420_to_bgra_cover(&f, &view, w, h);
                    shared.push_bgra_frame(w, h, bgra);
                }
                thread::sleep(Duration::from_millis(20));
            }
            return;
        }

        // 2. Otherwise read daemon's RAM Shared Memory (`Local\GateWatchLiveYuv`)!
        if let Some(shm) = ShmReader::open() {
            let mut last_seq = 0u64;
            let mut got_shm = false;
            let start = Instant::now();
            while !shared.stop.load(Ordering::Relaxed) && shared.alive.load(Ordering::Relaxed) {
                if let Some(f) = shm.try_read_if_newer(last_seq) {
                    last_seq = f.seq;
                    got_shm = true;
                    let bgra = yuv420_to_bgra_cover(&f, &view, w, h);
                    shared.push_bgra_frame(w, h, bgra);
                } else if !got_shm && start.elapsed() > Duration::from_millis(600) {
                    break;
                } else {
                    thread::sleep(Duration::from_millis(20));
                }
            }
            if got_shm || shared.stop.load(Ordering::Relaxed) || !shared.alive.load(Ordering::Relaxed)
            {
                return;
            }
        }

        // 3. Fallback: direct TCP RTSP ffmpeg pipe if daemon isn't running yet.
        let Some(ffmpeg) = cfg.resolve_ffmpeg() else {
            shared.set_status("ffmpeg.exe not found — check FFmpeg tab.");
            return;
        };
        let Some(ffprobe) = cfg.resolve_ffprobe() else {
            shared.set_status("ffprobe.exe not found alongside ffmpeg.exe.");
            return;
        };
        let Ok((raw_w, raw_h)) =
            probe_rtsp_resolution(&ffprobe, &cfg.stream.rtsp_url, cfg.stream.stream_timeout_seconds)
        else {
            shared.set_status("Failed probing RTSP stream.");
            return;
        };
        let rw = (raw_w & !1).max(2);
        let rh = (raw_h & !1).max(2);
        let Ok(input_args) =
            build_ffmpeg_rtsp_tcp_args(&cfg.stream.rtsp_url, cfg.stream.stream_timeout_seconds)
        else {
            return;
        };

        let mut args = vec!["-hide_banner".into(), "-loglevel".into(), "error".into()];
        args.extend(input_args);
        args.extend([
            "-vf".into(),
            format!("scale={rw}:{rh},format=yuv420p"),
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
            shared.register_child(child);
            let y_len = (rw as usize) * (rh as usize);
            let mut buf = vec![0u8; y_len + y_len / 2];
            let mut seq = 0u64;
            while !shared.stop.load(Ordering::Relaxed) && shared.alive.load(Ordering::Relaxed) {
                if stdout.read_exact(&mut buf).is_err() {
                    break;
                }
                seq += 1;
                let yuv = YuvFrame {
                    seq,
                    width: rw,
                    height: rh,
                    data: buf.clone(),
                };
                let bgra = yuv420_to_bgra_cover(&yuv, &view, w, h);
                shared.push_bgra_frame(w, h, bgra);
            }
        }
        shared.kill_all_children();
    })
}

fn spawn_placement_yuv_feeder(shared: Arc<ViewerShared>, cfg: Config) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        // 1. Instant zero-connection feed from daemon's RAM shared memory!
        if let Some(shm) = ShmReader::open() {
            let mut last_seq = 0u64;
            let mut got_shm = false;
            let start = Instant::now();
            while !shared.stop.load(Ordering::Relaxed) && shared.alive.load(Ordering::Relaxed) {
                if let Some(yuv) = shm.try_read_if_newer(last_seq) {
                    last_seq = yuv.seq;
                    got_shm = true;
                    shared.push_placement_yuv(yuv);
                } else if !got_shm && start.elapsed() > Duration::from_millis(600) {
                    break;
                } else {
                    thread::sleep(Duration::from_millis(20));
                }
            }
            if got_shm || shared.stop.load(Ordering::Relaxed) || !shared.alive.load(Ordering::Relaxed)
            {
                return;
            }
        }

        // 2. Fallback: open TCP RTSP directly if daemon isn't streaming yet.
        let Some(ffmpeg) = cfg.resolve_ffmpeg() else {
            shared.set_status("ffmpeg.exe not found — check FFmpeg tab.");
            return;
        };
        let Some(ffprobe) = cfg.resolve_ffprobe() else {
            shared.set_status("ffprobe.exe not found alongside ffmpeg.exe.");
            return;
        };
        shared.set_status("Connecting to RTSP stream...");
        let (raw_w, raw_h) = match probe_rtsp_resolution(
            &ffprobe,
            &cfg.stream.rtsp_url,
            cfg.stream.stream_timeout_seconds,
        ) {
            Ok(res) => res,
            Err(e) => {
                shared.set_status(format!("Stream error: {e}"));
                return;
            }
        };
        let (w, h) = if raw_w > 1280 {
            let nh = ((raw_h as f32 * (1280.0 / raw_w as f32)).round() as u32) & !1;
            (1280u32, nh.max(2))
        } else {
            ((raw_w & !1).max(2), (raw_h & !1).max(2))
        };
        let Ok(input_args) =
            build_ffmpeg_rtsp_tcp_args(&cfg.stream.rtsp_url, cfg.stream.stream_timeout_seconds)
        else {
            shared.set_status("RTSP URL is empty.");
            return;
        };
        let mut args = vec!["-hide_banner".into(), "-loglevel".into(), "error".into()];
        args.extend(input_args);
        args.extend([
            "-vf".into(),
            format!("fps=20,scale={w}:{h},format=yuv420p"),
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
            shared.register_child(child);
            let y_len = (w as usize) * (h as usize);
            let mut buf = vec![0u8; y_len + y_len / 2];
            let mut seq = 0u64;
            while !shared.stop.load(Ordering::Relaxed) && shared.alive.load(Ordering::Relaxed) {
                if stdout.read_exact(&mut buf).is_err() {
                    if !shared.stop.load(Ordering::Relaxed) {
                        shared.set_status("Stream disconnected.");
                    }
                    break;
                }
                seq += 1;
                shared.push_placement_yuv(YuvFrame {
                    seq,
                    width: w,
                    height: h,
                    data: buf.clone(),
                });
            }
        }
        shared.kill_all_children();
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
        if !cfg.stream.is_configured() {
            return Err("RTSP URL is not configured".into());
        }
        if cfg.resolve_ffmpeg().is_none() {
            return Err("ffmpeg.exe not found".into());
        }

        let geom = resolve_popup_geometry(cfg);
        let w = (geom.width & !1).max(2);
        let h = (geom.height & !1).max(2);

        let initial_bgra = if let Some(ref yuv_arc) = latest_yuv {
            let guard = yuv_arc.lock().unwrap();
            if let Some(ref f) = *guard {
                yuv420_to_bgra_cover(f, &cfg.popup.view, w, h)
            } else {
                solid_dark_bgra(w, h)
            }
        } else if let Some(shm) = ShmReader::open() {
            if let Some(f) = shm.try_read_if_newer(0) {
                yuv420_to_bgra_cover(&f, &cfg.popup.view, w, h)
            } else {
                solid_dark_bgra(w, h)
            }
        } else {
            solid_dark_bgra(w, h)
        };

        let shared = ViewerShared::new(
            w,
            h,
            initial_bgra,
            false,
            cfg.popup.view,
            cfg.popup.fade_enabled,
        );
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
        let feed_thread =
            spawn_single_rtsp_popup_feeder(Arc::clone(&shared), cfg.clone(), latest_yuv, w, h);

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
        self.shared.request_close(true);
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
}

impl ViewerPlacementSession {
    pub fn start(cfg: &Config) -> Result<Self, String> {
        if !cfg.stream.is_configured() {
            return Err("Configure an RTSP URL first before placing the window.".into());
        }
        if cfg.resolve_ffmpeg().is_none() {
            return Err("ffmpeg.exe not found".into());
        }

        let geom = resolve_popup_geometry(cfg);
        let w = (geom.width & !1).max(2);
        let h = (geom.height & !1).max(2);
        let shared = ViewerShared::new(w, h, solid_dark_bgra(w, h), true, cfg.popup.view, false);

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
            "GateWatch Placement".into(),
        );
        let feed_thread = spawn_placement_yuv_feeder(Arc::clone(&shared), cfg.clone());

        Ok(Self {
            shared,
            ui_thread: Some(ui_thread),
            feed_thread: Some(feed_thread),
        })
    }

    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::Relaxed)
    }

    pub fn capture_and_close(
        mut self,
    ) -> Result<(WindowGeometry, Option<RatioGeometry>, ViewTransform), String> {
        let hwnd = self.shared.hwnd.load(Ordering::Relaxed);
        if hwnd == 0 || !self.shared.alive.load(Ordering::Relaxed) {
            self.cleanup();
            return Err("Placement window was closed before saving.".into());
        }
        let (geom, ratio) = capture_window_geometry_and_ratio(hwnd)
            .ok_or_else(|| "Failed reading placement window rectangle".to_string())?;
        let view = self.shared.nav.lock().unwrap().view;
        self.cleanup();
        Ok((geom, ratio, view))
    }

    pub fn cancel(mut self) {
        self.cleanup();
    }

    fn cleanup(&mut self) {
        self.shared.request_close(false);
        if let Some(h) = self.ui_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.feed_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for ViewerPlacementSession {
    fn drop(&mut self) {
        self.cleanup();
    }
}

pub fn capture_window_geometry_and_ratio(
    hwnd: isize,
) -> Option<(WindowGeometry, Option<RatioGeometry>)> {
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
        let w = ((rect.right - rect.left).max(120) as u32) & !1;
        let h = ((rect.bottom - rect.top).max(90) as u32) & !1;
        let geom = WindowGeometry {
            x: top_left.x,
            y: top_left.y,
            width: w.max(120),
            height: h.max(90),
        };

        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFOEXW = std::mem::zeroed();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        let ratio = if !hmon.is_null()
            && GetMonitorInfoW(hmon, &mut info as *mut _ as *mut MONITORINFO) != 0
        {
            let mon = info.monitorInfo.rcMonitor;
            let mw = (mon.right - mon.left).max(1) as f32;
            let mh = (mon.bottom - mon.top).max(1) as f32;
            Some(RatioGeometry {
                monitor_device: wide_z_to_string(&info.szDevice),
                rel_x: (geom.x - mon.left) as f32 / mw,
                rel_y: (geom.y - mon.top) as f32 / mh,
                rel_w: geom.width as f32 / mw,
                rel_h: geom.height as f32 / mh,
            })
        } else {
            None
        };

        Some((geom, ratio))
    }
}
