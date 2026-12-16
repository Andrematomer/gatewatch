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

fn enable_per_monitor_dpi() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn acquire_daemon_mutex() -> bool {
    let name: Vec<u16> = OsStr::new("Local\\GateWatchDaemonMutex")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        !handle.is_null() && GetLastError() != ERROR_ALREADY_EXISTS
    }
}

fn main() {
    enable_per_monitor_dpi();

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--picker") {
        if let Err(e) = picker::run_picker() {
            eprintln!("{e}");
        }
        return;
    }

    if !acquire_daemon_mutex() {
        // Already running in tray: open the Visual Picker instead of starting a duplicate daemon.
        if let Ok(exe) = std::env::current_exe() {
            let _ = Command::new(exe).arg("--picker").spawn();
        }
        return;
    }

    if let Err(e) = tray::run_daemon() {
        eprintln!("{e}");
    }
}
