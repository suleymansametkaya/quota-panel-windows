//! Persistent application configuration and Windows Startup registry integration.

use crate::quota_io::{atomic_write_json, read_limited_json};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub show_codex: bool,
    pub show_claude: bool,
    pub show_antigravity: bool,
    pub hide_unavailable: bool,
    pub show_reset_time: bool,
    pub show_credits: bool,
    pub refresh_minutes: u32,
    pub warning_threshold: u8,
    pub notify_on_low_quota: bool,
    pub ring_provider: String,
    pub language: String,
    pub start_with_windows: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            show_codex: true,
            show_claude: true,
            show_antigravity: true,
            hide_unavailable: false,
            show_reset_time: true,
            show_credits: true,
            refresh_minutes: 5,
            warning_threshold: 30,
            notify_on_low_quota: true,
            ring_provider: "codex".to_string(),
            language: "tr".to_string(),
            start_with_windows: false,
        }
    }
}

impl AppConfig {
    pub fn is_english(&self) -> bool {
        self.language == "en"
    }

    pub fn load() -> Self {
        let path = config_path();
        let mut cfg = read_limited_json::<AppConfig>(&path).unwrap_or_default();
        cfg.refresh_minutes = cfg.refresh_minutes.clamp(1, 60);
        cfg.warning_threshold = cfg.warning_threshold.clamp(1, 90);
        if cfg.language != "tr" && cfg.language != "en" {
            cfg.language = "tr".to_string();
        }
        #[cfg(windows)]
        {
            cfg.start_with_windows = is_startup_enabled();
        }
        cfg
    }

    pub fn save(&self) -> Result<(), String> {
        let path = config_path();
        atomic_write_json(&path, self, true)
    }
}

/// Returns `%LOCALAPPDATA%\quota-panel` (or fallback under home dir).
pub fn data_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        if !local.trim().is_empty() {
            return PathBuf::from(local).join("quota-panel");
        }
    }
    home_dir().join(".quota-panel")
}

pub fn home_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if !profile.trim().is_empty() {
            return PathBuf::from(profile);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(".")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

#[cfg(windows)]
const RUN_SUBKEY: windows::core::PCWSTR =
    windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
#[cfg(windows)]
const RUN_VALUE_NAME: windows::core::PCWSTR = windows::core::w!("StarkQuotaPanel");

#[cfg(windows)]
pub fn is_startup_enabled() -> bool {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_ANY};

    let mut size = 0;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            RUN_VALUE_NAME,
            RRF_RT_ANY,
            None,
            None,
            Some(&mut size),
        )
        .is_ok()
    }
}

#[cfg(windows)]
pub fn set_startup_enabled(enable: bool) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{RegDeleteKeyValueW, HKEY_CURRENT_USER};

    if !enable {
        let result = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_SUBKEY, RUN_VALUE_NAME) };
        return if result == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            result.ok().map_err(|e| format!("Registry delete failed: {e}"))
        };
    }

    let exe = std::env::current_exe().map_err(|e| format!("Cannot resolve current_exe: {e}"))?;
    let command: Vec<u16> = std::iter::once(u16::from(b'"'))
        .chain(exe.as_os_str().encode_wide())
        .chain("\" --startup\0".encode_utf16())
        .collect();
    write_startup_command(&command)
}

/// Upgrade the legacy quoted executable command while keeping the registered path.
#[cfg(windows)]
pub fn sync_startup_command_if_enabled() {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

    const QUOTE: u16 = b'"' as u16;
    let read = |data, size| unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            RUN_VALUE_NAME,
            RRF_RT_REG_SZ,
            None,
            data,
            Some(size),
        )
    };
    let mut size = 0;
    if read(None, &mut size).is_err() || size == 0 || size > 65_536 || size % 2 != 0 {
        return;
    }
    let mut command = vec![0u16; size as usize / 2];
    if read(Some(command.as_mut_ptr().cast()), &mut size).is_err() {
        return;
    }
    command.truncate(size as usize / 2);
    if let [QUOTE, executable @ .., QUOTE, 0] = command.as_slice() {
        if !executable.is_empty() && !executable.iter().any(|&ch| ch == 0 || ch == QUOTE) {
            command.pop();
            command.extend(" --startup\0".encode_utf16());
            let _ = write_startup_command(&command);
        }
    }
}

#[cfg(windows)]
fn write_startup_command(command: &[u16]) -> Result<(), String> {
    use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};

    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            RUN_VALUE_NAME,
            REG_SZ.0,
            Some(command.as_ptr().cast()),
            size_of_val(command) as u32,
        )
        .ok()
        .map_err(|e| format!("Registry set failed: {e}"))
    }
}
