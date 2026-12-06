//! Safe bounded JSON reading, nesting validation, and atomic file writes.

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_JSON_BYTES: usize = 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;

/// Rejects excessive JSON container nesting before invoking serde_json.
pub fn validate_json_nesting(text: &str) -> Result<(), String> {
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;

    for ch in text.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
        } else if ch == '[' || ch == '{' {
            depth += 1;
            if depth > MAX_JSON_DEPTH {
                return Err("JSON input is nested too deeply".to_string());
            }
        } else if ch == ']' || ch == '}' {
            depth = depth.saturating_sub(1);
        }
    }
    Ok(())
}

/// Parses UTF-8 JSON bytes only after enforcing size and nesting ceilings.
pub fn parse_limited_json<T: DeserializeOwned>(data: &[u8]) -> Result<T, String> {
    if data.len() > MAX_JSON_BYTES {
        return Err("JSON input exceeds 1 MiB size limit".to_string());
    }
    let text = std::str::from_utf8(data).map_err(|_| "Invalid UTF-8 in JSON input".to_string())?;
    validate_json_nesting(text)?;
    serde_json::from_str(text).map_err(|e| format!("JSON parse error: {e}"))
}

/// Reads at most `MAX_JSON_BYTES` from a file and parses it safely.
pub fn read_limited_json<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let file = File::open(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    let mut limited = file.take((MAX_JSON_BYTES + 1) as u64);
    let mut buf = Vec::new();
    limited
        .read_to_end(&mut buf)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    parse_limited_json(&buf)
}

/// Reads at most `MAX_JSON_BYTES` from an arbitrary `Read` stream (e.g. stdin).
pub fn read_limited_stream<R: Read, T: DeserializeOwned>(reader: R) -> Result<T, String> {
    let mut limited = reader.take((MAX_JSON_BYTES + 1) as u64);
    let mut buf = Vec::new();
    limited
        .read_to_end(&mut buf)
        .map_err(|e| format!("Stream read error: {e}"))?;
    parse_limited_json(&buf)
}

/// Atomically writes JSON to `path` via a unique temp file in the same directory.
pub fn atomic_write_json<T: Serialize + ?Sized>(
    path: &Path,
    data: &T,
    pretty: bool,
) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "Target path has no parent directory".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("Cannot create directory {}: {e}", parent.display()))?;

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("data.json");
    let temp_path: PathBuf = parent.join(format!(".{file_name}.{pid}.{nonce}.tmp"));

    let write_res = (|| -> Result<(), String> {
        let mut file = File::create(&temp_path)
            .map_err(|e| format!("Cannot create temp file {}: {e}", temp_path.display()))?;
        let json_bytes = if pretty {
            serde_json::to_vec_pretty(data)
        } else {
            serde_json::to_vec(data)
        }
        .map_err(|e| format!("JSON serialize error: {e}"))?;
        file.write_all(&json_bytes)
            .map_err(|e| format!("Write error: {e}"))?;
        file.write_all(b"\n")
            .map_err(|e| format!("Write error: {e}"))?;
        file.sync_all().map_err(|e| format!("Sync error: {e}"))?;
        drop(file);

        replace_file_atomic(&temp_path, path)
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_res
}

/// Creates a uniquely named backup copy beside `path`.
pub fn backup_file(path: &Path, prefix: &str) -> Result<PathBuf, String> {
    let parent = path
        .parent()
        .ok_or_else(|| "Target path has no parent directory".to_string())?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let backup_path = parent.join(format!("{prefix}{nonce}.json"));
    fs::copy(path, &backup_path)
        .map_err(|e| format!("Backup failed for {}: {e}", path.display()))?;
    Ok(backup_path)
}

#[cfg(windows)]
fn replace_file_atomic(src: &Path, dst: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let src_w: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        MoveFileExW(
            PCWSTR(src_w.as_ptr()),
            PCWSTR(dst_w.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| format!("MoveFileExW failed: {e}"))
}

#[cfg(not(windows))]
fn replace_file_atomic(src: &Path, dst: &Path) -> Result<(), String> {
    fs::rename(src, dst).map_err(|e| format!("Rename failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_oversized_payload() {
        let data = vec![b' '; MAX_JSON_BYTES + 1];
        let err = parse_limited_json::<serde_json::Value>(&data).unwrap_err();
        assert!(err.contains("1 MiB"));
    }

    #[test]
    fn rejects_excessive_nesting() {
        let mut s = String::new();
        for _ in 0..=MAX_JSON_DEPTH {
            s.push('[');
        }
        for _ in 0..=MAX_JSON_DEPTH {
            s.push(']');
        }
        let err = parse_limited_json::<serde_json::Value>(s.as_bytes()).unwrap_err();
        assert!(err.contains("deeply"));
    }

    #[test]
    fn ignores_braces_inside_strings() {
        let s = r#"{"msg": "{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{}"}"#;
        let val: serde_json::Value = parse_limited_json(s.as_bytes()).unwrap();
        assert!(val.is_object());
    }

    #[test]
    fn atomic_write_and_read_roundtrip() {
        let dir = std::env::temp_dir().join(format!("qp-test-{}", std::process::id()));
        let path = dir.join("sample.json");
        let payload = serde_json::json!({"ok": true, "count": 42});
        atomic_write_json(&path, &payload, false).unwrap();
        let read_back: serde_json::Value = read_limited_json(&path).unwrap();
        assert_eq!(read_back["count"], 42);
        let _ = fs::remove_dir_all(&dir);
    }
}
