//! Watch local provider caches without polling or starting provider CLIs.

use crate::config::data_dir;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    ERROR_NOTIFY_ENUM_DIR, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub const CLAUDE: usize = 1;
pub const ANTIGRAVITY: usize = 2;
const ALL_CACHES: usize = CLAUDE | ANTIGRAVITY;
const DEBOUNCE: Duration = Duration::from_millis(300);

pub struct CacheWatcher {
    stop: OwnedHandle,
    thread: Option<JoinHandle<()>>,
}

impl CacheWatcher {
    pub fn start(hwnd: HWND, message: u32) -> Option<Self> {
        let stop = unsafe { CreateEventW(None, true, false, None).ok()? };
        let stop = unsafe { OwnedHandle::from_raw_handle(stop.0) };
        let thread_stop = stop.as_raw_handle() as usize;
        let host = hwnd.0 as usize;
        let thread = thread::Builder::new()
            .name("quota-cache-watch".into())
            .spawn(move || {
                let stop = HANDLE(thread_stop as *mut _);
                let host = HWND(host as *mut _);
                let dir = data_dir();
                loop {
                    if unsafe { watch_directory(&dir, stop, host, message) }.is_ok() {
                        break;
                    }
                    if unsafe { WaitForSingleObject(stop, 500) } != WAIT_TIMEOUT {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for CacheWatcher {
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(HANDLE(self.stop.as_raw_handle()));
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

unsafe fn watch_directory(
    dir: &Path,
    stop: HANDLE,
    host: HWND,
    message: u32,
) -> windows::core::Result<()> {
    fs::create_dir_all(dir).map_err(windows::core::Error::from)?;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let directory = CreateFileW(
        PCWSTR(wide.as_ptr()),
        FILE_LIST_DIRECTORY.0,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        None,
        OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
        None,
    )?;
    let _directory = OwnedHandle::from_raw_handle(directory.0);
    let changed = CreateEventW(None, true, false, None)?;
    let _changed = OwnedHandle::from_raw_handle(changed.0);

    // The first read covers changes before the watcher started or while reconnecting.
    let mut dirty = ALL_CACHES;
    let mut deadline = Some(Instant::now() + DEBOUNCE);
    let mut buffer = [0u32; 4096]; // Win32 requires DWORD alignment.

    loop {
        let mut operation = OVERLAPPED {
            hEvent: changed,
            ..Default::default()
        };
        ReadDirectoryChangesW(
            directory,
            buffer.as_mut_ptr().cast(),
            std::mem::size_of_val(&buffer) as u32,
            false,
            FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE,
            None,
            Some(&mut operation),
            None,
        )?;

        loop {
            let timeout = deadline.map_or(INFINITE, |due| {
                due.saturating_duration_since(Instant::now()).as_millis() as u32
            });
            let wait = WaitForMultipleObjects(&[stop, changed], false, timeout);
            if wait == WAIT_TIMEOUT {
                let _ = PostMessageW(Some(host), message, WPARAM(dirty), LPARAM(0));
                dirty = 0;
                deadline = None;
                continue;
            }

            let mut bytes = 0;
            if wait.0 != WAIT_OBJECT_0.0 + 1 {
                let _ = CancelIoEx(directory, Some(&operation));
                // Keep the OVERLAPPED and the buffer alive until cancellation completes.
                let _ = GetOverlappedResult(directory, &operation, &mut bytes, true);
                return if wait == WAIT_OBJECT_0 {
                    Ok(())
                } else {
                    Err(windows::core::Error::from_thread())
                };
            }
            let files = match GetOverlappedResult(directory, &operation, &mut bytes, false) {
                Ok(()) if bytes == 0 => ALL_CACHES, // Overflow lost the individual names.
                Ok(()) => changed_caches(std::slice::from_raw_parts(
                    buffer.as_ptr().cast(),
                    bytes as usize,
                )),
                Err(err) if err.code() == ERROR_NOTIFY_ENUM_DIR.to_hresult() => ALL_CACHES,
                Err(err) => return Err(err),
            };
            if files != 0 {
                dirty |= files;
                deadline = Some(Instant::now() + DEBOUNCE);
            }
            break;
        }
    }
}

fn changed_caches(mut records: &[u8]) -> usize {
    let mut files = 0;
    // FILE_NOTIFY_INFORMATION has three DWORDs followed by a counted UTF-16 name.
    while let Some(header) = records.get(..12) {
        let next = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let length = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
        let Some(name_bytes) = records[12..].get(..length) else {
            break;
        };
        let name: Vec<u16> = name_bytes
            .chunks_exact(2)
            .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
            .collect();
        let name = String::from_utf16_lossy(&name);
        if name.eq_ignore_ascii_case("claude.json") {
            files |= CLAUDE;
        } else if name.eq_ignore_ascii_case("antigravity.json") {
            files |= ANTIGRAVITY;
        }
        if next < 12 {
            break;
        }
        let Some(rest) = records.get(next..) else {
            break;
        };
        records = rest;
    }
    files
}
