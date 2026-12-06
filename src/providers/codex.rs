//! Codex CLI discovery and JSON-RPC `app-server` quota reader.

use crate::config::{data_dir, home_dir};
use crate::i18n::tr_en;
use crate::model::{
    cache_age_seconds, clamp_used_percent, now_epoch, parse_reset_timestamp, ProviderSnapshot,
    ProviderState, QuotaWindow,
};
use crate::providers::{build_command_for_path, find_binary, CREATE_NO_WINDOW};
use crate::quota_io::{atomic_write_json, read_limited_json};
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const CODEX_TIMEOUT: Duration = Duration::from_secs(12);
const CODEX_MAX_LINE_BYTES: usize = 1024 * 1024;
const CODEX_STALE_CACHE_SECS: i64 = 1800;

static CACHED_CODEX_BIN: OnceLock<Option<PathBuf>> = OnceLock::new();

pub fn discover_binary() -> Option<PathBuf> {
    CACHED_CODEX_BIN
        .get_or_init(|| {
            let mut fallbacks = Vec::new();
            if let Ok(local) = std::env::var("LOCALAPPDATA") {
                fallbacks.push(
                    PathBuf::from(&local)
                        .join("Programs")
                        .join("OpenAI")
                        .join("Codex")
                        .join("bin")
                        .join("codex.exe"),
                );
                fallbacks.push(
                    PathBuf::from(&local)
                        .join("Microsoft")
                        .join("WindowsApps")
                        .join("codex.exe"),
                );
            }
            if let Ok(appdata) = std::env::var("APPDATA") {
                fallbacks.push(PathBuf::from(&appdata).join("npm").join("codex.cmd"));
            }
            fallbacks.push(home_dir().join(".local").join("bin").join("codex.exe"));

            if let Some(found) = find_binary(
                Some("CODEX_BIN"),
                &["codex.exe", "codex.cmd", "codex"],
                &fallbacks,
            ) {
                return Some(found);
            }

            discover_codex_appx()
        })
        .clone()
}

#[cfg(windows)]
fn discover_codex_appx() -> Option<PathBuf> {
    let mut cmd = std::process::Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-Command",
        "(Get-AppxPackage -Name 'OpenAI.Codex' | Select-Object -ExpandProperty InstallLocation)",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .creation_flags(CREATE_NO_WINDOW);

    let out = cmd.output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let exe = PathBuf::from(trimmed)
            .join("app")
            .join("resources")
            .join("codex.exe");
        if exe.is_file() {
            return Some(exe);
        }
    }
    None
}

#[cfg(not(windows))]
fn discover_codex_appx() -> Option<PathBuf> {
    None
}

pub fn fetch(en: bool) -> ProviderSnapshot {
    let cache_path = data_dir().join("codex.json");
    let cached: Option<ProviderSnapshot> = read_limited_json(&cache_path).ok();
    let binary = discover_binary();
    let bin_str = binary.as_ref().map(|p| p.display().to_string());

    let Some(bin_path) = binary else {
        return ProviderSnapshot {
            id: "codex".to_string(),
            name: "Codex".to_string(),
            state: ProviderState::CliMissing,
            windows: Vec::new(),
            message: tr_en(en, "Codex CLI bulunamadı", "Codex CLI not found").to_string(),
            updated_at: None,
            reset_credits: None,
            plan_type: None,
            last_latency_ms: None,
            binary_path: None,
            last_error: Some("Codex binary not found".to_string()),
        };
    };

    let now = now_epoch();
    let start = Instant::now();
    match query_app_server(&bin_path) {
        Ok(result) => {
            let latency_ms = start.elapsed().as_millis() as u64;
            let windows = windows_from_codex(&result);
            let plan_type = extract_plan_type(&result);
            let reset_credits = reset_credit_count(&result);
            if !windows.is_empty() {
                let snap = ProviderSnapshot {
                    id: "codex".to_string(),
                    name: "Codex".to_string(),
                    state: ProviderState::Ok,
                    windows,
                    message: String::new(),
                    updated_at: Some(now),
                    reset_credits,
                    plan_type,
                    last_latency_ms: Some(latency_ms),
                    binary_path: bin_str,
                    last_error: None,
                };
                let _ = atomic_write_json(&cache_path, &snap, false);
                return snap;
            }
            fallback_or_error(
                en,
                cached,
                now,
                bin_str,
                Some(latency_ms),
                "Codex yanıtında kota penceresi yok".to_string(),
            )
        }
        Err(err) => {
            let latency_ms = start.elapsed().as_millis() as u64;
            fallback_or_error(en, cached, now, bin_str, Some(latency_ms), err)
        }
    }
}

