//! Claude Code CLI discovery, cache reading, and `capture-claude` statusLine handler.

use crate::config::{data_dir, home_dir};
use crate::i18n::tr_en;
use crate::model::{
    cache_age_seconds, clamp_used_percent, now_epoch, parse_reset_timestamp, ProviderSnapshot,
    ProviderState, QuotaWindow,
};
use crate::providers::find_binary;
use crate::quota_io::{atomic_write_json, backup_file, read_limited_json, read_limited_stream};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::OnceLock;

const CLAUDE_FRESH_SECS: i64 = 900;
const CLAUDE_MAX_CACHE_SECS: i64 = 86400;

static CACHED_CLAUDE_BIN: OnceLock<Option<PathBuf>> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ClaudeCache {
    updated_at: i64,
    rate_limits: Value,
}

pub fn discover_binary() -> Option<PathBuf> {
    CACHED_CLAUDE_BIN
        .get_or_init(|| {
            let mut fallbacks = vec![
                home_dir().join(".local").join("bin").join("claude.exe"),
                home_dir().join(".local").join("bin").join("claude"),
            ];
            if let Ok(appdata) = std::env::var("APPDATA") {
                fallbacks.push(PathBuf::from(&appdata).join("npm").join("claude.cmd"));
            }
            if let Ok(local) = std::env::var("LOCALAPPDATA") {
                fallbacks.push(
                    PathBuf::from(&local)
                        .join("Programs")
                        .join("claude")
                        .join("claude.exe"),
                );
            }
            find_binary(Some("CLAUDE_BIN"), &["claude.exe", "claude.cmd", "claude"], &fallbacks)
        })
        .clone()
}

pub fn fetch(en: bool) -> ProviderSnapshot {
    let binary = discover_binary();
    let bin_str = binary.as_ref().map(|p| p.display().to_string());
    let cache_path = data_dir().join("claude.json");
    let now = now_epoch();

    if let Ok(cached) = read_limited_json::<ClaudeCache>(&cache_path) {
        let windows = windows_from_claude(&cached.rate_limits);
        if let Some(age) = cache_age_seconds(Some(cached.updated_at), now) {
            if !windows.is_empty() && age < CLAUDE_MAX_CACHE_SECS {
                let is_fresh = age < CLAUDE_FRESH_SECS;
                return ProviderSnapshot {
                    id: "claude".to_string(),
                    name: if en { "Claude Code" } else { "Claude" }.to_string(),
                    state: if is_fresh {
                        ProviderState::Ok
                    } else {
                        ProviderState::Stale
                    },
                    windows,
                    message: if is_fresh {
                        String::new()
                    } else {
                        tr_en(en, "Son Claude oturumundan", "From the last Claude session")
                            .to_string()
                    },
                    updated_at: Some(cached.updated_at),
                    reset_credits: None,
                    plan_type: None,
                    last_latency_ms: None,
                    binary_path: bin_str,
                    last_error: None,
                };
            }
        }
    }

    let state = if binary.is_none() {
        ProviderState::CliMissing
    } else {
        ProviderState::Unavailable
    };

    let message = match state {
        ProviderState::CliMissing => {
            tr_en(en, "Claude Code CLI kurulu değil", "Claude Code CLI not installed")
        }
        _ => tr_en(
            en,
            "Claude Code oturumunda ilk yanıttan sonra limit verisi görünür",
            "Quota appears after Claude Code's first response",
        ),
    }
    .to_string();

    ProviderSnapshot {
        id: "claude".to_string(),
        name: if en { "Claude Code" } else { "Claude" }.to_string(),
        state,
        windows: Vec::new(),
        message,
        updated_at: None,
        reset_credits: None,
        plan_type: None,
        last_latency_ms: None,
        binary_path: bin_str,
        last_error: None,
    }
}

pub fn windows_from_claude(rate_limits: &Value) -> Vec<QuotaWindow> {
    let Some(obj) = rate_limits.as_object() else {
        return Vec::new();
    };
    let mut windows = Vec::new();
    for (key, label) in [("five_hour", "5 Saatlik"), ("seven_day", "Haftalık")] {
        let Some(item) = obj.get(key).and_then(|v| v.as_object()) else {
            continue;
        };
        let Some(used_raw) = item.get("used_percentage").and_then(|v| v.as_f64()) else {
            continue;
        };
        let Some(used) = clamp_used_percent(used_raw) else {
            continue;
        };
        let resets_at = item.get("resets_at").and_then(parse_reset_timestamp);
        windows.push(QuotaWindow {
            id: key.to_string(),
            name: label.to_string(),
            used_percent: used,
            resets_at,
            detail: None,
        });
    }
    windows
}

