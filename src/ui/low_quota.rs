use crate::model::{ProviderSnapshot, ProviderState, QuotaWindow};
use std::collections::HashMap;

#[derive(Default)]
pub struct LowQuotaAlerts {
    notified: HashMap<(String, String), Option<i64>>,
}

impl LowQuotaAlerts {
    pub fn observe(
        &mut self,
        provider: &ProviderSnapshot,
        threshold: u8,
        enabled: bool,
        mut notify: impl FnMut(&QuotaWindow, u8) -> bool,
    ) {
        if provider.state != ProviderState::Ok {
            return;
        }
        for window in &provider.windows {
            let remaining = 100u8.saturating_sub(window.used_percent);
            let key = (provider.id.clone(), window.id.clone());
            if self.notified.get(&key).is_some_and(|reset| {
                *reset != window.resets_at || remaining > threshold.saturating_add(5)
            }) {
                self.notified.remove(&key);
            }
            if enabled
                && remaining <= threshold
                && !self.notified.contains_key(&key)
                && notify(window, remaining)
            {
                self.notified.insert(key, window.resets_at);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(id: &str, window: &str, remaining: u8, resets_at: Option<i64>) -> ProviderSnapshot {
        ProviderSnapshot {
            id: id.into(),
            name: id.into(),
            state: ProviderState::Ok,
            windows: vec![QuotaWindow {
                id: window.into(),
                name: window.into(),
                used_percent: 100 - remaining,
                resets_at,
                detail: None,
            }],
            message: String::new(),
            updated_at: None,
            reset_credits: None,
            plan_type: None,
            last_latency_ms: None,
            binary_path: None,
            last_error: None,
        }
    }

    fn alerts(tracker: &mut LowQuotaAlerts, provider: &ProviderSnapshot, enabled: bool) -> usize {
        let mut count = 0;
        tracker.observe(provider, 30, enabled, |_, _| {
            count += 1;
            true
        });
        count
    }

    #[test]
    fn deduplicates_each_provider_and_window_independently() {
        let mut tracker = LowQuotaAlerts::default();
        for (id, window) in [("codex", "weekly"), ("codex", "5h"), ("claude", "weekly")] {
            let snapshot = provider(id, window, 30, Some(100));
            assert_eq!(alerts(&mut tracker, &snapshot, true), 1);
            assert_eq!(alerts(&mut tracker, &snapshot, true), 0);
        }
    }

    #[test]
    fn rearms_on_reset_change_even_if_quota_stays_low() {
        let mut tracker = LowQuotaAlerts::default();
        for reset in [None, Some(100), Some(200)] {
            let snapshot = provider("claude", "5h", 20, reset);
            assert_eq!(alerts(&mut tracker, &snapshot, true), 1);
            assert_eq!(alerts(&mut tracker, &snapshot, true), 0);
        }
    }

    #[test]
    fn rearms_only_above_threshold_plus_five_for_same_reset() {
        let mut tracker = LowQuotaAlerts::default();
        let mut snapshot = provider("codex", "5h", 30, Some(100));
        for (remaining, expected) in [(30, 1), (35, 0), (29, 0), (36, 0), (31, 0), (30, 1)] {
            snapshot.windows[0].used_percent = 100 - remaining;
            assert_eq!(alerts(&mut tracker, &snapshot, true), expected);
        }
    }

    #[test]
    fn stale_and_disabled_alerts_do_not_consume_a_notification() {
        let mut tracker = LowQuotaAlerts::default();
        let mut snapshot = provider("codex", "5h", 10, Some(100));
        snapshot.state = ProviderState::Stale;
        assert_eq!(alerts(&mut tracker, &snapshot, true), 0);
        snapshot.state = ProviderState::Ok;
        assert_eq!(alerts(&mut tracker, &snapshot, false), 0);
        tracker.observe(&snapshot, 30, true, |_, _| false); // The shell declined the alert.
        assert_eq!(alerts(&mut tracker, &snapshot, true), 1);
        assert_eq!(alerts(&mut tracker, &snapshot, true), 0);

        snapshot.state = ProviderState::Stale;
        snapshot.windows[0].used_percent = 10;
        assert_eq!(alerts(&mut tracker, &snapshot, true), 0);
        snapshot.state = ProviderState::Ok;
        snapshot.windows[0].used_percent = 90;
        assert_eq!(alerts(&mut tracker, &snapshot, true), 0);
    }
}
