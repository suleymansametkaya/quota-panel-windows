//! Antigravity CLI discovery, structured JSON + TSV usage parser, cooldown, and statusLine capture.

use crate::config::{data_dir, home_dir};
use crate::i18n::tr_en;
use crate::model::{
    cache_age_seconds, clamp_used_percent, now_epoch, parse_reset_timestamp, ProviderSnapshot,
    ProviderState, QuotaWindow,
};
use crate::providers::{find_binary, run_bounded_command};
use crate::quota_io::{atomic_write_json, backup_file, parse_limited_json, read_limited_json, read_limited_stream};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

const ANTIGRAVITY_COOLDOWN_SECS: i64 = 60;
const ANTIGRAVITY_FRESH_SECS: i64 = 900;
const ANTIGRAVITY_TIMEOUT: Duration = Duration::from_secs(25);

static CACHED_AGY_BIN: OnceLock<Option<PathBuf>> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AntigravityCache {
    updated_at: i64,
    windows: Vec<QuotaWindow>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RefreshAttempt {
    attempted_at: i64,
}

pub fn discover_binary() -> Option<PathBuf> {
    CACHED_AGY_BIN
        .get_or_init(|| {
            let mut fallbacks = vec![
                home_dir().join(".gemini").join("bin").join("agy.exe"),
                home_dir().join(".local").join("bin").join("agy.exe"),
            ];
            if let Ok(local) = std::env::var("LOCALAPPDATA") {
                fallbacks.push(
                    PathBuf::from(&local)
                        .join("Programs")
                        .join("antigravity")
                        .join("agy.exe"),
                );
            }
            find_binary(Some("AGY_BIN"), &["agy.exe", "agy.cmd", "agy"], &fallbacks)
        })
        .clone()
}

pub fn fetch(en: bool, force_refresh: bool) -> ProviderSnapshot {
    let cache_path = data_dir().join("antigravity.json");
    let attempt_path = data_dir().join("antigravity-refresh.json");
    let mut cached: Option<AntigravityCache> = read_limited_json(&cache_path).ok();
    let binary = discover_binary();
    let bin_str = binary.as_ref().map(|p| p.display().to_string());
    let now = now_epoch();

    let mut last_latency: Option<u64> = None;
    let mut last_error: Option<String> = None;

    if let Some(ref bin_path) = binary {
        let last_attempt: Option<RefreshAttempt> = read_limited_json(&attempt_path).ok();
        let attempt_age = cache_age_seconds(last_attempt.map(|a| a.attempted_at), now);
        let cooldown_elapsed = attempt_age.map(|a| a >= ANTIGRAVITY_COOLDOWN_SECS).unwrap_or(true);

        let cache_age = cache_age_seconds(cached.as_ref().map(|c| c.updated_at), now);
        let cache_expired = cache_age.map(|a| a >= ANTIGRAVITY_COOLDOWN_SECS).unwrap_or(true);

        if cooldown_elapsed && (force_refresh || cache_expired) {
            let _ = atomic_write_json(
                &attempt_path,
                &RefreshAttempt { attempted_at: now },
                false,
            );
            match run_bounded_command(
                bin_path,
                &["-p", "/usage", "--output-format", "json", "--print-timeout", "20s"],
                ANTIGRAVITY_TIMEOUT,
            ) {
                Ok((code, stdout, elapsed_ms)) => {
                    last_latency = Some(elapsed_ms);
                    if code != 0 {
                        last_error = Some(format!("agy exited with code {code}"));
                    } else {
                        match parse_limited_json::<Value>(&stdout) {
                            Ok(val) => {
                                let windows = parse_usage_response(&val);
                                if !windows.is_empty() {
                                    let fresh = AntigravityCache {
                                        updated_at: now_epoch(),
                                        windows,
                                    };
                                    let _ = atomic_write_json(&cache_path, &fresh, false);
                                    cached = Some(fresh);
                                } else {
                                    last_error = Some("agy /usage returned no quota windows".to_string());
                                }
                            }
                            Err(e) => {
                                last_error = Some(format!("agy JSON parse failed: {e}"));
                            }
                        }
                    }
                }
                Err(e) => {
                    last_error = Some(e);
                }
            }
        }
    }

    snapshot_from_cache(en, cached, bin_str, last_latency, last_error)
}

pub fn load_cached(en: bool) -> Option<ProviderSnapshot> {
    let cached = read_limited_json(&data_dir().join("antigravity.json")).ok();
    cached_snapshot(en, cached, false)
}

pub fn fetch_cached(en: bool) -> ProviderSnapshot {
    let cached = read_limited_json(&data_dir().join("antigravity.json")).ok();
    let binary_path = discover_binary().map(|p| p.display().to_string());
    snapshot_from_cache(en, cached, binary_path, None, None)
}

fn snapshot_from_cache(
    en: bool,
    cached: Option<AntigravityCache>,
    bin_str: Option<String>,
    last_latency: Option<u64>,
    last_error: Option<String>,
) -> ProviderSnapshot {
    if let Some(mut snapshot) = cached_snapshot(en, cached, last_error.is_some()) {
        snapshot.last_latency_ms = last_latency;
        snapshot.binary_path = bin_str;
        snapshot.last_error = last_error;
        return snapshot;
    }

    let state = if bin_str.is_none() {
        ProviderState::CliMissing
    } else if last_error.is_some() {
        ProviderState::Error
    } else {
        ProviderState::Unavailable
    };

    let message = match state {
        ProviderState::CliMissing => {
            tr_en(en, "Antigravity CLI kurulu değil", "Antigravity CLI not installed")
        }
        ProviderState::Error => tr_en(en, "Veri alınamadı", "Usage data unavailable"),
        _ => tr_en(
            en,
            "CLI oturumundan henüz kota verisi gelmedi",
            "No quota data received from the CLI session yet",
        ),
    }
    .to_string();

    ProviderSnapshot {
        id: "antigravity".to_string(),
        name: "Antigravity".to_string(),
        state,
        windows: Vec::new(),
        message,
        updated_at: None,
        reset_credits: None,
        plan_type: None,
        last_latency_ms: last_latency,
        binary_path: bin_str,
        last_error,
    }
}

fn cached_snapshot(
    en: bool,
    cached: Option<AntigravityCache>,
    refresh_failed: bool,
) -> Option<ProviderSnapshot> {
    let cached = cached?;
    if cached.windows.is_empty() {
        return None;
    }
    let age = cache_age_seconds(Some(cached.updated_at), now_epoch()).unwrap_or(ANTIGRAVITY_FRESH_SECS);
    let is_fresh = age < ANTIGRAVITY_FRESH_SECS && !refresh_failed;
    Some(ProviderSnapshot {
        id: "antigravity".to_string(),
        name: "Antigravity".to_string(),
        state: if is_fresh { ProviderState::Ok } else { ProviderState::Stale },
        windows: cached.windows,
        message: if is_fresh {
            String::new()
        } else {
            tr_en(en, "Son Antigravity oturumundan", "From the last Antigravity session").to_string()
        },
        updated_at: Some(cached.updated_at),
        reset_credits: None,
        plan_type: None,
        last_latency_ms: None,
        binary_path: None,
        last_error: None,
    })
}

/// Parses `agy -p /usage --output-format json` output:
/// prefers structured `command.data.groups[].buckets[]`, falls back to TSV `response`.
pub fn parse_usage_response(result: &Value) -> Vec<QuotaWindow> {
    let status = result.get("status").and_then(|v| v.as_str()).unwrap_or("");
    if status != "SUCCESS" {
        return Vec::new();
    }

    let mut windows = parse_structured_groups(result);
    if windows.is_empty() {
        if let Some(resp) = result.get("response").and_then(|v| v.as_str()) {
            windows = parse_tsv_response(resp);
        }
    }
    sort_windows(&mut windows);
    windows
}

fn parse_structured_groups(result: &Value) -> Vec<QuotaWindow> {
    let Some(groups) = result
        .get("command")
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("groups"))
        .and_then(|g| g.as_array())
    else {
        return Vec::new();
    };

    let mut windows = Vec::new();
    for group in groups.iter().take(12) {
        let group_name = group.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
        let group_desc = group
            .get("description")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let Some(buckets) = group.get("buckets").and_then(|b| b.as_array()) else {
            continue;
        };

        for bucket in buckets.iter().take(8) {
            let Some(rem_frac) = bucket.get("remaining_fraction").and_then(|v| v.as_f64()) else {
                continue;
            };
            if !rem_frac.is_finite() {
                continue;
            }
            let clamped_rem = rem_frac.clamp(0.0, 1.0);
            let Some(used) = clamp_used_percent((1.0 - clamped_rem) * 100.0) else {
                continue;
            };
            let bucket_id = bucket.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let window_kind = bucket.get("window").and_then(|v| v.as_str()).unwrap_or("");
            let bucket_name = bucket.get("name").and_then(|v| v.as_str()).unwrap_or("");

            let display_name = normalize_bucket_label(bucket_id, group_name, window_kind, bucket_name);
            let resets_at = bucket.get("reset_time").and_then(parse_reset_timestamp);

            windows.push(QuotaWindow {
                id: if bucket_id.is_empty() {
                    format!("{group_name}-{window_kind}")
                } else {
                    bucket_id.to_string()
                },
                name: display_name,
                used_percent: used,
                resets_at,
                detail: group_desc.clone(),
            });
        }
    }
    windows
}

