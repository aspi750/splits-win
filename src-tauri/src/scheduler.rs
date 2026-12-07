use crate::models::{AuthoritativeTarget, ReadinessState};
use serde::{Deserialize, Serialize};

pub const MORNING_NOTIFICATION_ENABLED_KEY: &str = "morning_notification_enabled";
pub const MORNING_NOTIFICATION_TIME_KEY: &str = "morning_notification_time";
pub const MORNING_NOTIFICATION_LAST_SENT_DATE_KEY: &str = "morning_notification_last_sent_date";
pub const DEFAULT_MORNING_NOTIFICATION_TIME: &str = "08:00";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MorningNotificationConfig {
    pub enabled: bool,
    pub time_hhmm: String,
    pub last_sent_date: Option<String>,
}

impl Default for MorningNotificationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            time_hhmm: DEFAULT_MORNING_NOTIFICATION_TIME.to_string(),
            last_sent_date: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MorningNotificationPayload {
    pub should_notify: bool,
    pub title: String,
    pub body: String,
    pub date: String,
    pub reason: String,
}

/// Catch-up window & notification deduplication (`CONTRACT.md §6.2`).
pub fn is_within_catch_up_window(hour: u32) -> bool {
    (4..18).contains(&hour)
}

pub fn should_catch_up_briefing(
    hour: u32,
    has_briefing_text: bool,
    had_sleep: bool,
    sleep_synced: bool,
) -> bool {
    if !is_within_catch_up_window(hour) || !sleep_synced {
        return false;
    }
    !has_briefing_text || !had_sleep
}

pub fn should_send_morning_notification(
    hour: u32,
    has_briefing_text: bool,
    had_sleep: bool,
    notify_enabled: bool,
    last_notified_date: Option<&str>,
    today_date: &str,
) -> bool {
    is_within_catch_up_window(hour)
        && has_briefing_text
        && had_sleep
        && notify_enabled
        && last_notified_date != Some(today_date)
}

pub fn parse_hhmm(hhmm: &str) -> Option<(u32, u32)> {
    let trimmed = hhmm.trim();
    let (h_str, m_str) = trimmed.split_once(':')?;
    if h_str.len() != 2
        || m_str.len() != 2
        || !h_str.bytes().all(|b| b.is_ascii_digit())
        || !m_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let h: u32 = h_str.parse().ok()?;
    let m: u32 = m_str.parse().ok()?;
    if h <= 23 && m <= 59 {
        Some((h, m))
    } else {
        None
    }
}

pub fn should_evaluate_morning_window(
    now_hour: u32,
    now_minute: u32,
    target_hhmm: &str,
    last_sent_date: Option<&str>,
    today: &str,
) -> bool {
    if now_hour >= 18 || now_minute >= 60 || last_sent_date == Some(today) {
        return false;
    }
    let Some((target_h, target_m)) = parse_hhmm(target_hhmm) else {
        return false;
    };
    (now_hour * 60 + now_minute) >= (target_h * 60 + target_m)
}

pub fn should_dispatch_for_sleep_state(sleep_synced: bool, now_hour: u32) -> bool {
    sleep_synced || now_hour >= 12
}

pub fn format_morning_notification(
    state: &ReadinessState,
    target: Option<&AuthoritativeTarget>,
    sleep_synced: bool,
) -> (String, String) {
    let target_rx = target.and_then(|t| t.prescription.as_ref());
    let raw_decision = state.prescription_summary.decision.trim();
    let decision_str = if raw_decision.is_empty() {
        target_rx
            .and_then(|p| p.decision.as_deref())
            .map(str::trim)
            .unwrap_or("")
    } else {
        raw_decision
    };
    let decision = decision_str.to_ascii_uppercase();

    let prescribed_title = target_rx
        .and_then(|p| p.prescribed_title.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (kind, title) = match decision.as_str() {
        "RUN" => (
            "RUN",
            format!("🟢 RUN · {}", prescribed_title.unwrap_or("Scheduled Run")),
        ),
        "ADAPTED_RUN" | "ADAPTED" => (
            "ADAPTED",
            format!("🟡 ADAPTED · {}", prescribed_title.unwrap_or("Adapted Run")),
        ),
        "CROSS_TRAIN" => (
            "CROSS_TRAIN",
            format!(
                "🔵 CROSS-TRAIN · {}",
                prescribed_title.unwrap_or("Low-Impact Session")
            ),
        ),
        "REST_DECOMPRESSION" | "REST" => (
            "REST",
            format!("🔴 REST · {}", prescribed_title.unwrap_or("Recovery Day")),
        ),
        _ => {
            if !state.gatekeeper.run_permitted {
                (
                    "REST",
                    format!("🔴 REST · {}", prescribed_title.unwrap_or("Recovery Day")),
                )
            } else {
                (
                    "RUN",
                    format!("🟢 RUN · {}", prescribed_title.unwrap_or("Scheduled Run")),
                )
            }
        }
    };

    let mut body = if kind == "REST" {
        state
            .gatekeeper
            .hard_blocks
            .iter()
            .chain(
                target
                    .and_then(|t| t.deterministic_metrics.as_ref())
                    .into_iter()
                    .flat_map(|m| m.hard_blocks.iter()),
            )
            .map(|s| s.trim())
            .find(|s| !s.is_empty())
            .unwrap_or("Recovery & decompression day")
            .to_string()
    } else {
        let mut parts: Vec<String> = Vec::new();
        let dist = target_rx
            .and_then(|p| p.distance_km)
            .unwrap_or(state.prescription_summary.distance_km);
        let dur = target_rx
            .and_then(|p| p.duration_mins)
            .unwrap_or(state.prescription_summary.duration_mins);
        if dist > 0.0 {
            parts.push(format!("{dist:.1} km"));
        } else if dur > 0 {
            parts.push(format!("{dur} min"));
        }

        let hr = target_rx
            .and_then(|p| p.hr_ceiling_bpm)
            .unwrap_or(state.prescription_summary.hr_ceiling_bpm);
        if hr > 0 {
            parts.push(format!("HR ≤ {hr} bpm"));
        }

        let shoe = target_rx
            .and_then(|p| p.shoe_platform.as_deref())
            .unwrap_or(state.prescription_summary.shoe_platform.as_str())
            .trim();
        if !shoe.is_empty()
            && !shoe.eq_ignore_ascii_case("N/A")
            && !shoe.to_ascii_lowercase().starts_with("n/a -")
        {
            parts.push(shoe.to_string());
        }

        if parts.is_empty() {
            "Open Today tab for workout details".to_string()
        } else {
            parts.join(" · ")
        }
    };

    if !sleep_synced {
        body.push_str(" · (sleep pending)");
    }

    (title, body)
}
