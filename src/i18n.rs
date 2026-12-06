//! Turkish (default) and English localization, date/countdown formatting.

use crate::model::ProviderState;
use chrono::{DateTime, Datelike, Local, TimeZone, Timelike};

pub fn tr_en<'a>(en: bool, tr_text: &'a str, en_text: &'a str) -> &'a str {
    if en {
        en_text
    } else {
        tr_text
    }
}

pub fn app_title(en: bool) -> &'static str {
    tr_en(en, "Yapay Zekâ Limitleri", "AI Quota Limits")
}

pub fn state_label(en: bool, state: ProviderState) -> &'static str {
    match state {
        ProviderState::Ok => tr_en(en, "Canlı", "Live"),
        ProviderState::Stale => tr_en(en, "Eski veri", "Stale data"),
        ProviderState::CliMissing => tr_en(en, "CLI yok", "No CLI"),
        ProviderState::Unavailable => tr_en(en, "Veri yok", "No data"),
        ProviderState::Error => tr_en(en, "Hata", "Error"),
    }
}

pub fn percent_remaining_label(en: bool, remaining: u8) -> String {
    if en {
        format!("{remaining}% left")
    } else {
        format!("%{remaining} Kaldı")
    }
}

pub fn window_label(en: bool, raw: &str) -> String {
    if !en {
        return raw.to_string();
    }
    match raw {
        "Codex · 5 saat" => "Codex · 5 hours".to_string(),
        "Codex · Haftalık" => "Codex · Weekly".to_string(),
        "5 Saatlik" => "5-hour".to_string(),
        "Haftalık" => "Weekly".to_string(),
        "Gemini · 5 Saat" => "Gemini · 5 hours".to_string(),
        "Gemini · Haftalık" => "Gemini · Weekly".to_string(),
        "Claude ve OpenAI Modelleri · 5 Saat" => "Claude & OpenAI Models · 5 hours".to_string(),
        "Claude ve OpenAI Modelleri · Haftalık" => "Claude & OpenAI Models · Weekly".to_string(),
        other => other
            .replace(" · 5 Saat", " · 5 hours")
            .replace(" · Haftalık", " · Weekly")
            .replace(" · 5 saat", " · 5 hours"),
    }
}

pub fn reset_date_label(en: bool, ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let Some(utc) = DateTime::from_timestamp(ts, 0) else {
        return String::new();
    };
    let local: DateTime<Local> = Local.from_utc_datetime(&utc.naive_utc());
    let months_tr = [
        "Ocak", "Şubat", "Mart", "Nisan", "Mayıs", "Haziran", "Temmuz", "Ağustos", "Eylül",
        "Ekim", "Kasım", "Aralık",
    ];
    let months_en = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month_idx = (local.month0() as usize).min(11);
    let month = if en {
        months_en[month_idx]
    } else {
        months_tr[month_idx]
    };
    format!(
        "{} {} {:02}:{:02}",
        local.day(),
        month,
        local.hour(),
        local.minute()
    )
}

pub fn remaining_countdown(en: bool, resets_at: i64, now: i64) -> String {
    if resets_at <= 0 {
        return String::new();
    }
    let total_minutes = (resets_at - now + 59) / 60;
    if total_minutes <= 0 {
        return tr_en(en, "Yenilendi", "Reset").to_string();
    }
    let days = total_minutes / 1440;
    let hours = (total_minutes % 1440) / 60;
    let minutes = total_minutes % 60;
    let mut parts = Vec::new();
    if days > 0 {
        parts.push(if en {
            format!("{days} {}", if days == 1 { "day" } else { "days" })
        } else {
            format!("{days} Gün")
        });
    }
    if hours > 0 {
        parts.push(if en {
            format!("{hours} {}", if hours == 1 { "hr" } else { "hrs" })
        } else {
            format!("{hours} Saat")
        });
    }
    if minutes > 0 || parts.is_empty() {
        parts.push(if en {
            format!("{minutes} min")
        } else {
            format!("{minutes} Dk")
        });
    }
    if en {
        format!("{} left", parts.join(" "))
    } else {
        format!("{} Kaldı", parts.join(" "))
    }
}

pub fn format_clock(ts: i64) -> String {
    if ts <= 0 {
        return "--:--".to_string();
    }
    let Some(utc) = DateTime::from_timestamp(ts, 0) else {
        return "--:--".to_string();
    };
    let local: DateTime<Local> = Local.from_utc_datetime(&utc.naive_utc());
    format!("{:02}:{:02}:{:02}", local.hour(), local.minute(), local.second())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_formats_tr_and_en() {
        let now = 1_700_000_000;
        assert_eq!(remaining_countdown(false, now - 10, now), "Yenilendi");
        assert_eq!(remaining_countdown(true, now - 10, now), "Reset");
        assert_eq!(
            remaining_countdown(false, now + 2 * 3600 + 15 * 60, now),
            "2 Saat 15 Dk Kaldı"
        );
        assert_eq!(
            remaining_countdown(true, now + 2 * 3600 + 15 * 60, now),
            "2 hrs 15 min left"
        );
    }
}