fn normalize_bucket_label(bucket_id: &str, group_name: &str, window: &str, bucket_name: &str) -> String {
    match bucket_id {
        "gemini-5h" => return "Gemini · 5 Saat".to_string(),
        "gemini-weekly" => return "Gemini · Haftalık".to_string(),
        "3p-5h" => return "Claude ve OpenAI Modelleri · 5 Saat".to_string(),
        "3p-weekly" => return "Claude ve OpenAI Modelleri · Haftalık".to_string(),
        _ => {}
    }

    let group_label = if group_name.eq_ignore_ascii_case("Gemini Models") {
        "Gemini"
    } else if group_name.eq_ignore_ascii_case("Claude and GPT models") {
        "Claude ve OpenAI Modelleri"
    } else if !group_name.is_empty() {
        group_name
    } else {
        "Antigravity"
    };

    let win_label = match window {
        "5h" => "5 Saat",
        "weekly" => "Haftalık",
        _ if bucket_name.contains("Five Hour") => "5 Saat",
        _ if bucket_name.contains("Weekly") => "Haftalık",
        _ if !bucket_name.is_empty() => bucket_name,
        _ => window,
    };

    if win_label.is_empty() {
        group_label.to_string()
    } else {
        format!("{group_label} · {win_label}")
    }
}

