#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod detector;
mod picker;
mod startup;
mod tray;
mod viewer;

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::process::Command;
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE,
};

fn enable_per_monitor_dpi() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn acquire_named_mutex(name: &str) -> bool {
    let w = to_wide(name);
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 1, w.as_ptr());
        !handle.is_null() && GetLastError() != ERROR_ALREADY_EXISTS
    }
}

fn focus_existing_picker() {
    for candidate in ["GateWatch — Settings", "GateWatch — Zone Editor"] {
        let title = to_wide(candidate);
        unsafe {
            let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
            if !hwnd.is_null() {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
                return;
            }
        }
    }
}

fn main() {
    enable_per_monitor_dpi();

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--picker") {
        if !acquire_named_mutex("Local\\GateWatchPickerMutex") {
            focus_existing_picker();
            return;
        }
        if let Err(e) = picker::run_picker() {
            eprintln!("{e}");
        }
        return;
    }

    if !acquire_named_mutex("Local\\GateWatchDaemonMutex") {
        // Already running in tray: open or focus the single-instance Settings window.
        if let Ok(exe) = std::env::current_exe() {
            let _ = Command::new(exe).arg("--picker").spawn();
        }
        return;
    }

    if let Err(e) = tray::run_daemon() {
        eprintln!("{e}");
    }
}
