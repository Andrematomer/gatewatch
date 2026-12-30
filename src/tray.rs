use crate::config::{file_mtime, Config};
use crate::debug_shot::save_debug_screenshot;
use crate::detector::{spawn_watcher, SharedYuvFrame, WatcherControl, WatcherEvent};
use crate::startup;
use crate::viewer::ViewerPopup;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    ExtractIconExW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO,
    NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, LoadIconW, PostMessageW, PostQuitMessage,
    RegisterClassW, SetForegroundWindow, SetTimer, TrackPopupMenu, TranslateMessage, CW_USEDEFAULT,
    IDI_APPLICATION, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_APP, WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK, WM_NULL,
    WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const TIMER_TICK_ID: usize = 1;
const TRAY_UID: u32 = 1;

const ID_STATUS: usize = 1001;
const ID_OPEN_PICKER: usize = 1002;
const ID_TEST_POPUP: usize = 1003;
const ID_CLOSE_POPUP: usize = 1004;
const ID_TOGGLE_PAUSE: usize = 1005;
const ID_TOGGLE_STARTUP: usize = 1006;
const ID_EXIT: usize = 1007;

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

struct DaemonState {
    cfg_path: PathBuf,
    last_cfg_mtime: Option<SystemTime>,
    ctrl: Arc<WatcherControl>,
    latest_yuv: SharedYuvFrame,
    rx: Receiver<WatcherEvent>,
    status_text: String,
    active_popup: Option<ViewerPopup>,
    cooldown_until: Option<Instant>,
    hwnd: HWND,
}