fn parse_tsv_response(response: &str) -> Vec<QuotaWindow> {
    let mut windows = Vec::new();
    for line in response.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 4 {
            continue;
        }
        let group = fields[0].trim();
        let win = fields[1].trim();
        let pct_str = fields[2].trim().trim_end_matches('%');
        let Ok(rem_pct) = pct_str.parse::<f64>() else {
            continue;
        };
        let Some(used) = clamp_used_percent(100.0 - rem_pct) else {
            continue;
        };
        let id = match (group, win) {
            ("Gemini Models", "Five Hour Limit Remaining") => "gemini-5h",
            ("Gemini Models", "Weekly Limit Remaining") => "gemini-weekly",
            ("Claude and GPT models", "Five Hour Limit Remaining") => "3p-5h",
            ("Claude and GPT models", "Weekly Limit Remaining") => "3p-weekly",
            _ => "",
        };
        let name = normalize_bucket_label(id, group, "", win);
        let resets_at = parse_reset_timestamp(&Value::String(fields[3].trim().to_string()));
        windows.push(QuotaWindow {
            id: if id.is_empty() { name.clone() } else { id.to_string() },
            name,
            used_percent: used,
            resets_at,
            detail: None,
        });
    }
    windows
}

fn sort_windows(windows: &mut [QuotaWindow]) {
    fn rank(name: &str) -> u8 {
        match name {
            "Gemini · 5 Saat" => 0,
            "Gemini · Haftalık" => 1,
            "Claude ve OpenAI Modelleri · 5 Saat" => 2,
            "Claude ve OpenAI Modelleri · Haftalık" => 3,
            _ => 4,
        }
    }
    windows.sort_by_key(|w| rank(&w.name));
}

/// CLI subcommand: reads Antigravity statusLine JSON from stdin and caches quota windows.
pub fn capture_from_stdin() {
    let Ok(payload) = read_limited_stream::<_, Value>(std::io::stdin()) else {
        println!("Antigravity · kota verisi bekleniyor");
        return;
    };
    let Some(quotas) = payload.get("quota").and_then(|v| v.as_object()) else {
        println!("Antigravity · kota verisi bekleniyor");
        return;
    };

    let now = now_epoch();
    let mut windows = Vec::new();
    for (name, details) in quotas.iter().take(12) {
        let Some(dobj) = details.as_object() else {
            continue;
        };
        let Some(rem) = dobj.get("remaining_fraction").and_then(|v| v.as_f64()) else {
            continue;
        };
        if !rem.is_finite() {
            continue;
        }
        let clamped = rem.clamp(0.0, 1.0);
        let Some(used) = clamp_used_percent((1.0 - clamped) * 100.0) else {
            continue;
        };
        let mut resets_at = dobj.get("reset_time").and_then(parse_reset_timestamp);
        if resets_at.is_none() {
            if let Some(secs) = dobj.get("reset_in_seconds").and_then(|v| v.as_f64()) {
                if secs.is_finite() && secs > 0.0 {
                    resets_at = Some(now + secs.round() as i64);
                }
            }
        }
        let label = normalize_bucket_label(name, "", "", name);
        windows.push(QuotaWindow {
            id: name.chars().take(80).collect(),
            name: label,
            used_percent: used,
            resets_at,
            detail: None,
        });
    }

    if windows.is_empty() {
        println!("Antigravity · kota verisi bekleniyor");
        return;
    }

    sort_windows(&mut windows);
    let cache = AntigravityCache {
        updated_at: now,
        windows: windows.clone(),
    };
    let _ = atomic_write_json(&data_dir().join("antigravity.json"), &cache, false);
    let summary: Vec<String> = windows
        .iter()
        .take(2)
        .map(|w| format!("{} %{}", w.name, 100u8.saturating_sub(w.used_percent)))
        .collect();
    println!("Antigravity · {}", summary.join(" · "));
}

