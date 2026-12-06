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
const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
#[cfg(windows)]
const RUN_VALUE_NAME: &str = "StarkQuotaPanel";

#[cfg(windows)]
pub fn is_startup_enabled() -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ};

    let subkey: Vec<u16> = std::ffi::OsStr::new(RUN_SUBKEY)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let val_name: Vec<u16> = std::ffi::OsStr::new(RUN_VALUE_NAME)
        .encode_wide()
        .chain(Some(0))
        .collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let res = RegQueryValueExW(hkey, PCWSTR(val_name.as_ptr()), None, None, None, None).is_ok();
        let _ = RegCloseKey(hkey);
        res
    }
}

#[cfg(windows)]
pub fn set_startup_enabled(enable: bool) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_SZ,
    };

    let subkey: Vec<u16> = std::ffi::OsStr::new(RUN_SUBKEY)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let val_name: Vec<u16> = std::ffi::OsStr::new(RUN_VALUE_NAME)
        .encode_wide()
        .chain(Some(0))
        .collect();

    unsafe {
        let mut hkey = HKEY::default();
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
        .ok()
        .map_err(|e| format!("Registry open failed: {e}"))?;

        let result = if enable {
            let exe = std::env::current_exe()
                .map_err(|e| format!("Cannot resolve current_exe: {e}"))?;
            let quoted = format!("\"{}\"", exe.display());
            let data: Vec<u16> = std::ffi::OsStr::new(&quoted)
                .encode_wide()
                .chain(Some(0))
                .collect();
            let byte_slice = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
            RegSetValueExW(
                hkey,
                PCWSTR(val_name.as_ptr()),
                Some(0),
                REG_SZ,
                Some(byte_slice),
            )
            .ok()
            .map_err(|e| format!("Registry set failed: {e}"))
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
            Ok(())
        };

        let _ = RegCloseKey(hkey);
        result
    }
}
