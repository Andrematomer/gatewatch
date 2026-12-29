//! Lock-free, RAM-only Windows Named Shared Memory buffer (`Local\GateWatchLiveYuv`)
//! so `--picker` (`Zones`, `Place / Resize Popup`, `Test Popup`) can display the
//! daemon's already-live YUV420p stream instantly with zero extra RTSP connections
//! and zero disk writes.

use crate::detector::YuvFrame;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{fence, Ordering};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ,
    FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};

const SHM_NAME: &str = "Local\\GateWatchLiveYuv";
const MAGIC: u32 = 0x4757_5348; // "GWSH"
const HEADER_SIZE: usize = 32;
// Fits up to 2560x1440 YUV420p (~5.5 MB) with room to spare.
const MAX_PAYLOAD_SIZE: usize = 12 * 1024 * 1024;
const TOTAL_SIZE: usize = HEADER_SIZE + MAX_PAYLOAD_SIZE;

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub struct ShmWriter {
    handle: HANDLE,
    ptr: *mut u8,
    seq: u64,
}

unsafe impl Send for ShmWriter {}

impl ShmWriter {
    pub fn create() -> Option<Self> {
        let name = to_wide(SHM_NAME);
        unsafe {
            let handle = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                TOTAL_SIZE as u32,
                name.as_ptr(),
            );
            if handle.is_null() {
                return None;
            }
            let view = MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, TOTAL_SIZE);
            if view.Value.is_null() {
                CloseHandle(handle);
                return None;
            }
            let ptr = view.Value as *mut u8;
            // Initialize magic header
            std::ptr::write_unaligned(ptr as *mut u32, MAGIC);
            std::ptr::write_unaligned(ptr.add(8) as *mut u64, 0u64);
            Some(Self {
                handle,
                ptr,
                seq: 0,
            })
        }
    }

    pub fn publish(&mut self, yuv: &YuvFrame) {
        if yuv.data.len() > MAX_PAYLOAD_SIZE || yuv.data.is_empty() {
            return;
        }
        unsafe {
            // Seqlock: odd seq while writing, even seq when complete.
            self.seq = self.seq.wrapping_add(2);
            let writing_seq = self.seq.wrapping_sub(1);
            std::ptr::write_volatile(self.ptr.add(8) as *mut u64, writing_seq);
            fence(Ordering::Release);

            std::ptr::write_unaligned(self.ptr.add(16) as *mut u32, yuv.width);
            std::ptr::write_unaligned(self.ptr.add(20) as *mut u32, yuv.height);
            std::ptr::write_unaligned(self.ptr.add(24) as *mut u32, yuv.data.len() as u32);
            std::ptr::copy_nonoverlapping(
                yuv.data.as_ptr(),
                self.ptr.add(HEADER_SIZE),
                yuv.data.len(),
            );

            fence(Ordering::Release);
            std::ptr::write_volatile(self.ptr.add(8) as *mut u64, self.seq);
        }
    }
}

impl Drop for ShmWriter {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.ptr as *mut _,
            });
            CloseHandle(self.handle);
        }
    }
}

pub struct ShmReader {
    handle: HANDLE,
    ptr: *const u8,
}

unsafe impl Send for ShmReader {}

impl ShmReader {
    pub fn open() -> Option<Self> {
        let name = to_wide(SHM_NAME);
        unsafe {
            let handle = OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr());
            if handle.is_null() {
                return None;
            }
            let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, TOTAL_SIZE);
            if view.Value.is_null() {
                CloseHandle(handle);
                return None;
            }
            let ptr = view.Value as *const u8;
            let magic = std::ptr::read_unaligned(ptr as *const u32);
            if magic != MAGIC {
                UnmapViewOfFile(view);
                CloseHandle(handle);
                return None;
            }
            Some(Self { handle, ptr })
        }
    }

    pub fn try_read_if_newer(&self, last_seq: u64) -> Option<YuvFrame> {
        unsafe {
            let seq1 = std::ptr::read_volatile(self.ptr.add(8) as *const u64);
            if seq1 == 0 || (seq1 & 1) == 1 || seq1 == last_seq {
                return None;
            }
            fence(Ordering::Acquire);

            let width = std::ptr::read_unaligned(self.ptr.add(16) as *const u32);
            let height = std::ptr::read_unaligned(self.ptr.add(20) as *const u32);
            let data_len = std::ptr::read_unaligned(self.ptr.add(24) as *const u32) as usize;
            if data_len == 0 || data_len > MAX_PAYLOAD_SIZE || width < 2 || height < 2 {
                return None;
            }
            let expected = (width as usize) * (height as usize) * 3 / 2;
            if data_len < expected {
                return None;
            }

            let mut data = vec![0u8; expected];
            std::ptr::copy_nonoverlapping(self.ptr.add(HEADER_SIZE), data.as_mut_ptr(), expected);

            fence(Ordering::Acquire);
            let seq2 = std::ptr::read_volatile(self.ptr.add(8) as *const u64);
            if seq1 != seq2 {
                return None;
            }
            Some(YuvFrame {
                seq: seq2,
                width,
                height,
                data,
            })
        }
    }
}

impl Drop for ShmReader {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.ptr as *mut _,
            });
            CloseHandle(self.handle);
        }
    }
}
