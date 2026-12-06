//! Provider discovery, bounded CREATE_NO_WINDOW subprocess execution, and idle detection.

pub mod antigravity;
pub mod claude;
pub mod codex;

use crate::config::AppConfig;
use crate::model::{now_epoch, ProviderSnapshot, Snapshot};
use crate::quota_io::MAX_JSON_BYTES;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Searches `PATH` and explicit fallback candidates for an executable file.
pub fn find_binary(env_var: Option<&str>, names: &[&str], fallbacks: &[PathBuf]) -> Option<PathBuf> {
    if let Some(var) = env_var {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    for fb in fallbacks {
        if fb.is_file() {
            return Some(fb.clone());
        }
    }

    None
}

/// Runs a command with `CREATE_NO_WINDOW`, bounded stdout (`MAX_JSON_BYTES`), and a hard timeout.
pub fn run_bounded_command(
    bin: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<(i32, Vec<u8>, u64), String> {
    let start = Instant::now();
    let mut cmd = build_command_for_path(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn {}: {e}", bin.display()))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Failed to capture stdout".to_string())?;

    let (tx, rx) = mpsc::channel::<Result<Vec<u8>, String>>();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) => {
                    let _ = tx.send(Ok(buf));
                    break;
                }
                Ok(n) => {
                    if buf.len() + n > MAX_JSON_BYTES {
                        let _ = tx.send(Err("Provider output exceeds 1 MiB limit".to_string()));
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                Err(e) => {
                    let _ = tx.send(Err(format!("Stdout read error: {e}")));
                    break;
                }
            }
        }
    });

    let deadline = Instant::now() + timeout;
    let output_bytes = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Command timed out".to_string());
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(200))) {
            Ok(res) => break res?,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Stdout reader disconnected".to_string());
            }
        }
    };

    let status = loop {
        if let Some(st) = child
            .try_wait()
            .map_err(|e| format!("Wait error: {e}"))?
        {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Process exit timed out".to_string());
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    let elapsed_ms = start.elapsed().as_millis() as u64;
    Ok((status.code().unwrap_or(-1), output_bytes, elapsed_ms))
}

/// Builds a `Command` that handles `.cmd` / `.bat` wrappers cleanly on Windows without console flash.
pub fn build_command_for_path(bin: &Path) -> Command {
    let is_cmd = bin
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
        .unwrap_or(false);
    if is_cmd {
        let mut cmd = Command::new("cmd.exe");
        cmd.arg("/C").arg(bin);
        cmd
    } else {
        Command::new(bin)
    }
}

/// Returns true if the user has been idle (no keyboard/mouse input) for more than `threshold_secs`.
#[cfg(windows)]
pub fn is_user_idle(threshold_secs: u64) -> bool {
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if !GetLastInputInfo(&mut lii).as_bool() {
            return false;
        }
        let now_ticks = GetTickCount64();
        let last_ticks = lii.dwTime as u64;
        // Handle 32-bit tick wraparound gracefully by comparing low 32 bits.
        let now_32 = (now_ticks & 0xFFFF_FFFF) as u32;
        let idle_ms = now_32.wrapping_sub(lii.dwTime) as u64;
        let _ = last_ticks;
        idle_ms >= threshold_secs * 1000
    }
}

#[cfg(not(windows))]
pub fn is_user_idle(_threshold_secs: u64) -> bool {
    false
}

/// Refreshes all enabled providers in parallel and returns a unified `Snapshot`.
pub fn collect_snapshot(cfg: &AppConfig, force_refresh: bool) -> Snapshot {
    let mut providers: Vec<ProviderSnapshot> = Vec::new();
    std::thread::scope(|s| {
        let h_codex = if cfg.show_codex {
            Some(s.spawn(|| codex::fetch(cfg.is_english())))
        } else {
            None
        };
        let h_claude = if cfg.show_claude {
            Some(s.spawn(|| claude::fetch(cfg.is_english())))
        } else {
            None
        };
        let h_agy = if cfg.show_antigravity {
            Some(s.spawn(|| antigravity::fetch(cfg.is_english(), force_refresh)))
        } else {
            None
        };

        if let Some(h) = h_codex {
            if let Ok(p) = h.join() {
                providers.push(p);
            }
        }
        if let Some(h) = h_claude {
            if let Ok(p) = h.join() {
                providers.push(p);
            }
        }
        if let Some(h) = h_agy {
            if let Ok(p) = h.join() {
                providers.push(p);
            }
        }
    });

    Snapshot {
        updated_at: now_epoch(),
        providers,
    }
}