impl DaemonState {
    fn tick(&mut self) {
        let curr_mtime = file_mtime(&self.cfg_path);
        if curr_mtime != self.last_cfg_mtime {
            if let Ok(new_cfg) = Config::load_from(&self.cfg_path) {
                *self.ctrl.config.lock().unwrap() = new_cfg;
                self.ctrl.reload.store(true, Ordering::Relaxed);
                self.last_cfg_mtime = curr_mtime;
            }
        }

        if let Some(popup) = self.active_popup.take() {
            if popup.is_expired() || !popup.is_alive() {
                let cd = self.ctrl.config.lock().unwrap().popup.cooldown_seconds;
                popup.close();
                if cd > 0 {
                    self.cooldown_until = Some(Instant::now() + Duration::from_secs(cd));
                }
                self.update_tray_tooltip();
            } else {
                self.active_popup = Some(popup);
            }
        }

        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                WatcherEvent::Status(s) => {
                    if self.status_text != s {
                        self.status_text = s;
                        self.update_tray_tooltip();
                    }
                }
                WatcherEvent::DisconnectedAlert(msg) => {
                    self.status_text = "Camera disconnected (retrying...)".to_string();
                    self.update_tray_tooltip();
                    show_tray_notification(
                        self.hwnd,
                        "GateWatch — Camera Disconnected",
                        &msg,
                        true,
                    );
                }
                WatcherEvent::Reconnected => {
                    show_tray_notification(
                        self.hwnd,
                        "GateWatch — Reconnected",
                        "Camera stream restored and monitoring resumed.",
                        false,
                    );
                }
                WatcherEvent::Motion {
                    active_zones,
                    max_zone_ratio,
                    outside_ratio,
                    trigger_frame,
                } => {
                    if self.ctrl.paused.load(Ordering::Relaxed) {
                        continue;
                    }
                    let cfg = self.ctrl.config.lock().unwrap().clone();
                    let fresh_cfg = Config::load_from(&self.cfg_path).unwrap_or(cfg);

                    if let Some(ref mut popup) = self.active_popup {
                        if fresh_cfg.popup.extend_on_motion {
                            popup.extend(fresh_cfg.popup.duration_seconds);
                        }
                    } else {
                        let in_cooldown = self
                            .cooldown_until
                            .map(|t| Instant::now() < t)
                            .unwrap_or(false);
                        if !in_cooldown {
                            if fresh_cfg.debug.save_screenshot_on_trigger {
                                let shot_cfg = fresh_cfg.clone();
                                let zones_copy = active_zones.clone();
                                std::thread::spawn(move || {
                                    save_debug_screenshot(
                                        &shot_cfg,
                                        &trigger_frame,
                                        &zones_copy,
                                        max_zone_ratio,
                                        outside_ratio,
                                    );
                                });
                            }
                            match ViewerPopup::spawn(
                                &fresh_cfg,
                                Some(Arc::clone(&self.latest_yuv)),
                                None,
                            ) {
                                Ok(popup) => {
                                    let zone_label = active_zones
                                        .first()
                                        .map(|z| format!("Monitoring (Zone #{})", z + 1))
                                        .unwrap_or_else(|| "Monitoring".to_string());
                                    self.status_text = zone_label;
                                    self.active_popup = Some(popup);
                                    self.update_tray_tooltip();
                                }
                                Err(e) => {
                                    self.status_text = format!("Popup error: {e}");
                                    self.update_tray_tooltip();
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn update_tray_tooltip(&self) {
        let state_label = if self.active_popup.is_some() {
            "Popup Active"
        } else {
            &self.status_text
        };
        let tip = format!("GateWatch — {state_label}");
        set_tray_tooltip(self.hwnd, &tip);
    }

    fn spawn_picker(&self) {
        if let Ok(exe) = std::env::current_exe() {
            let _ = Command::new(exe)
                .arg("--picker")
                .creation_flags(0)
                .spawn();
        }
    }

    fn show_context_menu(&self) {
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            let paused = self.ctrl.paused.load(Ordering::Relaxed);
            let status_line = if self.active_popup.is_some() {
                "GateWatch: Popup Active".to_string()
            } else {
                format!("GateWatch: {}", self.status_text)
            };

            let w_status = to_wide(&status_line);
            let w_picker = to_wide("Configure (Visual Picker && Settings)...");
            let w_test = to_wide("Test Popup");
            let w_close = to_wide("Close Active Popup");
            let w_pause = to_wide(if paused {
                "Resume Monitoring"
            } else {
                "Pause Monitoring"
            });
            let w_startup = to_wide("Start with Windows");
            let w_exit = to_wide("Exit");

            AppendMenuW(menu, MF_STRING | MF_GRAYED, ID_STATUS, w_status.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(menu, MF_STRING, ID_OPEN_PICKER, w_picker.as_ptr());
            AppendMenuW(menu, MF_STRING, ID_TEST_POPUP, w_test.as_ptr());
            if self.active_popup.is_some() {
                AppendMenuW(menu, MF_STRING, ID_CLOSE_POPUP, w_close.as_ptr());
            }
            AppendMenuW(menu, MF_STRING, ID_TOGGLE_PAUSE, w_pause.as_ptr());
            let startup_flag = if startup::is_enabled() {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING | MF_UNCHECKED
            };
            AppendMenuW(menu, startup_flag, ID_TOGGLE_STARTUP, w_startup.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(menu, MF_STRING, ID_EXIT, w_exit.as_ptr());

            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            SetForegroundWindow(self.hwnd);
            TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                std::ptr::null(),
            );
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
        }
    }
}

static mut STATE_PTR: *mut DaemonState = std::ptr::null_mut();

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER => {
            if !STATE_PTR.is_null() {
                (*STATE_PTR).tick();
            }
            0
        }
        WM_TRAY_CALLBACK => {
            let ev = (lparam & 0xFFFF) as u32;
            if ev == WM_RBUTTONUP && !STATE_PTR.is_null() {
                (*STATE_PTR).show_context_menu();
            } else if (ev == WM_LBUTTONDBLCLK || ev == NIN_BALLOONUSERCLICK) && !STATE_PTR.is_null() {
                (*STATE_PTR).spawn_picker();
            }
            0
        }
        WM_COMMAND => {
            if !STATE_PTR.is_null() {
                let st = &mut *STATE_PTR;
                let cmd_id = wparam & 0xFFFF;
                match cmd_id {
                    ID_OPEN_PICKER => st.spawn_picker(),
                    ID_TEST_POPUP => {
                        let cfg = st.ctrl.config.lock().unwrap().clone();
                        if let Some(prev) = st.active_popup.take() {
                            prev.close();
                        }
                        if let Ok(p) = ViewerPopup::spawn(
                            &cfg,
                            Some(Arc::clone(&st.latest_yuv)),
                            Some(cfg.popup.duration_seconds.max(3)),
                        ) {
                            st.active_popup = Some(p);
                            st.update_tray_tooltip();
                        }
                    }
                    ID_CLOSE_POPUP => {
                        if let Some(p) = st.active_popup.take() {
                            p.close();
                            st.update_tray_tooltip();
                        }
                    }
                    ID_TOGGLE_PAUSE => {
                        let was = st.ctrl.paused.load(Ordering::Relaxed);
                        st.ctrl.paused.store(!was, Ordering::Relaxed);
                        st.update_tray_tooltip();
                    }
                    ID_TOGGLE_STARTUP => {
                        let next = !startup::is_enabled();
                        let _ = startup::set_enabled(next);
                    }
                    ID_EXIT => {
                        st.ctrl.stop.store(true, Ordering::Relaxed);
                        if let Some(p) = st.active_popup.take() {
                            p.close();
                        }
                        DestroyWindow(hwnd);
                    }
                    _ => {}
                }
            }
            0
        }
        WM_DESTROY => {
            remove_tray_icon(hwnd);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn load_tray_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    unsafe {
        if let Ok(exe) = std::env::current_exe() {
            let wide = to_wide(&exe.to_string_lossy());
            let mut small: windows_sys::Win32::UI::WindowsAndMessaging::HICON = std::ptr::null_mut();
            let count = ExtractIconExW(wide.as_ptr(), 0, std::ptr::null_mut(), &mut small, 1);
            if count > 0 && !small.is_null() {
                return small;
            }
        }
        LoadIconW(std::ptr::null_mut(), IDI_APPLICATION)
    }
}

fn add_tray_icon(hwnd: HWND, tip: &str) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_CALLBACK;
        nid.hIcon = load_tray_icon();
        copy_tip(&mut nid.szTip, tip);
        Shell_NotifyIconW(NIM_ADD, &mut nid);
    }
}

fn set_tray_tooltip(hwnd: HWND, tip: &str) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        nid.uFlags = NIF_TIP;
        copy_tip(&mut nid.szTip, tip);
        Shell_NotifyIconW(NIM_MODIFY, &mut nid);
    }
}

fn remove_tray_icon(hwnd: HWND) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        Shell_NotifyIconW(NIM_DELETE, &mut nid);
    }
}