/// CLI subcommand: reads Claude Code statusLine JSON from stdin and caches rate_limits only.
pub fn capture_from_stdin() {
    let Ok(incoming) = read_limited_stream::<_, Value>(std::io::stdin()) else {
        println!("Claude · limit verisi bekleniyor");
        return;
    };
    let Some(rate_limits) = incoming.get("rate_limits").and_then(|v| v.as_object()) else {
        println!("Claude · limit verisi bekleniyor");
        return;
    };

    let mut safe = serde_json::Map::new();
    for key in ["five_hour", "seven_day"] {
        let Some(val) = rate_limits.get(key).and_then(|v| v.as_object()) else {
            continue;
        };
        let Some(used_raw) = val.get("used_percentage").and_then(|v| v.as_f64()) else {
            continue;
        };
        if !used_raw.is_finite() {
            continue;
        }
        let clamped = used_raw.clamp(0.0, 100.0);
        let mut entry = serde_json::Map::new();
        entry.insert("used_percentage".to_string(), serde_json::json!(clamped));
        if let Some(resets) = val.get("resets_at") {
            entry.insert("resets_at".to_string(), resets.clone());
        }
        safe.insert(key.to_string(), Value::Object(entry));
    }

    if safe.is_empty() {
        println!("Claude · limit verisi bekleniyor");
        return;
    }

    let cache = ClaudeCache {
        updated_at: now_epoch(),
        rate_limits: Value::Object(safe.clone()),
    };
    let _ = atomic_write_json(&data_dir().join("claude.json"), &cache, false);

    let mut parts = Vec::new();
    for (key, short_label) in [("five_hour", "5s"), ("seven_day", "7g")] {
        if let Some(pct) = safe
            .get(key)
            .and_then(|v| v.get("used_percentage"))
            .and_then(|v| v.as_f64())
        {
            parts.push(format!("{short_label} %{}", pct.round() as u8));
        }
    }
    println!("Claude {}", parts.join(" · "));
}

/// Safely configures `~/.claude/settings.json` statusLine to invoke this binary.
pub fn setup_statusline(en: bool) -> String {
    if discover_binary().is_none() {
        return tr_en(
            en,
            "Claude Code CLI bulunamadı.",
            "Claude Code CLI not found.",
        )
        .to_string();
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return format!("Exe path error: {e}"),
    };
    let settings_path = home_dir().join(".claude").join("settings.json");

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
        && !existing_cmd.contains("capture-claude")
        && !existing_cmd.contains("claude_capture.py")
    {
        return tr_en(
            en,
            "Claude'da farklı bir durum satırı var; üzerine yazılmadı.",
            "Another statusLine is configured in Claude; left untouched.",
        )
        .to_string();
    }

    let command_str = format!("\"{}\" capture-claude", exe.display());
    let new_sl = serde_json::json!({
        "type": "command",
        "command": command_str,
        "refreshInterval": 120
    });
    if root.get("statusLine") == Some(&new_sl) {
        return tr_en(
            en,
            "Claude bağlantısı zaten kurulu.",
            "Claude connection is already configured.",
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
            "Claude bağlantısı kuruldu; sonraki oturumda veri gelecek.",
            "Claude connection configured; data will appear in the next session.",
        )
        .to_string(),
        Err(e) => format!("Kaydedilemedi: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_rate_limits() {
        let rl = serde_json::json!({
            "five_hour": {"used_percentage": 18.4, "resets_at": 1796609047},
            "seven_day": {"used_percentage": 55.9, "resets_at": "2026-12-13T19:02:05Z"}
        });
        let windows = windows_from_claude(&rl);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].name, "5 Saatlik");
        assert_eq!(windows[0].used_percent, 18);
        assert_eq!(windows[1].name, "Haftalık");
        assert_eq!(windows[1].used_percent, 56);
        assert!(windows[1].resets_at.is_some());
    }
}