fn fallback_or_error(
    en: bool,
    cached: Option<ProviderSnapshot>,
    now: i64,
    bin_str: Option<String>,
    latency_ms: Option<u64>,
    err: String,
) -> ProviderSnapshot {
    if let Some(mut old) = cached {
        if let Some(age) = cache_age_seconds(old.updated_at, now) {
            if age < CODEX_STALE_CACHE_SECS && !old.windows.is_empty() {
                old.state = ProviderState::Stale;
                old.message = tr_en(en, "Son alınan veri", "Last known data").to_string();
                old.last_latency_ms = latency_ms;
                old.binary_path = bin_str;
                old.last_error = Some(err);
                return old;
            }
        }
    }

    ProviderSnapshot {
        id: "codex".to_string(),
        name: "Codex".to_string(),
        state: ProviderState::Error,
        windows: Vec::new(),
        message: tr_en(en, "Veri alınamadı", "Usage data unavailable").to_string(),
        updated_at: None,
        reset_credits: None,
        plan_type: None,
        last_latency_ms: latency_ms,
        binary_path: bin_str,
        last_error: Some(err),
    }
}

fn query_app_server(bin: &Path) -> Result<Value, String> {
    let mut cmd = build_command_for_path(bin);
    cmd.arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Codex spawn failed: {e}"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Codex stdin unavailable".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Codex stdout unavailable".to_string())?;

    let init_msg = serde_json::json!({
        "method": "initialize",
        "id": 1,
        "params": {
            "clientInfo": {
                "name": "quota_panel",
                "title": "Quota Panel",
                "version": "1.0.0"
            }
        }
    });
    writeln!(stdin, "{init_msg}").map_err(|e| format!("Codex write error: {e}"))?;
    stdin.flush().map_err(|e| format!("Codex flush error: {e}"))?;

    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if line.len() > CODEX_MAX_LINE_BYTES {
                        let _ = tx.send(Err("Codex response line exceeds 1 MiB".to_string()));
                        break;
                    }
                    if tx.send(Ok(line)).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(format!("Codex read error: {e}")));
                    break;
                }
            }
        }
    });

    let deadline = Instant::now() + CODEX_TIMEOUT;
    let mut initialized = false;
    let mut final_res: Result<Value, String> = Err("Codex yanıt vermedi".to_string());

    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(rem.min(Duration::from_millis(200))) {
            Ok(Ok(line)) => {
                let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if !msg.is_object() {
                    continue;
                }
                if msg.get("id").and_then(|v| v.as_i64()) == Some(1) {
                    if msg.get("error").is_some() {
                        final_res = Err("Codex initialize error (auth?)".to_string());
                        break;
                    }
                    initialized = true;
                    let initialized_msg =
                        serde_json::json!({"method": "initialized", "params": {}});
                    let read_msg = serde_json::json!({
                        "method": "account/rateLimits/read",
                        "id": 2,
                        "params": {}
                    });
                    if writeln!(stdin, "{initialized_msg}").is_err()
                        || writeln!(stdin, "{read_msg}").is_err()
                        || stdin.flush().is_err()
                    {
                        final_res = Err("Codex write failed after init".to_string());
                        break;
                    }
                } else if initialized && msg.get("id").and_then(|v| v.as_i64()) == Some(2) {
                    if let Some(err) = msg.get("error") {
                        final_res = Err(format!("Codex rateLimits error: {err}"));
                    } else {
                        final_res = Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                    }
                    break;
                }
            }
            Ok(Err(e)) => {
                final_res = Err(e);
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                final_res = Err("Codex process closed stdout".to_string());
                break;
            }
        }
    }

    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    final_res
}

pub fn window_duration_label(mins: Option<&Value>) -> String {
    let Some(val) = mins else {
        return "Süre bilinmiyor".to_string();
    };
    let Some(num) = val.as_f64() else {
        return "Süre bilinmiyor".to_string();
    };
    if !num.is_finite() || num < 0.0 || num.fract() != 0.0 {
        return "Süre bilinmiyor".to_string();
    }
    let m = num as i64;
    if m == 10080 {
        "Haftalık".to_string()
    } else if m > 0 && m < 1440 && m % 60 == 0 {
        format!("{} saat", m / 60)
    } else if m > 0 && m % 1440 == 0 {
        format!("{} gün", m / 1440)
    } else {
        format!("{m} dk")
    }
}