fn copy_tip(buf: &mut [u16; 128], tip: &str) {
    buf.fill(0);
    for (i, ch) in tip.encode_utf16().take(127).enumerate() {
        buf[i] = ch;
    }
}

fn copy_wide_slice(buf: &mut [u16], text: &str) {
    buf.fill(0);
    if buf.is_empty() {
        return;
    }
    let max_len = buf.len() - 1;
    for (i, ch) in text.encode_utf16().take(max_len).enumerate() {
        buf[i] = ch;
    }
}

fn show_tray_notification(hwnd: HWND, title: &str, body: &str, warning: bool) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = if warning { NIIF_WARNING } else { NIIF_INFO };
        copy_wide_slice(&mut nid.szInfoTitle, title);
        copy_wide_slice(&mut nid.szInfo, body);
        Shell_NotifyIconW(NIM_MODIFY, &mut nid);
    }
}

pub fn run_daemon() -> Result<(), String> {
    let (cfg, cfg_path) = Config::load_or_create_default();
    let needs_setup = !cfg.stream.is_configured() || cfg.detection.zones.is_empty();
    let last_cfg_mtime = file_mtime(&cfg_path);

    let latest_yuv: SharedYuvFrame = Arc::new(Mutex::new(None));
    let ctrl = Arc::new(WatcherControl {
        paused: Arc::new(AtomicBool::new(false)),
        stop: Arc::new(AtomicBool::new(false)),
        reload: Arc::new(AtomicBool::new(false)),
        config: Arc::new(Mutex::new(cfg)),
        latest_yuv: Arc::clone(&latest_yuv),
    });

    let (tx, rx) = mpsc::channel();
    let watcher_handle = spawn_watcher(Arc::clone(&ctrl), tx);

    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class_name = to_wide("GateWatchTrayWindowClass");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: load_tray_icon(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            to_wide("GateWatch").as_ptr(),
            0,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return Err("Failed creating tray message window".into());
        }

        add_tray_icon(hwnd, "GateWatch — Starting...");
        SetTimer(hwnd, TIMER_TICK_ID, 200, None);

        let state = Box::new(DaemonState {
            cfg_path,
            last_cfg_mtime,
            ctrl: Arc::clone(&ctrl),
            latest_yuv,
            rx,
            status_text: "Starting...".into(),
            active_popup: None,
            cooldown_until: None,
            hwnd,
        });
        if needs_setup {
            state.spawn_picker();
        }
        STATE_PTR = Box::into_raw(state);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if !STATE_PTR.is_null() {
            let boxed = Box::from_raw(STATE_PTR);
            STATE_PTR = std::ptr::null_mut();
            drop(boxed);
        }
    }

    ctrl.stop.store(true, Ordering::Relaxed);
    let _ = watcher_handle.join();
    Ok(())
}