/// Configures `~/.gemini/antigravity-cli/settings.json` statusLine to invoke this binary.
pub fn setup_statusline(en: bool) -> String {
    if discover_binary().is_none() {
        return tr_en(
            en,
            "Antigravity CLI kurulu değil.",
            "Antigravity CLI is not installed.",
        )
        .to_string();
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return format!("Exe path error: {e}"),
    };
    let settings_path = home_dir()
        .join(".gemini")
        .join("antigravity-cli")
        .join("settings.json");

    let mut root: Value = if settings_path.exists() {
        match read_limited_json::<Value>(&settings_path) {
            Ok(v) if v.is_object() => v,
            Ok(_) => {
                return tr_en(
                    en,
                    "settings.json geçerli bir nesne değil.",
                    "settings.json is not a JSON object.",
                )
                .to_string()
            }
            Err(e) => return format!("settings.json okunamadı: {e}"),
        }
    } else {
        serde_json::json!({})
    };

    let existing_cmd = root
        .get("statusLine")
        .and_then(|s| s.get("command"))
        .and_then(|c| c.as_str())
        .unwrap_or("");
    if !existing_cmd.is_empty()
        && !existing_cmd.contains("capture-agy")
        && !existing_cmd.contains("antigravity_capture.py")
    {
        return tr_en(
            en,
            "Antigravity CLI'da farklı bir durum satırı var; üzerine yazılmadı.",
            "Another statusLine is configured in Antigravity CLI; left untouched.",
        )
        .to_string();
    }

    let command_str = format!("\"{}\" capture-agy", exe.display());
    let new_sl = serde_json::json!({
        "type": "command",
        "command": command_str,
        "enabled": true,
        "stack_with_default": true
    });
    if root.get("statusLine") == Some(&new_sl) {
        return tr_en(
            en,
            "Antigravity CLI bağlantısı zaten kurulu.",
            "Antigravity CLI connection is already configured.",
        )
        .to_string();
    }

    if settings_path.exists() {
        let _ = backup_file(&settings_path, "settings.quota-panel-backup-");
    }
    if let Some(obj) = root.as_object_mut() {
        obj.insert("statusLine".to_string(), new_sl);
    }
    match atomic_write_json(&settings_path, &root, true) {
        Ok(()) => tr_en(
            en,
            "Antigravity CLI bağlantısı kuruldu.",
            "Antigravity CLI connection configured.",
        )
        .to_string(),
        Err(e) => format!("Kaydedilemedi: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_structured_groups_and_ignores_epoch_zero() {
        let sample = serde_json::json!({
            "status": "SUCCESS",
            "response": "fallback should not be needed",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "description": "Gemini 4 Neon, Carbon",
                            "buckets": [
                                {"id": "gemini-weekly", "name": "Weekly Limit Remaining", "window": "weekly", "remaining_fraction": 0.941, "reset_time": "2026-12-13T19:02:05Z"},
                                {"id": "gemini-5h", "name": "Five Hour Limit Remaining", "window": "5h", "remaining_fraction": 0.758, "reset_time": "2026-12-07T00:02:05Z"}
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {"id": "3p-5h", "name": "Five Hour Limit Remaining", "window": "5h", "remaining_fraction": 1, "reset_time": "1970-01-01T00:00:00Z"}
                            ]
                        }
                    ]
                }
            }
        });

        let windows = parse_usage_response(&sample);
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].name, "Gemini · 5 Saat");
        assert_eq!(windows[0].used_percent, 24);
        assert!(windows[0].resets_at.is_some());
        assert_eq!(windows[1].name, "Gemini · Haftalık");
        assert_eq!(windows[1].used_percent, 6);
        assert_eq!(windows[2].name, "Claude ve OpenAI Modelleri · 5 Saat");
        assert_eq!(windows[2].used_percent, 0);
        assert_eq!(windows[2].resets_at, None);
    }

    #[test]
    fn falls_back_to_tsv_and_preserves_unknown_groups() {
        let sample = serde_json::json!({
            "status": "SUCCESS",
            "response": "Gemini Models\tFive Hour Limit Remaining\t80%\t2026-12-07T01:00:00Z\n"
        });
        let windows = parse_usage_response(&sample);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].used_percent, 20);
        assert_eq!(windows[0].name, "Gemini · 5 Saat");
    }
}