pub fn windows_from_codex(snapshot: &Value) -> Vec<QuotaWindow> {
    let Some(obj) = snapshot.as_object() else {
        return Vec::new();
    };

    let mut buckets: Vec<(&str, &Value)> = Vec::new();
    if let Some(by_id) = obj.get("rateLimitsByLimitId").and_then(|v| v.as_object()) {
        for (k, v) in by_id {
            buckets.push((k.as_str(), v));
        }
    }
    if buckets.is_empty() {
        if let Some(single) = obj.get("rateLimits").filter(|v| v.is_object()) {
            buckets.push(("codex", single));
        }
    }

    let mut windows = Vec::new();
    for (key, bucket) in buckets {
        let Some(bobj) = bucket.as_object() else {
            continue;
        };
        let bucket_name = bobj
            .get("limitName")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(if key == "codex" { "Codex" } else { key });

        for part in ["primary", "secondary"] {
            let Some(val) = bobj.get(part).and_then(|v| v.as_object()) else {
                continue;
            };
            let Some(used_raw) = val.get("usedPercent").and_then(|v| v.as_f64()) else {
                continue;
            };
            let Some(used) = clamp_used_percent(used_raw) else {
                continue;
            };
            let duration = window_duration_label(val.get("windowDurationMins"));
            let resets_at = val.get("resetsAt").and_then(parse_reset_timestamp);
            windows.push(QuotaWindow {
                id: format!("{key}-{part}"),
                name: format!("{bucket_name} · {duration}"),
                used_percent: used,
                resets_at,
                detail: None,
            });
        }
    }
    windows
}

fn extract_plan_type(snapshot: &Value) -> Option<String> {
    if let Some(p) = snapshot
        .get("rateLimits")
        .and_then(|v| v.get("planType"))
        .and_then(|v| v.as_str())
    {
        if !p.trim().is_empty() {
            return Some(p.trim().to_string());
        }
    }
    if let Some(by_id) = snapshot
        .get("rateLimitsByLimitId")
        .and_then(|v| v.as_object())
    {
        for v in by_id.values() {
            if let Some(p) = v.get("planType").and_then(|p| p.as_str()) {
                if !p.trim().is_empty() {
                    return Some(p.trim().to_string());
                }
            }
        }
    }
    None
}

pub fn reset_credit_count(snapshot: &Value) -> Option<u32> {
    let count = snapshot
        .get("rateLimitResetCredits")?
        .get("availableCount")?
        .as_f64()?;
    if count.is_finite() && count >= 0.0 && count.fract() == 0.0 {
        Some(count as u32)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_live_codex_schema() {
        let sample = serde_json::json!({
            "rateLimits": {
                "limitId": "codex",
                "limitName": null,
                "primary": {"usedPercent": 0, "windowDurationMins": 300, "resetsAt": 1796609047},
                "secondary": {"usedPercent": 35, "windowDurationMins": 10080, "resetsAt": 1796898366},
                "planType": "plus"
            },
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "limitName": null,
                    "primary": {"usedPercent": 0, "windowDurationMins": 300, "resetsAt": 1796609047},
                    "secondary": {"usedPercent": 35, "windowDurationMins": 10080, "resetsAt": 1796898366},
                    "planType": "plus"
                }
            },
            "rateLimitResetCredits": {"availableCount": 1},
            "accountId": "secret-should-not-appear"
        });

        let windows = windows_from_codex(&sample);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].name, "Codex · 5 saat");
        assert_eq!(windows[0].used_percent, 0);
        assert_eq!(windows[1].name, "Codex · Haftalık");
        assert_eq!(windows[1].used_percent, 35);
        assert_eq!(reset_credit_count(&sample), Some(1));
        assert_eq!(extract_plan_type(&sample).as_deref(), Some("plus"));
    }

    #[test]
    fn falls_back_to_single_rate_limits() {
        let sample = serde_json::json!({
            "rateLimits": {
                "primary": {"usedPercent": 42.7, "windowDurationMins": 300, "resetsAt": 1796609047}
            }
        });
        let windows = windows_from_codex(&sample);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].used_percent, 43);
    }
}
