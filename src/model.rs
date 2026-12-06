//! Shared data models and validation helpers for provider quota snapshots.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_RESET_EPOCH: i64 = 253_402_300_799; // 9999-12-31T23:59:59Z

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderState {
    Ok,
    Stale,
    CliMissing,
    Unavailable,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    pub id: String,
    pub name: String,
    pub used_percent: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSnapshot {
    pub id: String,
    pub name: String,
    pub state: ProviderState,
    pub windows: Vec<QuotaWindow>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_credits: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub updated_at: i64,
    pub providers: Vec<ProviderSnapshot>,
}

pub fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Clamps a finite percentage into `0..=100` and rounds to integer.
pub fn clamp_used_percent(value: f64) -> Option<u8> {
    if !value.is_finite() {
        return None;
    }
    Some(value.clamp(0.0, 100.0).round() as u8)
}

/// Parses an ISO-8601 timestamp or positive epoch seconds, rejecting epoch <= 0 (e.g. 1970-01-01).
pub fn parse_reset_timestamp(val: &serde_json::Value) -> Option<i64> {
    match val {
        serde_json::Value::Number(n) => {
            let num = n.as_f64()?;
            if num.is_finite() && num > 0.0 && num <= MAX_RESET_EPOCH as f64 {
                Some(num.round() as i64)
            } else {
                None
            }
        }
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.len() > 128 {
                return None;
            }
            if let Ok(num) = trimmed.parse::<f64>() {
                if num.is_finite() && num > 0.0 && num <= MAX_RESET_EPOCH as f64 {
                    return Some(num.round() as i64);
                }
                return None;
            }
            DateTime::parse_from_rfc3339(trimmed)
                .or_else(|_| DateTime::parse_from_rfc3339(&trimmed.replace('Z', "+00:00")))
                .ok()
                .map(|dt| dt.with_timezone(&Utc).timestamp())
                .filter(|&ts| ts > 0 && ts <= MAX_RESET_EPOCH)
        }
        _ => None,
    }
}

/// Returns non-negative cache age in seconds, or None if timestamp is invalid or far in the future.
pub fn cache_age_seconds(updated_at: Option<i64>, now: i64) -> Option<i64> {
    let ts = updated_at?;
    if ts <= 0 || ts > now + 300 {
        return None;
    }
    Some((now - ts).max(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_epoch_zero_reset_time() {
        let v = serde_json::json!("1970-01-01T00:00:00Z");
        assert_eq!(parse_reset_timestamp(&v), None);
        let v0 = serde_json::json!(0);
        assert_eq!(parse_reset_timestamp(&v0), None);
    }

    #[test]
    fn parses_valid_iso_and_epoch() {
        let v = serde_json::json!("2026-12-13T19:02:05Z");
        assert!(parse_reset_timestamp(&v).unwrap() > 1_700_000_000);
        let v2 = serde_json::json!(1796609047);
        assert_eq!(parse_reset_timestamp(&v2), Some(1796609047));
    }

    #[test]
    fn clamps_used_percent() {
        assert_eq!(clamp_used_percent(f64::NAN), None);
        assert_eq!(clamp_used_percent(f64::INFINITY), None);
        assert_eq!(clamp_used_percent(-5.0), Some(0));
        assert_eq!(clamp_used_percent(105.4), Some(100));
        assert_eq!(clamp_used_percent(24.6), Some(25));
    }
}
