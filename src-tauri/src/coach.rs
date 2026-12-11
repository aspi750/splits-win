use crate::models::*;
use crate::readiness::{ReadinessEngine, ReadinessInput};
use crate::storage::{CredentialStore, Database, SharedStore};
use crate::trends;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, Utc};
use std::collections::{BTreeMap, HashMap};
use futures_util::StreamExt;
use reqwest::Client;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

pub const GEMINI_MODEL_ID: &str = "gemini-4-hydrogen";

pub struct CoachPacketBuilder;

impl CoachPacketBuilder {
    /// Builds a clean, token-optimized metric Markdown bundle (`CONTRACT.md §4.2`).
    pub fn build_markdown(
        config: &AthleteConfig,
        activities: &[ActivityRecord],
        days: &[DayRecord],
        gear_inventory: Option<&GearInventoryFile>,
        readiness_state: Option<&ReadinessState>,
        draft_prompt: &str,
        now: DateTime<Utc>,
    ) -> String {
        Self::build_markdown_with_weights(
            config,
            activities,
            days,
            &[],
            gear_inventory,
            readiness_state,
            draft_prompt,
            now,
        )
    }

    pub fn build_markdown_with_weights(
        config: &AthleteConfig,
        activities: &[ActivityRecord],
        days: &[DayRecord],
        weights: &[WeightEntry],
        gear_inventory: Option<&GearInventoryFile>,
        readiness_state: Option<&ReadinessState>,
        draft_prompt: &str,
        now: DateTime<Utc>,
    ) -> String {
        let mut sections = Vec::new();

        let rhr_samples: Vec<(DateTime<Utc>, Option<i32>)> = days
            .iter()
            .filter_map(|d| {
                NaiveDate::parse_from_str(&d.date, "%Y-%m-%d")
                    .ok()
                    .and_then(|nd| nd.and_hms_opt(12, 0, 0))
                    .map(|ndt| (DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc), d.resting_hr))
            })
            .collect();
        let resolved_rhr = config.resolved_resting_hr_baseline(&rhr_samples, now);
        let effective_rhr = resolved_rhr.map(|r| r.bpm);

        // 1. Athlete Profile & Active Guardrails
        let mut profile_sec = format!(
            "## Athlete Profile & Active Guardrails\n{}",
            config.prompt_summary(effective_rhr)
        );
        let windows = scale_matcher::activity_windows(activities);
        if let Some(latest_weight) = scale_matcher::latest_baseline_weigh_in(weights, &windows) {
            let date_str = latest_weight.timestamp_iso.get(..10).unwrap_or("");
            let stale_tag = if scale_matcher::is_fresh_baseline(latest_weight, now.timestamp()) {
                ""
            } else {
                " (stale: >14d)"
            };
            profile_sec.push_str(&format!(
                "\n- Garmin Connect Weight (Authoritative): {:.1} kg ({date_str}, {}{stale_tag})",
                latest_weight.weight_kg, latest_weight.source
            ));
        }
        if let Some(r) = readiness_state {
            let status_label = if r.gatekeeper.run_permitted { "Run Permitted" } else { "Rest / Restricted" };
            profile_sec.push_str(&format!(
                "\n- Live Readiness: {status_label} ({}, HR ceiling {} bpm)",
                r.prescription_summary.decision, r.prescription_summary.hr_ceiling_bpm
            ));
            if !r.gatekeeper.hard_blocks.is_empty() {
                profile_sec.push_str(&format!(
                    "\n- Active Hard Blocks: {}",
                    r.gatekeeper.hard_blocks.join("; ")
                ));
            }
        }
        sections.push(profile_sec);

        // 2. 7-Day & 28-Day Load Summary
        let seven_ago = now - Duration::days(7);
        let twenty_eight_ago = now - Duration::days(28);
        let acts_7d: Vec<&ActivityRecord> = activities
            .iter()
            .filter(|a| parse_iso(&a.start_iso).map_or(false, |dt| dt >= seven_ago && dt <= now))
            .collect();
        let acts_28d: Vec<&ActivityRecord> = activities
            .iter()
            .filter(|a| parse_iso(&a.start_iso).map_or(false, |dt| dt >= twenty_eight_ago && dt <= now))
            .collect();

        let dist_7d: f64 = acts_7d.iter().map(|a| a.distance_km()).sum();
        let dur_7d_min: f64 = acts_7d.iter().map(|a| a.moving_duration_sec / 60.0).sum();
        let dist_28d: f64 = acts_28d.iter().map(|a| a.distance_km()).sum();
        let dur_28d_min: f64 = acts_28d.iter().map(|a| a.moving_duration_sec / 60.0).sum();
        let chronic_weekly = dist_28d / 4.0;
        let acwr_str = if chronic_weekly > 0.1 {
            format!("{:.2}", dist_7d / chronic_weekly)
        } else {
            "N/A".to_string()
        };

        let mut sorted_days = days.to_vec();
        sorted_days.sort_by(|a, b| b.date.cmp(&a.date));
        let recent_7: Vec<&DayRecord> = sorted_days.iter().take(7).collect();
        let rhr_vals: Vec<i32> = recent_7.iter().filter_map(|d| d.resting_hr).collect();
        let rhr_avg = if rhr_vals.is_empty() {
            None
        } else {
            Some(rhr_vals.iter().sum::<i32>() as f64 / rhr_vals.len() as f64)
        };
        let rhr_source_tag = resolved_rhr
            .map(|r| format!(" [rhr_baseline_source: {}]", r.source))
            .unwrap_or_default();
        let rhr_line = match (sorted_days.first().and_then(|d| d.resting_hr), effective_rhr) {
            (Some(latest), Some(base)) => {
                let delta = latest - base;
                let sign = if delta >= 0 { "+" } else { "" };
                format!("latest {latest} bpm ({sign}{delta} vs {base} bpm baseline){rhr_source_tag}")
            }
            (Some(latest), None) => format!("latest {latest} bpm"),
            (None, Some(base)) => format!("baseline {base} bpm (no reading today){rhr_source_tag}"),
            (None, None) => "N/A".to_string(),
        };
        let rhr_full = if let Some(avg) = rhr_avg {
            format!("Resting HR: {rhr_line} · 7d avg {avg:.1} bpm")
        } else {
            format!("Resting HR: {rhr_line}")
        };

        let sleep_hrs: Vec<f64> = recent_7
            .iter()
            .filter_map(|d| d.sleep_seconds.map(|s| s as f64 / 3600.0))
            .collect();
        let sleep_text = if sleep_hrs.is_empty() {
            "N/A".to_string()
        } else {
            let avg = sleep_hrs.iter().sum::<f64>() / sleep_hrs.len() as f64;
            format!("{avg:.1} h/night ({} nights)", sleep_hrs.len())
        };

        let hrv_vals: Vec<i32> = recent_7.iter().filter_map(|d| d.hrv_last_night).collect();
        let hrv_text = if hrv_vals.is_empty() {
            "N/A".to_string()
        } else {
            let avg = hrv_vals.iter().sum::<i32>() as f64 / hrv_vals.len() as f64;
            format!("{avg:.0} ms avg ({} nights)", hrv_vals.len())
        };

        sections.push(format!(
            "## 7-Day & 28-Day Load Summary\n- 7-Day Volume: {dist_7d:.1} km · {} ({} activities)\n- 28-Day Volume: {dist_28d:.1} km · {} ({} activities)\n- Acute:Chronic Workload Ratio (ACWR, distance): {acwr_str}\n- {rhr_full}\n- 7-Day Sleep: {sleep_text}\n- 7-Day HRV: {hrv_text}",
            format_minutes(dur_7d_min),
            acts_7d.len(),
            format_minutes(dur_28d_min),
            acts_28d.len()
        ));

        // 3. Recent Activities Table (last 10)
        let mut recent_acts = activities.to_vec();
        recent_acts.sort_by(|a, b| b.start_iso.cmp(&a.start_iso));
        recent_acts.truncate(10);
        if recent_acts.is_empty() {
            sections.push("## Recent Activities\nNo synced activities available.".to_string());
        } else {
            let mut lines = vec![
                format!("## Recent Activities (Last {})", recent_acts.len()),
                "| Date | Sport / Title | Distance | Duration | Avg Pace | Avg/Max HR | Decoupling | Shoe |".to_string(),
                "| --- | --- | --- | --- | --- | --- | --- | --- |".to_string(),
            ];
            for act in recent_acts {
                let date_str = act.start_iso.chars().take(10).collect::<String>();
                let title = if act.name.trim().is_empty() {
                    act.type_key.clone()
                } else {
                    format!("{}: {}", act.type_key, act.name.trim())
                };
                let km = act.distance_km();
                let dist_str = if km > 0.05 { format!("{km:.2} km") } else { "–".to_string() };
                let dur_sec = if act.moving_duration_sec > 0.0 { act.moving_duration_sec } else { act.duration_sec };
                let dur_str = format_duration(dur_sec);
                let pace_str = if km > 0.1 && act.moving_duration_sec > 0.0 && act.type_key.to_lowercase().contains("run") {
                    format!("{}/km", AthleteConfig::format_pace((act.moving_duration_sec / km).round() as i32))
                } else {
                    "–".to_string()
                };
                let hr_str = match (act.average_hr, act.max_hr) {
                    (Some(a), Some(m)) => format!("{}/{} bpm", a.round() as i32, m.round() as i32),
                    (Some(a), None) => format!("{} bpm", a.round() as i32),
                    _ => "–".to_string(),
                };
                let shoe_str = act.shoe_name.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("–");
                lines.push(format!("| {date_str} | {title} | {dist_str} | {dur_str} | {pace_str} | {hr_str} | – | {shoe_str} |"));
            }
            sections.push(lines.join("\n"));

            let notes_lines: Vec<String> = recent_acts_for_notes(activities);
            if !notes_lines.is_empty() {
                let mut block = vec!["## Garmin Connect Activity Notes".to_string()];
                block.extend(notes_lines);
                sections.push(block.join("\n"));
            }
        }

        // 4. Active Shoe Rotation
        if let Some(inv) = gear_inventory {
            let active: Vec<&GearItem> = inv
                .items
                .values()
                .filter(|item| item.footwear_status() != "retired" && !item.is_pending_naming())
                .collect();
            if !active.is_empty() {
                let mut lines = vec!["## Active Shoe Rotation".to_string()];
                for item in active {
                    let km = item.resolved_initial_km()
                        + item.garmin.as_ref().and_then(|g| g.distance_used_m).unwrap_or(0.0) / 1000.0;
                    lines.push(format!("- {}: {km:.1} km ({})", item.display_name(), item.footwear_status()));
                }
                sections.push(lines.join("\n"));
            }
        }

        // 5. Coaching Request
        let trimmed = draft_prompt.trim();
        if trimmed.is_empty() {
            sections.push("## Coaching Request\nPlease review my recent load, recovery trends, and activity telemetry above against my active guardrails and objective, and recommend my next session and weekly adjustments.".to_string());
        } else {
            sections.push(format!("## Coaching Request\n{trimmed}"));
        }

        sections.join("\n\n")
    }
}

fn recent_acts_for_notes(activities: &[ActivityRecord]) -> Vec<String> {
    let mut recent: Vec<&ActivityRecord> = activities
        .iter()
        .filter(|a| a.normalized_notes().is_some())
        .collect();
    recent.sort_by(|a, b| b.start_iso.cmp(&a.start_iso));
    recent
        .into_iter()
        .take(5)
        .filter_map(|act| {
            let notes = act.normalized_notes()?;
            let date_str = act.start_iso.chars().take(10).collect::<String>();
            let title = if act.name.trim().is_empty() {
                act.type_key.as_str()
            } else {
                act.name.trim()
            };
            Some(format!("- **{date_str} ({title})**: {notes}"))
        })
        .collect()
}

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(((input.len() + 2) / 3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = *chunk.get(1).unwrap_or(&0) as usize;
        let b2 = *chunk.get(2).unwrap_or(&0) as usize;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(triple >> 18) & 0x3F] as char);
        out.push(TABLE[(triple >> 12) & 0x3F] as char);
        out.push(if chunk.len() > 1 { TABLE[(triple >> 6) & 0x3F] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[triple & 0x3F] as char } else { '=' });
    }
    out
}

pub fn consolidate_proposals(proposals: Vec<CoachUpdateProposal>) -> Vec<CoachUpdateProposal> {
    let mut order: Vec<String> = Vec::new();
    let mut grouped: std::collections::HashMap<String, CoachUpdateProposal> =
        std::collections::HashMap::new();

    for prop in proposals {
        let key = prop.target_file.clone();
        if let Some(existing) = grouped.get_mut(&key) {
            let r_new = prop.reason.trim();
            if !r_new.is_empty()
                && !existing
                    .reason
                    .split(" · ")
                    .any(|part| part.trim() == r_new)
            {
                if existing.reason.trim().is_empty() {
                    existing.reason = r_new.to_string();
                } else {
                    existing.reason = format!("{} · {}", existing.reason.trim(), r_new);
                }
            }
            let next_md = prop.updated_section_markdown.trim();
            if !next_md.is_empty() && !existing.updated_section_markdown.contains(next_md) {
                if existing.updated_section_markdown.trim().is_empty() {
                    existing.updated_section_markdown = next_md.to_string();
                } else {
                    existing.updated_section_markdown = format!(
                        "{}\n\n{next_md}",
                        existing.updated_section_markdown.trim_end()
                    );
                }
            }
            existing.diff_preview = existing.updated_section_markdown.clone();
            if existing.expires_on.is_none() {
                existing.expires_on = prop.expires_on;
            }
            if prop.plan_json.is_some() {
                existing.plan_json = prop.plan_json;
            }
            if let Some(incoming_t) = prop.profile_thresholds {
                existing.profile_thresholds = Some(match existing.profile_thresholds.as_ref() {
                    Some(prev) => incoming_t.merged(prev),
                    None => incoming_t,
                });
            }
        } else {
            order.push(key.clone());
            let mut normalized = prop;
            normalized.diff_preview = normalized.updated_section_markdown.clone();
            grouped.insert(key, normalized);
        }
    }

    order.into_iter().filter_map(|k| grouped.remove(&k)).collect()
}

pub fn sanitize_gemini_error_body(status: u16, body: &str) -> String {
    let trimmed = body.trim();
    if let Some(detail) = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v["error"]["message"]
                .as_str()
                .map(str::trim)
                .map(str::to_string)
        })
        .filter(|s| !s.is_empty())
    {
        let collapsed: String = detail.split_whitespace().collect::<Vec<_>>().join(" ");
        return collapsed.chars().take(256).collect();
    }
    if trimmed.starts_with('<') {
        return format!("Gemini service temporarily unavailable (HTTP {status})");
    }
    if trimmed.is_empty() {
        return format!("HTTP {status}");
    }
    let collapsed: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(256).collect()
}

pub fn build_gemini_verify_url(api_key: &str, model_id: &str) -> String {
    let _trimmed = api_key.trim();
    let model = validate_gemini_model_id(model_id).unwrap_or_else(|_| GEMINI_MODEL_ID.to_string());
    format!("https://generativelanguage.googleapis.com/v1beta/models/{model}")
}

pub fn classify_gemini_verify_status(status: u16, body: &str) -> Result<String, String> {
    if (200..=299).contains(&status) {
        let model_name = serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|v| {
                v["displayName"]
                    .as_str()
                    .or_else(|| v["name"].as_str())
                    .map(str::to_string)
            })
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Gemini 4 Hydrogen".to_string());
        let label = if model_name.to_lowercase().contains("hydrogen") {
            "Gemini 4 Hydrogen".to_string()
        } else {
            model_name
        };
        return Ok(format!("Connected ({label} verified · HTTP {status})"));
    }

    let detail = if body.trim().is_empty() {
        String::new()
    } else {
        let sanitized = sanitize_gemini_error_body(status, body);
        if sanitized == format!("HTTP {status}") {
            String::new()
        } else {
            sanitized
        }
    };

    if status == 400 || status == 403 {
        return Err(if detail.is_empty() {
            format!("HTTP {status} Invalid API Key")
        } else {
            format!("HTTP {status} Invalid API Key: {detail}")
        });
    }
    if status == 429 {
        return Err(if detail.is_empty() {
            "HTTP 429 Quota Reached".to_string()
        } else {
            format!("HTTP 429 Quota Reached: {detail}")
        });
    }
    Err(if detail.is_empty() {
        format!("HTTP {status} error from Gemini API")
    } else {
        format!("HTTP {status}: {detail}")
    })
}

pub async fn verify_gemini_api_key(api_key: &str) -> Result<String, String> {
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        return Err("Gemini API key cannot be empty.".to_string());
    }
    let url = build_gemini_verify_url(trimmed, GEMINI_MODEL_ID);
    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(&url)
        .header("x-goog-api-key", trimmed)
        .send()
        .await
        .map_err(|e| format!("Network error: {e}"))?;
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    classify_gemini_verify_status(status, &body)
}

pub fn resolve_coach_engine_mode() -> CoachEngineMode {
    if CredentialStore::read_secret(APP_SERVICE, GEMINI_ACCOUNT).is_some() {
        CoachEngineMode::GeminiApi
    } else {
        CoachEngineMode::ClipboardPacket
    }
}

fn replace_single_section(markdown: &str, trimmed: &str) -> String {
    let Some(heading_line) = trimmed.lines().find(|l| l.starts_with("## ")) else {
        return if markdown.is_empty() {
            format!("{trimmed}\n")
        } else {
            format!("{}\n\n{trimmed}\n", markdown.trim_end())
        };
    };

    let lines: Vec<&str> = markdown.lines().collect();
    if let Some(start_idx) = lines.iter().position(|l| l.trim() == heading_line.trim()) {
        let mut end_idx = lines.len();
        for (i, line) in lines.iter().enumerate().skip(start_idx + 1) {
            if line.starts_with("## ") {
                end_idx = i;
                break;
            }
        }
        let mut out = Vec::new();
        out.extend_from_slice(&lines[..start_idx]);
        out.push(trimmed);
        out.extend_from_slice(&lines[end_idx..]);
        format!("{}\n", out.join("\n"))
    } else if markdown.is_empty() {
        format!("{trimmed}\n")
    } else {
        format!("{}\n\n{trimmed}\n", markdown.trim_end())
    }
}

pub fn replacing_section(markdown: &str, section_markdown: &str) -> String {
    let trimmed = section_markdown.trim();
    if trimmed.is_empty() {
        return if markdown.is_empty() {
            String::new()
        } else {
            format!("{}\n", markdown.trim_end())
        };
    }

    if trimmed.starts_with("# ") {
        return format!("{trimmed}\n");
    }

    let lines: Vec<&str> = trimmed.lines().collect();
    let heading_indices: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(idx, l)| if l.starts_with("## ") { Some(idx) } else { None })
        .collect();

    if heading_indices.len() <= 1 {
        return replace_single_section(markdown, trimmed);
    }

    let mut current = markdown.to_string();
    for (pos, &start) in heading_indices.iter().enumerate() {
        let end = heading_indices
            .get(pos + 1)
            .copied()
            .unwrap_or(lines.len());
        let chunk = lines[start..end].join("\n");
        current = replace_single_section(&current, chunk.trim());
    }
    current
}

pub fn gemini_tool_declarations() -> Value {
    json!([
        {
            "name": "propose_coach_update",
            "description": "Propose a reversible consolidated Markdown update to COACH_PROFILE.md or TRAINING_PLAN.md (with optional plan_json for TRAINING_PLAN.md).",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "target_file": { "type": "STRING" },
                    "reason": { "type": "STRING" },
                    "updated_section_markdown": { "type": "STRING" },
                    "expires_on": { "type": "STRING" },
                    "plan_json": { "type": "OBJECT" },
                    "profile_thresholds": {
                        "type": "OBJECT",
                        "description": "Structured athlete thresholds for COACH_PROFILE.md updates (vt1_bpm, vt2_bpm, vt1_pace_sec_per_km, vt2_pace_sec_per_km, lthr_bpm, max_hr_bpm, resting_hr_bpm, z2_range_bpm, z3_range_bpm, weight_kg, primary_distance, hr_first_governor, hard_pace_floor_sec_per_km)."
                    }
                },
                "required": ["target_file", "reason", "updated_section_markdown"]
            }
        },
        {
            "name": "query_run_slice",
            "description": "Return a compact 1 Hz telemetry slice for a given Garmin activity_id.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "activity_id": { "type": "INTEGER" },
                    "start_km": { "type": "NUMBER" },
                    "end_km": { "type": "NUMBER" }
                },
                "required": ["activity_id", "start_km", "end_km"]
            }
        },
        {
            "name": "get_recent_activities",
            "description": "Query synced activity store ordered newest-first.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "limit": { "type": "INTEGER" },
                    "sport": { "type": "STRING" },
                    "days_back": { "type": "INTEGER" }
                }
            }
        },
        {
            "name": "get_activity_detail",
            "description": "Return full analytical detail for a synced activity.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "activity_id": { "type": "STRING" },
                    "fetch_if_missing": { "type": "BOOLEAN" }
                },
                "required": ["activity_id"]
            }
        },
        {
            "name": "get_wellness_history",
            "description": "Return up to 60 days of daily recovery & wellness telemetry.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "days": { "type": "INTEGER" }
                }
            }
        },
        {
            "name": "get_training_load_and_records",
            "description": "Return rolling 7d/14d/28d volume, ACWR, personal bests, and active footwear.",
            "parameters": { "type": "OBJECT", "properties": {} }
        },
        {
            "name": "get_readiness_and_plan",
            "description": "Return readiness_state.json, plan.json, today_adapted_target.json, and coaching logs.",
            "parameters": { "type": "OBJECT", "properties": {} }
        },
        {
            "name": "get_lifetime_and_yearly_history",
            "description": "Return a two-tier training history overview: Tier 1 (lifetime totals, annual breakdown, peak 7d/28d) and Tier 2 (trailing 365-day block audit, consistency, run-to-hybrid ratio).",
            "parameters": { "type": "OBJECT", "properties": {} }
        },
        {
            "name": "get_crosstraining_block_impact",
            "description": "Analyze 4-week rolling training blocks (run_only, run_plus_aerobic_xt, run_plus_strength, xt_dominant_rehab) to compare flat-road aerobic efficiency trends, autonomic stability (RHR/HRV/sleep), layoff risk, and post-layoff return transfer.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "lookback_days": {
                        "type": "INTEGER",
                        "description": "Lookback window in days (default 730)."
                    }
                }
            }
        },
        {
            "name": "get_gear_forensics",
            "description": "Return running shoe rotation mileage, retirement thresholds, mileage bands (fresh/mid/retire_soon/overdue), Readiness eligibility, and pending unnamed Garmin gear UUIDs.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "include_retired": {
                        "type": "BOOLEAN",
                        "description": "Include retired shoes (default false)."
                    }
                }
            }
        },
        {
            "name": "fetch_1hz_window",
            "description": "Fetch raw 1 Hz second-by-second FIT telemetry rows (HR, pace, power, cadence, GCT, vertical oscillation, stride length, left stance balance %, temperature) between start_second and end_second.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "activity_id": { "type": "STRING" },
                    "start_second": { "type": "NUMBER" },
                    "end_second": { "type": "NUMBER" },
                    "step_seconds": { "type": "INTEGER" }
                },
                "required": ["activity_id", "start_second", "end_second"]
            }
        },
        {
            "name": "append_training_ledger",
            "description": "Append a structured markdown entry to ASPI_Training_Log.txt.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "entry_markdown": { "type": "STRING" }
                },
                "required": ["entry_markdown"]
            }
        },
        {
            "name": "update_post_run_context",
            "description": "Update an activity's PostRunContext with confirmed intra-run fluid intake (ml), external Garmin Tempe usage, or Water-Sport Session Feel Matrix fields (rpe, session_feel, technique_notes).",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "activity_id": { "type": "STRING" },
                    "fluid_consumed_ml": { "type": "NUMBER" },
                    "tempe_sensor_used": { "type": "BOOLEAN" },
                    "rpe": { "type": "INTEGER" },
                    "session_feel": { "type": "STRING" },
                    "technique_notes": { "type": "STRING" }
                },
                "required": ["activity_id"]
            }
        },
        {
            "name": "propose_calendar_action",
            "description": "Propose an atomic batch of calendar & plan.json mutations (reschedule, edit, skip, add, or remove sessions) surfaced as a 1-click Apply to Calendar card. Never mutates plan.json or outcomes.json directly.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "summary": {
                        "type": "STRING",
                        "description": "Concise human-readable summary of the proposed schedule adjustment."
                    },
                    "operations": {
                        "type": "ARRAY",
                        "description": "Ordered list of calendar operations to apply atomically.",
                        "items": {
                            "type": "OBJECT",
                            "properties": {
                                "action": {
                                    "type": "STRING",
                                    "enum": ["reschedule", "edit", "skip", "add", "remove"],
                                    "description": "Operation kind."
                                },
                                "session_id": {
                                    "type": "STRING",
                                    "description": "Target session ID from plan.json (required for reschedule, edit, skip, remove)."
                                },
                                "date": {
                                    "type": "STRING",
                                    "description": "Target date in YYYY-MM-DD (required for add; optional fallback for skip)."
                                },
                                "new_date": {
                                    "type": "STRING",
                                    "description": "Destination date in YYYY-MM-DD (required for reschedule)."
                                },
                                "title": { "type": "STRING" },
                                "type": {
                                    "type": "STRING",
                                    "description": "Optional RunTypology raw value (e.g. run_walk_reentry, easy_aerobic, long_run, cross_train_aerobic, strength, mobility_recovery)."
                                },
                                "target_distance_km": {
                                    "type": "ARRAY",
                                    "items": { "type": "NUMBER" }
                                },
                                "target_duration_min": {
                                    "type": "ARRAY",
                                    "items": { "type": "NUMBER" }
                                },
                                "hr_cap_bpm": { "type": "INTEGER" },
                                "shoe_constraints": {
                                    "type": "ARRAY",
                                    "items": { "type": "STRING" }
                                },
                                "notes": { "type": "STRING" },
                                "modality": { "type": "STRING" },
                                "purpose": { "type": "STRING" },
                                "rpe_cap": { "type": "INTEGER" },
                                "skip_reason": {
                                    "type": "STRING",
                                    "description": "Reason logged to outcomes.json when action is skip."
                                }
                            },
                            "required": ["action"]
                        }
                    }
                },
                "required": ["summary", "operations"]
            }
        }
    ])
}

pub fn apply_coach_proposal(store: &SharedStore, proposal: &CoachUpdateProposal) -> Result<(), String> {
    if proposal.target_file != "COACH_PROFILE.md" && proposal.target_file != "TRAINING_PLAN.md" {
        return Err(format!("Unsupported proposal target_file: {}", proposal.target_file));
    }
    let current = store.read_text(&proposal.target_file).map_err(|e| e.to_string())?.unwrap_or_default();
    let mut updated = replacing_section(&current, &proposal.updated_section_markdown);
    let today = Local::now().format("%Y-%m-%d").to_string();
    let history_entry = format!("- `{today}`: {} [target: {}]", proposal.reason, proposal.target_file);
    updated = append_history_entry(&history_entry, &updated);
    store
        .write_text_atomic(&proposal.target_file, &updated)
        .map_err(|e| e.to_string())?;
    if proposal.target_file == "TRAINING_PLAN.md" {
        if let Some(ref plan) = proposal.plan_json {
            store
                .write_json_atomic("plan.json", plan)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn append_history_entry(entry: &str, markdown: &str) -> String {
    let lines: Vec<&str> = markdown.lines().collect();
    if let Some(idx) = lines.iter().position(|l| l.trim() == "## Change History") {
        let mut next: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        next.insert(idx + 1, entry.to_string());
        format!("{}\n", next.join("\n"))
    } else {
        format!("{}\n\n## Change History\n{entry}\n", markdown.trim_end())
    }
}

pub fn slice_fit_track_by_km(track: &FitTrackAnalysis, start_km: f64, end_km: f64) -> Value {
    let start_m = start_km.max(0.0) * 1000.0;
    let end_m = end_km.max(start_km) * 1000.0;
    let pts: Vec<&FitTrackPoint> = track
        .full_points
        .iter()
        .filter(|p| p.distance_m >= start_m && p.distance_m <= end_m)
        .collect();
    json!({
        "garmin_id": track.garmin_id,
        "start_km": start_km,
        "end_km": end_km,
        "point_count": pts.len(),
        "points": pts.into_iter().take(180).collect::<Vec<_>>()
    })
}

fn tool_status_label(name: &str) -> &'static str {
    match name {
        "get_activity_detail" => "Auditing .fit track & decoupling…",
        "get_recent_activities" => "Reading recent activities…",
        "get_wellness_history" => "Analyzing sleep, HRV & wellness history…",
        "get_training_load_and_records" => "Computing training load & records…",
        "get_readiness_and_plan" => "Checking readiness gatekeeper & plan…",
        "get_lifetime_and_yearly_history" => "Auditing lifetime & 365-day training history…",
        "get_crosstraining_block_impact" => "Analyzing cross-training block impact…",
        "get_gear_forensics" => "Inspecting shoe rotation & mileage…",
        "propose_coach_update" => "Drafting profile/plan update…",
        "propose_calendar_action" => "Drafting calendar action proposal…",
        "query_run_slice" => "Inspecting run kilometer slice…",
        "fetch_1hz_window" => "Fetching 1Hz second-by-second window…",
        "append_training_ledger" => "Appending entry to ASPI_Training_Log.txt…",
        "update_post_run_context" => "Updating post-run hydration & Tempe status…",
        _ => "Running coach tool…",
    }
}

pub fn parse_usage_metadata(
    usage: &Value,
    profile: &str,
    model: &str,
    finish_reason: &str,
) -> CoachUsageEntry {
    CoachUsageEntry {
        timestamp: Utc::now().to_rfc3339(),
        profile: profile.to_string(),
        model: model.to_string(),
        prompt_tokens: usage["promptTokenCount"].as_i64().unwrap_or(0) as i32,
        candidates_tokens: usage["candidatesTokenCount"].as_i64().unwrap_or(0) as i32,
        thoughts_tokens: usage["thoughtsTokenCount"].as_i64().unwrap_or(0) as i32,
        total_tokens: usage["totalTokenCount"].as_i64().unwrap_or(0) as i32,
        cached_tokens: usage["cachedContentTokenCount"].as_i64().map(|v| v as i32),
        finish_reason: finish_reason.to_string(),
    }
}

pub fn build_gemini_contents_with_volatile_prefix(
    history: &[CoachChatTurn],
    user_prompt: &str,
    volatile_context: Option<&str>,
    intake_parts: Vec<Value>,
) -> Vec<Value> {
    let mut contents: Vec<Value> = history
        .iter()
        .filter_map(|turn| {
            let trimmed = turn.text.trim();
            if trimmed.is_empty() {
                return None;
            }
            let role = if turn.role == "assistant" || turn.role == "model" {
                "model"
            } else {
                "user"
            };
            Some(json!({
                "role": role,
                "parts": [{ "text": trimmed }]
            }))
        })
        .collect();

    let mut current_parts: Vec<Value> = Vec::new();
    if let Some(volatile) = volatile_context.map(str::trim).filter(|s| !s.is_empty()) {
        current_parts.push(json!({
            "text": format!("{volatile}\n\n=== ATHLETE MESSAGE ===")
        }));
    }
    current_parts.push(json!({ "text": user_prompt }));
    current_parts.extend(intake_parts);

    contents.push(json!({
        "role": "user",
        "parts": current_parts
    }));
    contents
}

pub const MAX_INLINE_AUDIO_BASE64_CHARS: usize = 6_000_000;
pub const VOICE_CHECKIN_DEFAULT_DIRECTIVE: &str = "Listen to this athlete voice check-in. Extract any subjective soreness/pain (calf, sesamoid, Achilles, legs), RPE (1-10), session feel, intra-run fluid intake (ml), Tempe confirmation, or schedule change requests. If post-run data was reported, immediately call update_post_run_context (activity_id: \"latest\"). If a schedule adjustment is warranted or requested, emit propose_calendar_action. Briefly confirm what you heard and logged.";

pub fn normalize_and_validate_audio_attachment(
    att: &InlineAudioAttachment,
) -> Result<Value, String> {
    let clean_mime = att
        .mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let allowed = matches!(
        clean_mime.as_str(),
        "audio/webm"
            | "audio/mp4"
            | "audio/m4a"
            | "audio/aac"
            | "audio/ogg"
            | "audio/mpeg"
            | "audio/wav"
            | "audio/flac"
    );
    if !allowed {
        return Err(format!("Unsupported audio MIME type '{clean_mime}'."));
    }
    let trimmed_data = att.data_base64.trim();
    if trimmed_data.is_empty() {
        return Err("Audio attachment payload is empty.".to_string());
    }
    if trimmed_data.len() > MAX_INLINE_AUDIO_BASE64_CHARS {
        return Err("Audio attachment exceeds maximum inline size limit.".to_string());
    }
    Ok(json!({
        "inlineData": {
            "mimeType": clean_mime,
            "data": trimmed_data
        }
    }))
}

#[allow(clippy::too_many_arguments)]
pub async fn run_gemini_coach_turn(
    app: Option<&AppHandle>,
    api_key: &str,
    system_instruction: &str,
    volatile_turn_context: Option<&str>,
    history: &[CoachChatTurn],
    user_prompt: &str,
    store: &SharedStore,
    db: Option<&Database>,
    activities: &[ActivityRecord],
    days: &[DayRecord],
    model_settings: &ModelSettings,
    intake_files: &[IntakeQueuedFile],
    audio_attachment: Option<&InlineAudioAttachment>,
) -> Result<CoachTurnResult, String> {
    let resolved = resolve_model(ModelScope::Coach, model_settings);
    let safe_model_id = validate_gemini_model_id(&resolved.model_id)?;
    let client = Client::new();
    let endpoint = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{safe_model_id}:streamGenerateContent?alt=sse"
    );

    let attachments_dir = store.root().join("attachments");
    let mut intake_parts: Vec<Value> = Vec::new();
    if let Ok(canon_attachments) = std::fs::canonicalize(&attachments_dir) {
        for f in intake_files {
            let rel = f.relative_path.trim().trim_start_matches(['/', '\\']);
            if rel.is_empty() || rel.contains("..") || rel.contains('\0') {
                continue;
            }
            let rel_path = std::path::Path::new(rel);
            if rel_path.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            }) {
                continue;
            }
            let full_path = store.root().join(rel_path);
            let Ok(meta) = std::fs::symlink_metadata(&full_path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            let Ok(canon_file) = std::fs::canonicalize(&full_path) else {
                continue;
            };
            if !canon_file.starts_with(&canon_attachments) {
                continue;
            }
            let lower_name = f.file_name.to_lowercase();
            if lower_name.ends_with(".pdf") || f.mime_type == "application/pdf" {
                if let Ok(bytes) = std::fs::read(&canon_file) {
                    if bytes.len() <= 15 * 1024 * 1024 {
                        intake_parts.push(json!({
                            "inlineData": {
                                "mimeType": "application/pdf",
                                "data": base64_encode(&bytes)
                            }
                        }));
                    } else {
                        intake_parts.push(json!({
                            "text": format!("Note: Uploaded PDF '{}' exceeds 15 MB inline limit.", f.file_name)
                        }));
                    }
                }
            } else if lower_name.ends_with(".fit") {
                let summary = match crate::garmin::summarize_fit_file_for_intake(&canon_file) {
                    Ok(s) => s,
                    Err(e) => format!("Failed to parse {}: {e}", f.file_name),
                };
                intake_parts.push(json!({
                    "text": format!("=== Uploaded Garmin FIT Intake ({}) ===\n{summary}", f.file_name)
                }));
            } else if let Ok(raw) = std::fs::read_to_string(&canon_file) {
                let snippet: String = raw.chars().take(16_000).collect();
                intake_parts.push(json!({
                    "text": format!("=== Uploaded Intake Notes ({}) ===\n{snippet}", f.file_name)
                }));
            }
        }
    }

    let effective_prompt = if let Some(att) = audio_attachment {
        intake_parts.push(normalize_and_validate_audio_attachment(att)?);
        let trimmed = user_prompt.trim();
        if trimmed.is_empty() {
            VOICE_CHECKIN_DEFAULT_DIRECTIVE.to_string()
        } else {
            format!("{trimmed}\n\n{VOICE_CHECKIN_DEFAULT_DIRECTIVE}")
        }
    } else {
        user_prompt.to_string()
    };

    let mut contents = build_gemini_contents_with_volatile_prefix(
        history,
        &effective_prompt,
        volatile_turn_context,
        intake_parts,
    );
    let mut proposals = Vec::new();
    let mut calendar_proposals = Vec::new();
    let mut post_run_context_updated = false;
    let mut final_text = String::new();
    let mut last_prompt_tokens = 0_i32;
    let mut last_cached_tokens = 0_i32;

    for _round in 0..8 {
        let body = json!({
            "systemInstruction": { "parts": [{ "text": system_instruction }] },
            "contents": contents,
            "tools": [{ "functionDeclarations": gemini_tool_declarations() }],
            "generationConfig": {
                "temperature": 0.4,
                "maxOutputTokens": 8192,
                "thinkingConfig": { "thinkingLevel": resolved.thinking_level.as_str() }
            }
        });

        let resp = client
            .post(&endpoint)
            .header("x-goog-api-key", api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| e.to_string())?;

        if !resp.status().is_success() {
            let code = resp.status();
            if code.as_u16() == 429 {
                return Err("Gemini rate limit reached (HTTP 429). Please wait a moment before trying again.".to_string());
            }
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("Gemini API error ({code}): {text}"));
        }

        let mut model_parts: Vec<Value> = Vec::new();
        let mut function_calls: Vec<(String, Value)> = Vec::new();
        let mut finish_reason = "STOP".to_string();
        let mut usage_entry: Option<CoachUsageEntry> = None;

        let mut stream = resp.bytes_stream();
        let mut buffer = String::new();

        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| e.to_string())?;
            buffer.push_str(&String::from_utf8_lossy(&bytes));

            while let Some(pos) = buffer.find('\n') {
                let line = buffer[..pos].trim_end_matches('\r').to_string();
                buffer.drain(..=pos);

                if !line.starts_with("data: ") {
                    continue;
                }
                let json_str = line["data: ".len()..].trim();
                if json_str.is_empty() || json_str == "[DONE]" {
                    continue;
                }
                let Ok(obj) = serde_json::from_str::<Value>(json_str) else {
                    continue;
                };

                if let Some(reason) = obj["candidates"][0]["finishReason"].as_str() {
                    finish_reason = reason.to_string();
                }

                if let Some(parts) = obj["candidates"][0]["content"]["parts"].as_array() {
                    for part in parts {
                        let is_thought = part["thought"].as_bool() == Some(true);
                        if let Some(fc) = part.get("functionCall") {
                            let name = fc["name"].as_str().unwrap_or_default().to_string();
                            let args = fc["args"].clone();
                            let mut fc_part = json!({ "functionCall": { "name": name, "args": args } });
                            if let Some(sig) = part.get("thoughtSignature").or_else(|| part.get("thought_signature")) {
                                fc_part["thoughtSignature"] = sig.clone();
                            }
                            model_parts.push(fc_part);
                            function_calls.push((name, args));
                        } else {
                            if is_thought || part.get("text").is_none() {
                                let mut normalized = part.clone();
                                if normalized.get("thoughtSignature").is_none() {
                                    if let Some(sig) = normalized.get("thought_signature").cloned() {
                                        if let Some(map) = normalized.as_object_mut() {
                                            map.insert("thoughtSignature".to_string(), sig);
                                            map.remove("thought_signature");
                                        }
                                    }
                                }
                                model_parts.push(normalized);
                            }
                            if !is_thought {
                                if let Some(delta) = part["text"].as_str() {
                                    if !delta.is_empty() {
                                        final_text.push_str(delta);
                                        if let Some(app_handle) = app {
                                            let _ = app_handle.emit("coach:delta", json!({ "delta": delta }));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(usage) = obj.get("usageMetadata") {
                    usage_entry = Some(parse_usage_metadata(
                        usage,
                        "COACH",
                        &resolved.model_id,
                        &finish_reason,
                    ));
                }
            }
        }

        if let Some(entry) = usage_entry {
            last_prompt_tokens = entry.prompt_tokens;
            last_cached_tokens = entry.cached_tokens.unwrap_or(0);
            let _ = store.append_usage_log(&entry);
        }

        if function_calls.is_empty() {
            break;
        }

        let mut response_parts = Vec::new();
        for (name, args) in function_calls {
            let label = tool_status_label(&name);
            if let Some(app_handle) = app {
                let _ = app_handle.emit(
                    "coach:tool_status",
                    json!({ "tool": name, "label": label, "active": true }),
                );
            }
            let tool_resp = execute_tool(
                &name,
                &args,
                store,
                db,
                activities,
                days,
                &mut proposals,
                &mut calendar_proposals,
            );
            if name == "update_post_run_context" && tool_resp.get("error").is_none() {
                post_run_context_updated = true;
            }
            if let Some(app_handle) = app {
                let _ = app_handle.emit(
                    "coach:tool_status",
                    json!({ "tool": name, "label": label, "active": false }),
                );
            }
            response_parts.push(json!({
                "functionResponse": {
                    "name": name,
                    "response": tool_resp
                }
            }));
        }

        contents.push(json!({ "role": "model", "parts": model_parts }));
        contents.push(json!({ "role": "user", "parts": response_parts }));
    }

    let consolidated = consolidate_proposals(proposals);
    Ok(CoachTurnResult {
        text: final_text,
        proposals: consolidated,
        calendar_action_proposals: calendar_proposals,
        post_run_context_updated,
        last_turn_prompt_tokens: last_prompt_tokens,
        last_turn_cached_tokens: last_cached_tokens,
    })
}

pub fn is_trail_or_hilly(type_key: &str, elevation_gain_m: f64, distance_km: f64) -> bool {
    let lower = type_key.to_lowercase();
    if lower == "trail_running" || lower.contains("trail") {
        return true;
    }
    distance_km > 0.0 && (elevation_gain_m / distance_km.max(0.1)) >= 15.0
}

pub fn compute_activity_compliance(
    act: &ActivityRecord,
    splits: Option<&[FitSplit]>,
    config: &AthleteConfig,
) -> Value {
    let pace_floor = if config.medical.enforce_pace_floor {
        config.medical.min_pace_sec_per_km.map(|v| v as f64)
    } else {
        None
    };
    let vt1_ceiling = if config.medical.enforce_easy_hr_ceiling {
        config
            .medical
            .easy_hr_ceiling_bpm
            .or(config.specs.vt1_ceiling_bpm)
    } else {
        config.specs.vt1_ceiling_bpm
    };

    let dist_km = act.distance_km();
    let vert_m_per_km: Option<f64> = if dist_km > 0.0 {
        Some(act.elevation_gain_m / dist_km.max(0.1))
    } else if let Some(sp) = splits {
        let total_km = sp.iter().map(|s| s.distance_m).sum::<f64>() / 1000.0;
        let total_climb = sp.iter().map(|s| s.elevation_gain_m.max(0.0)).sum::<f64>();
        if total_km > 0.0 && total_climb > 0.0 {
            Some(total_climb / total_km.max(0.1))
        } else {
            None
        }
    } else {
        None
    };

    let lower_type = act.type_key.to_lowercase();
    let trail_or_hilly = lower_type == "trail_running"
        || lower_type.contains("trail")
        || vert_m_per_km.unwrap_or(0.0) >= 15.0;

    let mut result = serde_json::Map::new();
    if trail_or_hilly {
        result.insert("is_trail_or_hilly".to_string(), json!(true));
    }
    if let Some(v) = vert_m_per_km {
        result.insert("vert_m_per_km".to_string(), json!(round1(v)));
    }

    if let Some(sp) = splits.filter(|s| !s.is_empty()) {
        let mut pace_violations = Vec::new();
        let mut vt1_violations = Vec::new();
        for s in sp {
            if s.distance_m < 200.0 {
                continue;
            }
            let pace_sec = s.pace_sec_per_km.unwrap_or_else(|| s.duration_sec / (s.distance_m / 1000.0));
            if !trail_or_hilly {
                if let Some(pf) = pace_floor {
                    if pace_sec < pf {
                        pace_violations.push(json!({
                            "km_index": s.km_index,
                            "pace_min_per_km": AthleteConfig::format_pace(pace_sec.round() as i32),
                        }));
                    }
                }
            }
            if let (Some(ceil), Some(avg_hr)) = (vt1_ceiling, s.avg_hr_bpm) {
                if avg_hr > ceil as f64 {
                    vt1_violations.push(json!({
                        "km_index": s.km_index,
                        "avg_hr_bpm": avg_hr.round() as i32,
                    }));
                }
            }
        }
        if let Some(pf) = pace_floor {
            result.insert(
                "pace_floor_min_per_km".to_string(),
                json!(AthleteConfig::format_pace(pf.round() as i32)),
            );
            result.insert(
                "pace_floor_violations_count".to_string(),
                json!(if trail_or_hilly { 0 } else { pace_violations.len() }),
            );
            result.insert(
                "pace_floor_violations".to_string(),
                if trail_or_hilly { json!([]) } else { json!(pace_violations) },
            );
            if trail_or_hilly {
                result.insert(
                    "pace_floor_exempt_reason".to_string(),
                    json!("trail_or_hilly_elevation_profile"),
                );
            }
        }
        if let Some(ceil) = vt1_ceiling {
            result.insert("vt1_ceiling_bpm".to_string(), json!(ceil));
            result.insert("vt1_violations_count".to_string(), json!(vt1_violations.len()));
            result.insert("vt1_violations".to_string(), json!(vt1_violations));
        }
    } else {
        if let Some(pf) = pace_floor {
            result.insert(
                "pace_floor_min_per_km".to_string(),
                json!(AthleteConfig::format_pace(pf.round() as i32)),
            );
            if trail_or_hilly {
                result.insert("avg_pace_below_floor".to_string(), json!(false));
                result.insert(
                    "pace_floor_exempt_reason".to_string(),
                    json!("trail_or_hilly_elevation_profile"),
                );
            } else if dist_km > 0.1 && act.moving_duration_sec > 0.0 {
                let avg_pace = act.moving_duration_sec / dist_km;
                result.insert("avg_pace_below_floor".to_string(), json!(avg_pace < pf));
            }
        }
        if let Some(ceil) = vt1_ceiling {
            result.insert("vt1_ceiling_bpm".to_string(), json!(ceil));
            if let Some(avg_hr) = act.average_hr {
                result.insert("avg_hr_above_vt1".to_string(), json!(avg_hr > ceil as f64));
            }
        }
    }

    Value::Object(result)
}

fn format_swim_pace(sec_per_100m: f64) -> String {
    let total = sec_per_100m.round().max(0.0) as i32;
    format!("{}:{:02}/100m", total / 60, total % 60)
}

pub fn build_activity_detail_tool_payload(
    act: &ActivityRecord,
    store: &SharedStore,
    db: Option<&Database>,
    activities: &[ActivityRecord],
) -> Value {
    let track = db.and_then(|d| d.get_fit_track(act.garmin_id).ok()).flatten();
    let sport_family = classify_sport_family(&act.type_key);
    let water_sport = is_water_sport(&act.type_key);
    let notes = act.normalized_notes().map(str::to_string);
    let mut ctx_owned = act.post_run_context.clone();
    if let Some(ref n) = notes {
        let c = ctx_owned.get_or_insert_with(PostRunContext::default);
        if c.garmin_notes.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none() {
            c.garmin_notes = Some(n.clone());
        }
    }
    if water_sport {
        ctx_owned = ctx_owned.map(|c| c.without_sweat_metrics());
    }
    let ctx = ctx_owned.as_ref();
    let effective_temp_source = if water_sport {
        None
    } else {
        Some(
            ctx.map(|c| {
                c.effective_temp_source(
                    track
                        .as_ref()
                        .map(|t| t.temp_source.as_str())
                        .or(act.fit_temp_source.as_deref()),
                )
            })
            .unwrap_or_else(|| {
                track
                    .as_ref()
                    .map(|t| t.temp_source.clone())
                    .or_else(|| act.fit_temp_source.clone())
                    .unwrap_or_else(default_temp_source)
            }),
        )
    };
    let weights = db.and_then(|d| d.list_weight_entries(60).ok()).unwrap_or_default();
    let windows = scale_matcher::activity_windows(activities);
    let cfg = store.load_athlete_config().ok().flatten().unwrap_or_default();
    let ref_epoch = scale_matcher::parse_activity_epoch_sec(&act.start_iso)
        .unwrap_or_else(|| Utc::now().timestamp());
    let resolved_weight = if water_sport {
        None
    } else {
        scale_matcher::resolve_effective_weight(
            ctx,
            ref_epoch,
            &weights,
            &windows,
            cfg.specs.weight_kg,
        )
    };
    let user_profile = db.and_then(|d| d.get_user_profile().ok());
    let runner_cfg = user_profile.as_ref().map(|p| &p.runner_config);
    let mut forensic = track.as_ref().and_then(|t| t.forensic_telemetry.clone());
    let needs_zone_recompute = match forensic.as_ref() {
        Some(f) => f.hr_zones.as_ref().map_or(false, |z| z.z2_max.is_none()),
        None => true,
    };
    if let Some(ref t) = track {
        if needs_zone_recompute && (!t.full_points.is_empty() || t.swim_summary.is_some()) {
            forensic = Some(
                crate::forensic_extractor::extract_forensic_telemetry_sport_aware_with_runner(
                    &t.full_points,
                    &t.laps,
                    &t.temp_source,
                    sport_family,
                    t.swim_summary.as_ref(),
                    &cfg,
                    runner_cfg,
                ),
            );
        }
    }
    if let Some(ref mut f) = forensic {
        if let Some(ref ts) = effective_temp_source {
            f.temp_source = ts.clone();
        }
        f.garmin_notes = notes.clone();
    }

    let is_running = sport_family == SportFamily::Running;
    let compliance = if is_running {
        compute_activity_compliance(
            act,
            track.as_ref().map(|t| t.splits.as_slice()),
            &cfg,
        )
    } else {
        Value::Object(serde_json::Map::new())
    };
    let trail_or_hilly = is_running && is_trail_or_hilly(&act.type_key, act.elevation_gain_m, act.distance_km());
    let reconciled_audit = if is_running {
        track.as_ref().map(|t| {
            let mut a = t.audit.clone();
            if trail_or_hilly {
                a.is_trail_or_hilly = true;
                if a.vert_m_per_km.is_none() && act.distance_km() > 0.0 {
                    a.vert_m_per_km = Some(round1(act.elevation_gain_m / act.distance_km().max(0.1)));
                }
                a.pace_floor_violations = 0;
                a.compliant = a.hr_ceiling_violations == 0;
                if a.pace_floor_sec_per_km.is_some() {
                    a.pace_floor_exempt_reason = Some("trail_or_hilly_elevation_profile".to_string());
                }
            }
            a
        })
    } else {
        None
    };

    let swim_hr_offset_bpm = cfg
        .availability
        .cross_training_profile
        .iter()
        .find(|s| s.modality == CrossTrainingModality::Swimming)
        .and_then(|s| s.hr_offset_bpm);

    let dur_sec = if act.moving_duration_sec > 0.0 {
        act.moving_duration_sec
    } else {
        act.duration_sec
    };
    let avg_pace_sec_per_100m = if sport_family == SportFamily::Swimming {
        track
            .as_ref()
            .and_then(|t| t.swim_summary.as_ref())
            .and_then(|s| s.avg_pace_sec_per_100m)
            .or_else(|| {
                if act.distance_m > 20.0 && dur_sec > 0.0 {
                    Some(round1(dur_sec / (act.distance_m / 100.0)))
                } else {
                    None
                }
            })
    } else {
        None
    };
    let median_pace_sec_per_100m = if sport_family == SportFamily::Swimming {
        track
            .as_ref()
            .and_then(|t| t.swim_summary.as_ref())
            .and_then(|s| s.median_pace_sec_per_100m)
    } else {
        None
    };
    let avg_speed_kmh = if sport_family == SportFamily::Cycling && act.distance_m > 50.0 && dur_sec > 0.0 {
        Some(round1((act.distance_m / 1000.0) / (dur_sec / 3600.0)))
    } else {
        track
            .as_ref()
            .and_then(|t| t.forensic_telemetry.as_ref())
            .and_then(|f| f.sport_summary.as_ref())
            .and_then(|s| s.avg_speed_kmh)
    };

    let feel_matrix = ctx.and_then(|c| {
        if c.rpe.is_some() || c.session_feel.is_some() || c.technique_notes.as_ref().map_or(false, |s| !s.trim().is_empty()) {
            Some(json!({
                "rpe": c.rpe,
                "session_feel": c.session_feel,
                "technique_notes": c.technique_notes,
            }))
        } else {
            None
        }
    });

    let coaching_units = match sport_family {
        SportFamily::Swimming => json!({
            "distance_unit": "m",
            "primary_pace_unit": "min/100m",
            "swim_hr_offset_bpm": swim_hr_offset_bpm,
            "avg_pace_sec_per_100m": avg_pace_sec_per_100m,
            "avg_pace_min_per_100m": avg_pace_sec_per_100m.map(format_swim_pace),
            "median_pace_sec_per_100m": median_pace_sec_per_100m,
            "median_pace_min_per_100m": median_pace_sec_per_100m.map(format_swim_pace),
            "forbidden_metrics": ["min/km", "km/h", "running_cadence_spm", "gct_ms", "stance_balance", "sweat_matrix", "tempe_sensor"],
        }),
        SportFamily::Cycling => json!({
            "distance_unit": "km",
            "primary_speed_unit": "km/h",
            "avg_speed_kmh": avg_speed_kmh,
            "cadence_unit": "rpm",
            "power_unit": "W",
        }),
        SportFamily::StrengthHiit | SportFamily::OtherCardio => json!({
            "primary_focus": "duration, HR zones, aerobic/anaerobic TE, training load, systemic & muscular recovery",
            "skip_running_pace_floor": true,
        }),
        SportFamily::Running => json!({
            "distance_unit": "km",
            "primary_pace_unit": "min/km",
            "cadence_unit": "spm",
        }),
    };

    let mut payload = json!({
        "activity": act,
        "sport_family": sport_family.as_str(),
        "is_water_sport": water_sport,
        "coaching_units": coaching_units,
        "garmin_notes": notes,
        "is_hyrox": act.is_hyrox,
        "post_run_context": ctx_owned,
        "feel_matrix": feel_matrix,
        "sweat_status": if water_sport { None } else { ctx.and_then(|c| c.sweat_status.as_deref()) },
        "net_fluid_deficit_kg": if water_sport { None } else { ctx.and_then(|c| c.net_fluid_deficit_kg) },
        "provisional_sweat_rate_l_hr": if water_sport { None } else { ctx.and_then(|c| c.provisional_sweat_rate_l_hr) },
        "final_sweat_rate_l_hr": if water_sport { None } else { ctx.and_then(|c| c.final_sweat_rate_l_hr) },
        "pre_weigh_in_offset_min": if water_sport { None } else { ctx.and_then(|c| c.pre_weigh_in_offset_min) },
        "post_weigh_in_offset_min": if water_sport { None } else { ctx.and_then(|c| c.post_weigh_in_offset_min) },
        "effective_weight_kg": resolved_weight.as_ref().map(|w| w.weight_kg),
        "weight_source": resolved_weight.as_ref().map(|w| w.source.as_str()),
        "is_weight_provisional": resolved_weight.as_ref().map(|w| w.is_provisional),
        "temp_source": effective_temp_source,
        "fit_track_cached": track.is_some(),
        "fit_parser_version": track.as_ref().map(|t| t.parser_version),
        "fit_track_stale": track.as_ref().map_or(false, |t| t.parser_version < 3),
        "splits": if is_running { track.as_ref().map(|t| &t.splits) } else { None },
        "laps": track.as_ref().map(|t| &t.laps),
        "swim_summary": track.as_ref().and_then(|t| t.swim_summary.as_ref()),
        "swim_lengths": track.as_ref().map(|t| &t.swim_lengths),
        "session_calories": track.as_ref().and_then(|t| t.session_calories),
        "aerobic_te": track.as_ref().and_then(|t| t.aerobic_te),
        "anaerobic_te": track.as_ref().and_then(|t| t.anaerobic_te),
        "compromised_run_audit": if is_running { track.as_ref().and_then(|t| t.compromised_run_audit.as_ref()) } else { None },
        "hyrox_dissection": if is_running { track.as_ref().and_then(|t| t.hyrox_dissection.as_ref()) } else { None },
        "forensic_telemetry": forensic,
        "decoupling_pct": if is_running { track.as_ref().and_then(|t| t.decoupling_pct) } else { None },
        "guardrail_audit": reconciled_audit,
    });
    if !compliance.as_object().map_or(true, |m| m.is_empty()) {
        payload["stage_d_compliance"] = compliance;
    }
    payload
}

pub fn build_garmin_weight_json(entry: &WeightEntry, now_epoch: i64) -> Value {
    let date_str = entry
        .timestamp_iso
        .get(..10)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            chrono::DateTime::<Utc>::from_timestamp(entry.timestamp_epoch_sec, 0)
                .map(|dt| dt.format("%Y-%m-%d").to_string())
                .unwrap_or_default()
        });
    let mut obj = json!({
        "weight_kg": entry.weight_kg,
        "date": date_str,
        "timestamp_iso": entry.timestamp_iso,
        "source": entry.source,
        "is_fresh": scale_matcher::is_fresh_baseline(entry, now_epoch),
        "authoritative": true,
    });
    if let Some(bf) = entry.body_fat_pct {
        obj["body_fat_pct"] = json!(bf);
    }
    if let Some(mm) = entry.muscle_mass_kg {
        obj["muscle_mass_kg"] = json!(mm);
    }
    obj
}

pub fn build_wellness_history_tool_payload(
    config: &AthleteConfig,
    days: &[DayRecord],
    weights: &[WeightEntry],
    activities: &[ActivityRecord],
    requested_days: usize,
    now_epoch: i64,
) -> Value {
    let count = requested_days.clamp(1, 60);
    let slice: Vec<DayRecord> = days
        .iter()
        .take(count)
        .map(|d| {
            let mut slim = d.clone();
            slim.body_battery_series = None;
            slim
        })
        .collect();
    let ref_dt = chrono::DateTime::<Utc>::from_timestamp(now_epoch, 0).unwrap_or_else(Utc::now);
    let rhr_samples: Vec<(DateTime<Utc>, Option<i32>)> = days
        .iter()
        .filter_map(|d| {
            NaiveDate::parse_from_str(&d.date, "%Y-%m-%d")
                .ok()
                .and_then(|nd| nd.and_hms_opt(12, 0, 0))
                .map(|ndt| (DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc), d.resting_hr))
        })
        .collect();
    let resolved_rhr = config.resolved_resting_hr_baseline(&rhr_samples, ref_dt);
    let windows = scale_matcher::activity_windows(activities);
    let latest_garmin_weight = scale_matcher::latest_baseline_weigh_in(weights, &windows)
        .map(|w| build_garmin_weight_json(w, now_epoch));
    let recent_weight_entries: Vec<Value> = weights
        .iter()
        .take(14)
        .map(|entry| {
            let date_str = entry
                .timestamp_iso
                .get(..10)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    chrono::DateTime::<Utc>::from_timestamp(entry.timestamp_epoch_sec, 0)
                        .map(|dt| dt.format("%Y-%m-%d").to_string())
                        .unwrap_or_default()
                });
            let mut row = json!({
                "date": date_str,
                "timestamp_iso": entry.timestamp_iso,
                "weight_kg": entry.weight_kg,
                "source": entry.source,
                "is_post_run_dehydrated": scale_matcher::is_post_run_dehydrated(entry.timestamp_epoch_sec, &windows),
            });
            if let Some(bf) = entry.body_fat_pct {
                row["body_fat_pct"] = json!(bf);
            }
            if let Some(mm) = entry.muscle_mass_kg {
                row["muscle_mass_kg"] = json!(mm);
            }
            row
        })
        .collect();

    let mut payload = json!({
        "count": slice.len(),
        "days": slice,
    });
    if let Some(r) = resolved_rhr {
        payload["baseline_rhr_bpm"] = json!(r.bpm);
        payload["rhr_baseline_source"] = json!(r.source);
    }
    if let Some(latest) = latest_garmin_weight {
        payload["latest_garmin_weight"] = latest;
    }
    if !recent_weight_entries.is_empty() {
        payload["recent_weight_entries"] = json!(recent_weight_entries);
    }
    payload
}

pub fn build_readiness_and_plan_tool_payload(
    store: &SharedStore,
    activities: &[ActivityRecord],
    days: &[DayRecord],
    weights: &[WeightEntry],
    now: DateTime<Utc>,
) -> Value {
    let config = store.load_athlete_config().ok().flatten().unwrap_or_default();
    let today_str = now.format("%Y-%m-%d").to_string();
    let plan = store
        .load_plan_with_auto_rollover(&today_str, &now.to_rfc3339())
        .ok()
        .flatten();
    let gear = store.read_json::<GearInventoryFile>("gear_inventory.json").ok().flatten();
    let rhr_samples: Vec<(DateTime<Utc>, Option<i32>)> = days
        .iter()
        .filter_map(|d| {
            NaiveDate::parse_from_str(&d.date, "%Y-%m-%d")
                .ok()
                .and_then(|nd| nd.and_hms_opt(12, 0, 0))
                .map(|ndt| (DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc), d.resting_hr))
        })
        .collect();
    let resolved_rhr = config.resolved_resting_hr_baseline(&rhr_samples, now);
    let output = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &config,
        activities,
        days,
        plan: plan.as_ref(),
        gear_inventory: gear.as_ref(),
    });
    let _ = output.persist(store.root());
    let windows = scale_matcher::activity_windows(activities);
    let latest_garmin_weight = scale_matcher::latest_baseline_weigh_in(weights, &windows)
        .map(|w| build_garmin_weight_json(w, now.timestamp()));
    let mut payload = json!({
        "execution_mode": "self_contained",
        "readiness_state": output.readiness_state,
        "today_adapted_target": output.authoritative_target,
        "plan": plan
    });
    if let Some(r) = resolved_rhr {
        payload["baseline_rhr_bpm"] = json!(r.bpm);
        payload["rhr_baseline_source"] = json!(r.source);
    }
    if let Some(latest) = latest_garmin_weight {
        payload["latest_garmin_weight"] = latest;
    }
    payload
}

pub fn build_training_summary_tool_payload(
    store: &SharedStore,
    db: Option<&Database>,
    activities: &[ActivityRecord],
    days: &[DayRecord],
    now: DateTime<Utc>,
) -> Value {
    let config = store.load_athlete_config().ok().flatten().unwrap_or_default();
    let user_profile = db.and_then(|d| d.get_user_profile().ok());
    let fit_cache = db
        .and_then(|d| d.load_fit_efficiency_cache().ok())
        .unwrap_or_default();
    let is_female = trends::infer_is_female(&config, user_profile.as_ref());
    let today = now.date_naive();
    let trends_snapshot = trends::compute_fitness_and_efficiency_trends(
        activities,
        days,
        &config,
        &fit_cache,
        is_female,
        90,
        today,
    );

    let window_stats = |window_days: i64| -> Value {
        let cutoff = now - Duration::days(window_days);
        let mut count = 0usize;
        let mut total_km = 0.0_f64;
        let mut total_min = 0.0_f64;
        let mut total_load = 0.0_f64;
        for a in activities {
            if let Some(dt) = parse_iso(&a.start_iso) {
                if dt >= cutoff && dt <= now {
                    count += 1;
                    total_km += a.distance_km();
                    total_min += act_active_seconds(a) / 60.0;
                    total_load += a.training_load.unwrap_or(0.0);
                }
            }
        }
        json!({
            "activity_count": count,
            "total_distance_km": (total_km * 100.0).round() / 100.0,
            "total_duration_min": (total_min * 10.0).round() / 10.0,
            "total_training_load": (total_load * 10.0).round() / 10.0,
        })
    };

    let w7 = window_stats(7);
    let w14 = window_stats(14);
    let w28 = window_stats(28);
    let acute_load = w7["total_training_load"].as_f64().unwrap_or(0.0);
    let chronic_load = w28["total_training_load"].as_f64().unwrap_or(0.0) / 4.0;
    let mut acwr = json!({
        "acute_7d_load": acute_load,
        "chronic_weekly_avg_28d_load": (chronic_load * 10.0).round() / 10.0,
    });
    if chronic_load > 0.0 {
        acwr["load_acwr"] = json!(((acute_load / chronic_load) * 100.0).round() / 100.0);
    }

    json!({
        "windows": {
            "7d": w7,
            "14d": w14,
            "28d": w28,
        },
        "acwr": acwr,
        "fitness_and_efficiency": {
            "current": trends_snapshot.current,
            "load_sources": trends_snapshot.load_sources,
            "efficiency_by_sport": trends_snapshot.efficiency_by_sport,
            "summary": trends::format_compact_coach_summary(&trends_snapshot),
        }
    })
}

pub fn propose_calendar_action_from_args(
    args: &Value,
    store: &SharedStore,
) -> (Value, Option<CalendarActionProposal>) {
    let raw_summary = args
        .get("summary")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let Some(raw_ops) = args.get("operations").and_then(|v| v.as_array()) else {
        return (
            json!({ "error": "propose_calendar_action requires a non-empty operations array." }),
            None,
        );
    };
    if raw_ops.is_empty() {
        return (
            json!({ "error": "propose_calendar_action requires a non-empty operations array." }),
            None,
        );
    }

    let mut parsed_ops: Vec<CalendarActionOp> = Vec::new();
    for raw in raw_ops {
        let Some(action_raw) = raw.get("action").and_then(|v| v.as_str()) else {
            continue;
        };
        let action = action_raw.trim().to_ascii_lowercase();
        if !matches!(
            action.as_str(),
            "reschedule" | "edit" | "skip" | "add" | "remove"
        ) {
            continue;
        }
        let opt_str = |key: &str| -> Option<String> {
            raw.get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let opt_f64_vec = |key: &str| -> Option<Vec<f64>> {
            let val = raw.get(key)?;
            if let Some(arr) = val.as_array() {
                let nums: Vec<f64> = arr.iter().filter_map(|x| x.as_f64()).collect();
                Some(nums)
            } else {
                val.as_f64().map(|n| vec![n])
            }
        };
        let opt_str_vec = |key: &str| -> Option<Vec<String>> {
            let arr = raw.get(key)?.as_array()?;
            Some(
                arr.iter()
                    .filter_map(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect(),
            )
        };
        let session_type = opt_str("type")
            .or_else(|| opt_str("session_type"))
            .and_then(|t| RunTypology::from_str_lossy(&t));

        parsed_ops.push(CalendarActionOp {
            action,
            session_id: opt_str("session_id"),
            date: opt_str("date"),
            new_date: opt_str("new_date"),
            title: opt_str("title"),
            session_type,
            target_distance_km: opt_f64_vec("target_distance_km"),
            target_duration_min: opt_f64_vec("target_duration_min"),
            hr_cap_bpm: raw.get("hr_cap_bpm").and_then(|v| v.as_i64()).map(|v| v as i32),
            shoe_constraints: opt_str_vec("shoe_constraints"),
            notes: opt_str("notes"),
            modality: opt_str("modality"),
            purpose: opt_str("purpose"),
            rpe_cap: raw.get("rpe_cap").and_then(|v| v.as_i64()).map(|v| v as i32),
            skip_reason: opt_str("skip_reason"),
        });
    }

    if parsed_ops.is_empty() {
        return (
            json!({ "error": "No valid operations parsed in propose_calendar_action." }),
            None,
        );
    }

    let current_plan = store.read_json::<PlanFile>("plan.json").ok().flatten();
    let operation_summaries: Vec<String> = parsed_ops
        .iter()
        .map(|op| op.display_summary(current_plan.as_ref()))
        .collect();
    let resolved_summary = if raw_summary.is_empty() {
        operation_summaries
            .first()
            .cloned()
            .unwrap_or_else(|| "Update training calendar".to_string())
    } else {
        raw_summary.to_string()
    };

    let proposal = CalendarActionProposal {
        id: uuid::Uuid::new_v4().to_string(),
        summary: resolved_summary,
        operation_summaries,
        base_plan_revision: current_plan.as_ref().map(|p| p.revision),
        operations: parsed_ops,
        status: "pending".to_string(),
        error_message: None,
    };

    let response = json!({
        "status": "proposed",
        "proposal_id": proposal.id,
        "operation_count": proposal.operations.len(),
    });
    (response, Some(proposal))
}

#[allow(clippy::too_many_arguments)]
fn execute_tool(
    name: &str,
    args: &Value,
    store: &SharedStore,
    db: Option<&Database>,
    activities: &[ActivityRecord],
    days: &[DayRecord],
    proposals: &mut Vec<CoachUpdateProposal>,
    calendar_proposals: &mut Vec<CalendarActionProposal>,
) -> Value {
    match name {
        "propose_coach_update" => {
            let target = args["target_file"].as_str().unwrap_or("COACH_PROFILE.md").to_string();
            let reason = args["reason"].as_str().unwrap_or("Coach update").to_string();
            let section = args["updated_section_markdown"].as_str().unwrap_or("").to_string();
            let expires = args["expires_on"].as_str().map(|s| s.to_string());
            let plan_json: Option<PlanFile> = args
                .get("plan_json")
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            let parsed_thresholds: Option<CoachProfileThresholds> = args
                .get("profile_thresholds")
                .and_then(|v| serde_json::from_value::<CoachProfileThresholds>(v.clone()).ok());
            let md_thresholds = parse_profile_thresholds_from_markdown(&section);
            let combined_thresholds = match parsed_thresholds {
                Some(t) => {
                    let m = t.merged(&md_thresholds);
                    if m.is_empty() { None } else { Some(m) }
                }
                None if !md_thresholds.is_empty() => Some(md_thresholds),
                None => None,
            };
            let id = uuid::Uuid::new_v4().to_string();
            proposals.push(CoachUpdateProposal {
                id: id.clone(),
                target_file: target.clone(),
                reason,
                updated_section_markdown: section.clone(),
                expires_on: expires,
                diff_preview: section,
                status: "pending_user_approval".to_string(),
                plan_json,
                profile_thresholds: combined_thresholds,
            });
            json!({ "status": "pending_user_approval", "proposal_id": id, "target_file": target })
        }
        "query_run_slice" => {
            let activity_id = args["activity_id"].as_i64().unwrap_or(0);
            let start_km = args["start_km"].as_f64().unwrap_or(0.0);
            let end_km = args["end_km"].as_f64().unwrap_or(1.0);
            if let Some(Some(track)) = db.and_then(|d| d.get_fit_track(activity_id).ok()) {
                slice_fit_track_by_km(&track, start_km, end_km)
            } else {
                json!({ "error": format!("No cached .fit track found for activity_id {activity_id}") })
            }
        }
        "get_activity_detail" => {
            let raw_id = args["activity_id"]
                .as_str()
                .map(|s| s.to_string())
                .or_else(|| args["activity_id"].as_i64().map(|id| id.to_string()))
                .unwrap_or_else(|| "latest".to_string());
            if let Some(act_ref) = resolve_activity_ref(&raw_id, activities) {
                let act = db
                    .and_then(|d| d.get_activity(act_ref.garmin_id).ok())
                    .flatten()
                    .unwrap_or_else(|| act_ref.clone());
                build_activity_detail_tool_payload(&act, store, db, activities)
            } else {
                json!({ "error": format!("Activity '{raw_id}' not found in synced store.") })
            }
        }
        "get_recent_activities" => {
            let limit = args["limit"].as_u64().unwrap_or(15).min(50) as usize;
            let slice: Vec<&ActivityRecord> = activities.iter().take(limit).collect();
            json!({ "count": slice.len(), "activities": slice })
        }
        "get_wellness_history" => {
            let count = args["days"].as_u64().unwrap_or(14).min(60) as usize;
            let config = store.load_athlete_config().ok().flatten().unwrap_or_default();
            let weights = db.and_then(|d| d.list_weight_entries(60).ok()).unwrap_or_default();
            build_wellness_history_tool_payload(&config, days, &weights, activities, count, Utc::now().timestamp())
        }
        "get_readiness_and_plan" => {
            let weights = db.and_then(|d| d.list_weight_entries(60).ok()).unwrap_or_default();
            build_readiness_and_plan_tool_payload(store, activities, days, &weights, Utc::now())
        }
        "get_training_load_and_records" | "get_training_summary" => {
            build_training_summary_tool_payload(store, db, activities, days, Utc::now())
        }
        "get_lifetime_and_yearly_history" => {
            let config = store.load_athlete_config().ok().flatten().unwrap_or_default();
            let summary = analyze_training_history(activities, &config, Utc::now());
            json!({
                "summary": summary,
                "compact_markdown": compact_history_markdown(&summary)
            })
        }
        "get_crosstraining_block_impact" => {
            let lookback_days = args["lookback_days"].as_i64().unwrap_or(730);
            let config = store.load_athlete_config().ok().flatten().unwrap_or_default();
            let impact = analyze_crosstraining_block_impact(
                activities,
                days,
                &config,
                Utc::now(),
                lookback_days,
            );
            serde_json::to_value(impact).unwrap_or_else(|_| json!({}))
        }
        "get_gear_forensics" => {
            let include_retired = args["include_retired"].as_bool().unwrap_or(false);
            let inv = store
                .read_json::<GearInventoryFile>("gear_inventory.json")
                .ok()
                .flatten();
            let fit_index = if let Some(d) = db {
                crate::gear::backfill_index_from_db_fit_tracks(store.root(), d)
            } else {
                crate::gear::load_gear_fit_index(store.root())
            };
            let gear_unavail = db
                .and_then(|d| d.get_setting("gear_sync_unavailable_reason").ok().flatten())
                .filter(|s| !s.trim().is_empty());
            let snapshot = crate::gear::compute_gear_forensics(
                inv.as_ref(),
                activities,
                &fit_index,
                gear_unavail,
                Utc::now(),
            );
            crate::gear::tool_payload_json(&snapshot, include_retired)
        }
        "fetch_1hz_window" => {
            let raw_id = args["activity_id"]
                .as_str()
                .map(|s| s.to_string())
                .or_else(|| args["activity_id"].as_i64().map(|id| id.to_string()))
                .unwrap_or_else(|| "latest".to_string());
            let start_sec = args["start_second"].as_f64().unwrap_or(0.0);
            let end_sec = args["end_second"].as_f64().unwrap_or(60.0);
            let step_sec = args["step_seconds"].as_i64().unwrap_or(1).max(1) as usize;

            if let Some(act) = resolve_activity_ref(&raw_id, activities) {
                if let Some(Some(track)) = db.and_then(|d| d.get_fit_track(act.garmin_id).ok()) {
                    fetch_1hz_window_from_track(&track, start_sec, end_sec, step_sec)
                } else {
                    json!({ "error": format!("No cached 1Hz .fit track found for activity_id {}", act.garmin_id) })
                }
            } else {
                json!({ "error": format!("Activity '{raw_id}' not found.") })
            }
        }
        "append_training_ledger" => {
            let entry = args["entry_markdown"].as_str().unwrap_or("");
            match append_training_ledger_entry(store, entry) {
                Ok(lines) => json!({ "status": "appended", "file": "ASPI_Training_Log.txt", "total_lines": lines }),
                Err(e) => json!({ "error": e }),
            }
        }
        "update_post_run_context" => {
            let raw_id = args["activity_id"]
                .as_str()
                .map(|s| s.to_string())
                .or_else(|| args["activity_id"].as_i64().map(|id| id.to_string()))
                .unwrap_or_else(|| "latest".to_string());
            let fluid_ml = args.get("fluid_consumed_ml").and_then(|v| v.as_f64());
            let tempe_used = args.get("tempe_sensor_used").and_then(|v| v.as_bool());
            let rpe = args.get("rpe").and_then(|v| v.as_i64()).map(|v| v.clamp(1, 10) as i32);
            let session_feel = args
                .get("session_feel")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let technique_notes = args
                .get("technique_notes")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let (Some(database), Some(act)) = (db, resolve_activity_ref(&raw_id, activities)) {
                match apply_post_run_context_tool_update_full(
                    database,
                    act,
                    fluid_ml,
                    tempe_used,
                    rpe,
                    session_feel,
                    technique_notes,
                ) {
                    Ok(v) => v,
                    Err(e) => json!({ "error": e }),
                }
            } else {
                json!({ "error": format!("Could not update post_run_context for activity '{raw_id}'.") })
            }
        }
        "propose_calendar_action" => {
            let (resp, maybe_prop) = propose_calendar_action_from_args(args, store);
            if let Some(prop) = maybe_prop {
                calendar_proposals.push(prop);
            }
            resp
        }
        _ => json!({ "status": "ok", "note": "Local summary returned", "count": activities.len() }),
    }
}

fn resolve_activity_ref<'a>(raw_id: &str, activities: &'a [ActivityRecord]) -> Option<&'a ActivityRecord> {
    let trimmed = raw_id.trim().to_lowercase();
    match trimmed.as_str() {
        "" | "latest" => activities.first(),
        "latest_run" => activities
            .iter()
            .find(|a| a.type_key.to_lowercase().contains("run"))
            .or_else(|| activities.first()),
        other => other
            .parse::<i64>()
            .ok()
            .and_then(|id| activities.iter().find(|a| a.garmin_id == id)),
    }
}

pub fn apply_post_run_context_tool_update(
    db: &Database,
    activity: &ActivityRecord,
    fluid_consumed_ml: Option<f64>,
    tempe_sensor_used: Option<bool>,
) -> Result<Value, String> {
    apply_post_run_context_tool_update_full(
        db,
        activity,
        fluid_consumed_ml,
        tempe_sensor_used,
        None,
        None,
        None,
    )
}

pub fn apply_post_run_context_tool_update_full(
    db: &Database,
    activity: &ActivityRecord,
    fluid_consumed_ml: Option<f64>,
    tempe_sensor_used: Option<bool>,
    rpe: Option<i32>,
    session_feel: Option<String>,
    technique_notes: Option<String>,
) -> Result<Value, String> {
    let latest_act = db
        .get_activity(activity.garmin_id)
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| activity.clone());
    let water_sport = is_water_sport(&latest_act.type_key);
    let mut ctx = latest_act.post_run_context.clone().unwrap_or_default();
    if let Some(r) = rpe {
        ctx.rpe = Some(r.clamp(1, 10));
    }
    if let Some(feel) = session_feel {
        ctx.session_feel = Some(feel);
    }
    if let Some(notes) = technique_notes {
        ctx.technique_notes = Some(notes);
    }
    if !water_sport {
        if let Some(fluid) = fluid_consumed_ml {
            ctx.fluid_consumed_ml = Some(fluid.max(0.0));
            ctx.fluid_intake_confirmed = true;
        }
        if let Some(tempe) = tempe_sensor_used {
            ctx.tempe_sensor_used = Some(tempe);
        }
    }
    let dur = if latest_act.moving_duration_sec > 0.0 {
        latest_act.moving_duration_sec
    } else {
        latest_act.duration_sec
    };
    let computed = if water_sport {
        ctx.without_sweat_metrics()
    } else {
        ctx.with_computed_sweat(dur)
    };
    db.save_post_run_context(latest_act.garmin_id, &computed)
        .map_err(|e| e.to_string())?;
    let track = db.get_fit_track(latest_act.garmin_id).ok().flatten();
    let eff_temp = if water_sport {
        None
    } else {
        Some(computed.effective_temp_source(
            track
                .as_ref()
                .map(|t| t.temp_source.as_str())
                .or(latest_act.fit_temp_source.as_deref()),
        ))
    };
    Ok(json!({
        "status": "updated",
        "activity_id": latest_act.garmin_id,
        "is_water_sport": water_sport,
        "rpe": computed.rpe,
        "session_feel": computed.session_feel,
        "technique_notes": computed.technique_notes,
        "fluid_consumed_ml": computed.fluid_consumed_ml,
        "fluid_intake_confirmed": computed.fluid_intake_confirmed,
        "sweat_status": computed.sweat_status,
        "provisional_sweat_rate_l_hr": computed.provisional_sweat_rate_l_hr,
        "final_sweat_rate_l_hr": computed.final_sweat_rate_l_hr,
        "tempe_sensor_used": computed.tempe_sensor_used,
        "temp_source": eff_temp,
    }))
}

fn parse_iso(raw: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S") {
        return Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc));
    }
    if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S") {
        return Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc));
    }
    None
}

fn format_duration(seconds: f64) -> String {
    let total = seconds.round().max(0.0) as i32;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn format_minutes(minutes: f64) -> String {
    let total = minutes.round().max(0.0) as i32;
    let h = total / 60;
    let m = total % 60;
    if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

pub const MIN_HISTORY_DAYS_FOR_AUDIT: i64 = 14;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct YearStat {
    pub year: i32,
    pub run_km: f64,
    pub hours: f64,
    pub run_count: usize,
    pub activity_count: usize,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LifetimeHistory {
    pub earliest_iso: Option<String>,
    pub total_activities: usize,
    pub total_run_km: f64,
    pub years: Vec<YearStat>,
    pub peak_7d_km: f64,
    pub peak_28d_km: f64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TrailingAudit {
    pub weeks_analyzed: usize,
    pub avg_weekly_km: f64,
    pub avg_weekly_runs: f64,
    pub long_run_km_low: Option<f64>,
    pub long_run_km_high: Option<f64>,
    pub run_sessions: usize,
    pub hybrid_sessions: usize,
    pub run_to_hybrid_ratio: Option<f64>,
    pub consistency_pct: f64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TrainingHistorySummary {
    pub generated_at: String,
    pub goal_type: GoalType,
    pub days_of_history: i64,
    pub has_enough_history_for_audit: bool,
    pub lifetime: LifetimeHistory,
    pub trailing: TrailingAudit,
}

fn is_run_type(type_key: &str) -> bool {
    type_key.to_lowercase().contains("run")
}

fn is_hybrid_type(type_key: &str) -> bool {
    let lower = type_key.to_lowercase();
    matches!(lower.as_str(), "strength_training" | "hiit" | "cardio" | "indoor_rowing")
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub fn analyze_training_history(
    activities: &[ActivityRecord],
    config: &AthleteConfig,
    now: DateTime<Utc>,
) -> TrainingHistorySummary {
    let mut past: Vec<(&ActivityRecord, DateTime<Utc>)> = activities
        .iter()
        .filter_map(|a| parse_iso(&a.start_iso).filter(|dt| *dt <= now).map(|dt| (a, dt)))
        .collect();
    past.sort_by_key(|(_, dt)| *dt);

    let earliest_dt = past.first().map(|(_, dt)| *dt);
    let days_of_history = earliest_dt.map_or(0, |e| (now - e).num_days().max(0));

    let runs: Vec<(&ActivityRecord, DateTime<Utc>)> = past
        .iter()
        .copied()
        .filter(|(a, _)| is_run_type(&a.type_key))
        .collect();

    let total_run_km = round1(runs.iter().map(|(a, _)| a.distance_km()).sum());

    let mut by_year: BTreeMap<i32, (f64, f64, usize, usize)> = BTreeMap::new();
    for (a, dt) in &past {
        let entry = by_year.entry(dt.year()).or_insert((0.0, 0.0, 0, 0));
        entry.1 += a.moving_duration_sec / 3600.0;
        entry.3 += 1;
        if is_run_type(&a.type_key) {
            entry.0 += a.distance_km();
            entry.2 += 1;
        }
    }
    let years: Vec<YearStat> = by_year
        .into_iter()
        .map(|(year, (run_km, hours, run_count, activity_count))| YearStat {
            year,
            run_km: round1(run_km),
            hours: round1(hours),
            run_count,
            activity_count,
        })
        .collect();

    // Rolling peak 7d & 28d across runs
    let mut peak_7d = 0.0_f64;
    let mut peak_28d = 0.0_f64;
    for (_, end_dt) in &runs {
        let w7_start = *end_dt - Duration::days(7);
        let w28_start = *end_dt - Duration::days(28);
        let s7: f64 = runs
            .iter()
            .filter(|(_, dt)| *dt >= w7_start && *dt <= *end_dt)
            .map(|(a, _)| a.distance_km())
            .sum();
        let s28: f64 = runs
            .iter()
            .filter(|(_, dt)| *dt >= w28_start && *dt <= *end_dt)
            .map(|(a, _)| a.distance_km())
            .sum();
        peak_7d = peak_7d.max(s7);
        peak_28d = peak_28d.max(s28);
    }

    // Trailing 365 days
    let cutoff_365 = now - Duration::days(365);
    let trailing_acts: Vec<(&ActivityRecord, DateTime<Utc>)> = past
        .iter()
        .copied()
        .filter(|(_, dt)| *dt >= cutoff_365)
        .collect();
    let trailing_runs: Vec<(&ActivityRecord, DateTime<Utc>)> = trailing_acts
        .iter()
        .copied()
        .filter(|(a, _)| is_run_type(&a.type_key))
        .collect();
    let run_sessions = trailing_runs.len();
    let hybrid_sessions = trailing_acts
        .iter()
        .filter(|(a, _)| is_hybrid_type(&a.type_key))
        .count();

    let weeks_analyzed = if days_of_history > 0 {
        ((days_of_history.min(365) as f64) / 7.0).ceil().max(1.0) as usize
    } else {
        0
    };
    let trailing_km: f64 = trailing_runs.iter().map(|(a, _)| a.distance_km()).sum();
    let avg_weekly_km = if weeks_analyzed > 0 {
        round1(trailing_km / weeks_analyzed as f64)
    } else {
        0.0
    };
    let avg_weekly_runs = if weeks_analyzed > 0 {
        round1(run_sessions as f64 / weeks_analyzed as f64)
    } else {
        0.0
    };

    let mut week_buckets: BTreeMap<(i32, u32), f64> = BTreeMap::new();
    for (a, dt) in &trailing_runs {
        let iso = dt.iso_week();
        *week_buckets.entry((iso.year(), iso.week())).or_insert(0.0) += a.distance_km();
    }
    let active_weeks = week_buckets.values().filter(|&&km| km > 0.0).count();
    let consistency_pct = if weeks_analyzed > 0 {
        round1((active_weeks as f64 / weeks_analyzed as f64) * 100.0).min(100.0)
    } else {
        0.0
    };

    let mut run_dists: Vec<f64> = trailing_runs.iter().map(|(a, _)| a.distance_km()).collect();
    run_dists.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let (long_run_km_low, long_run_km_high) = if run_dists.len() >= 4 {
        let top_start = (run_dists.len() * 3) / 4;
        let top = &run_dists[top_start..];
        (
            top.first().map(|v| round1(*v)),
            top.last().map(|v| round1(*v)),
        )
    } else {
        (None, None)
    };

    let run_to_hybrid_ratio = if hybrid_sessions > 0 {
        Some(round1(run_sessions as f64 / hybrid_sessions as f64))
    } else {
        None
    };

    TrainingHistorySummary {
        generated_at: now.to_rfc3339(),
        goal_type: config.objective.goal_type,
        days_of_history,
        has_enough_history_for_audit: days_of_history >= MIN_HISTORY_DAYS_FOR_AUDIT,
        lifetime: LifetimeHistory {
            earliest_iso: earliest_dt.map(|d| d.to_rfc3339()),
            total_activities: past.len(),
            total_run_km,
            years,
            peak_7d_km: round1(peak_7d),
            peak_28d_km: round1(peak_28d),
        },
        trailing: TrailingAudit {
            weeks_analyzed,
            avg_weekly_km,
            avg_weekly_runs,
            long_run_km_low,
            long_run_km_high,
            run_sessions,
            hybrid_sessions,
            run_to_hybrid_ratio,
            consistency_pct,
        },
    }
}

pub fn compact_history_markdown(summary: &TrainingHistorySummary) -> String {
    let mut lines = vec![
        "### Tier 1: Lifetime Training Overview".to_string(),
        format!(
            "- **Totals**: {} activities, {:.1} km running across {} year(s)",
            summary.lifetime.total_activities,
            summary.lifetime.total_run_km,
            summary.lifetime.years.len()
        ),
        format!(
            "- **Peak Volume**: {:.1} km (7d) · {:.1} km (28d)",
            summary.lifetime.peak_7d_km, summary.lifetime.peak_28d_km
        ),
    ];
    for y in &summary.lifetime.years {
        lines.push(format!(
            "  - {}: {:.1} km ({} runs, {} total activities, {:.1}h)",
            y.year, y.run_km, y.run_count, y.activity_count, y.hours
        ));
    }
    lines.push(format!(
        "### Tier 2: Trailing 365-Day Block Audit ({} weeks)",
        summary.trailing.weeks_analyzed
    ));
    lines.push(format!(
        "- **Weekly Baseline**: {:.1} km/wk · {:.1} runs/wk · Consistency {:.1}%",
        summary.trailing.avg_weekly_km,
        summary.trailing.avg_weekly_runs,
        summary.trailing.consistency_pct
    ));
    if summary.trailing.hybrid_sessions > 0 {
        lines.push(format!(
            "- **Hybrid Mix**: {} runs, {} strength/erg sessions",
            summary.trailing.run_sessions, summary.trailing.hybrid_sessions
        ));
    }
    lines.join("\n")
}

pub fn starter_coach_profile_markdown(config: &AthleteConfig, summary: &TrainingHistorySummary) -> String {
    let today = Local::now().format("%Y-%m-%d").to_string();
    let name = config.specs.display_name.trim();
    let display_name = if name.is_empty() { "Athlete" } else { name };
    let vt1_line = config
        .specs
        .vt1_ceiling_bpm
        .map_or("- `TODO: add VT1 aerobic ceiling`".to_string(), |v| {
            format!("- **VT1 aerobic ceiling**: {v} bpm")
        });
    let rest_line = config
        .medical
        .min_rest_hours_between_runs
        .map_or("- **Min spacing**: 36 hours".to_string(), |v| {
            format!("- **Min spacing**: {v} hours between high-strain sessions")
        });
    let target_line = config
        .objective
        .target_time_description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|t| format!("\n- **Goal Time**: {t}"))
        .unwrap_or_default();

    format!(
        "# COACH PROFILE\n\n## Athlete Identity\n- **Athlete**: {display_name}\n- **Units**: Metric (km, min/km, bpm, kg)\n- **Objective**: {}{target_line}\n\n## Lab Data & Heart Rate Zones\n{vt1_line}\n\n## Medical & Biomechanical Guardrails\n{rest_line}\n\n## AVAILABILITY & CONTEXT\n| key | value | valid_from | valid_until | source | last_confirmed |\n| --- | --- | --- | --- | --- | --- |\n| training_days | {} days/week | {today} | open | athlete_config | {today} |\n\n## Change History\n- `{today}`: Seeded starter COACH_PROFILE.md from AthleteConfig and {} days of history.\n",
        config.objective.goal_type.display_name(),
        config.availability.available_days.len(),
        summary.days_of_history
    )
}

pub fn starter_training_plan_markdown(config: &AthleteConfig, summary: &TrainingHistorySummary) -> String {
    let today = Local::now().format("%Y-%m-%d").to_string();
    let goal_type = config.objective.goal_type;
    let baseline = if summary.has_enough_history_for_audit {
        format!(
            "- **Recent baseline (trailing 365 days)**: {:.1} km/week and {:.1} runs/week",
            summary.trailing.avg_weekly_km, summary.trailing.avg_weekly_runs
        )
    } else {
        "- **Recent baseline**: fewer than 14 days of synced history; start conservatively and re-baseline after two weeks.".to_string()
    };

    let block_rhythm = if goal_type == GoalType::CouchTo5k {
        "- **Block Rhythm**: 8-9 week Couch to 5K (C25K) run-walk progression targeting a continuous 5.0 km / 30 min run (3 sessions per week with 48h rest spacing)."
    } else if goal_type.is_reentry_or_starter() {
        "- **Block Rhythm**: Conservative aerobic re-entry wave using short run-walk intervals (48h rest spacing between runs; zero quality speedwork until durable)."
    } else {
        "- **Block Rhythm**: 3 build weeks followed by 1 deload week."
    };

    let trimmed_name = config.objective.race_name.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let valid_dist = config.objective.race_distance_km.filter(|&d| d > 0.0);
    let trimmed_date = config.objective.race_date.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let trimmed_goal = config
        .objective
        .target_time_description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let targets_section = if trimmed_name.is_some() || valid_dist.is_some() || trimmed_date.is_some() {
        let mut line = format!("- **Target Event**: {}", trimmed_name.unwrap_or(goal_type.display_name()));
        if let Some(d) = valid_dist {
            line.push_str(&format!(" ({d:.1} km)"));
        }
        if let Some(date) = trimmed_date {
            line.push_str(&format!(" on {date}"));
        }
        if let Some(t) = trimmed_goal {
            line.push_str(&format!("\n- **Goal Time**: {t}"));
        } else {
            line.push_str(" (finish goal — no target time set)");
        }
        line
    } else if let Some(t) = trimmed_goal {
        format!("- **Target Event**: Open / Base progression\n- **Goal Time**: {t}")
    } else {
        "- **Target Event**: Open / Base progression".to_string()
    };

    format!(
        "# TRAINING PLAN\n\n## Current Phase & Baseline\n- **Objective**: {}\n{baseline}\n\n## Mesocycle & Block Structure\n{block_rhythm}\n\n## Race Calendar & Targets\n{targets_section}\n\n## Change History\n- `{today}`: Seeded starter TRAINING_PLAN.md from synced history.\n",
        goal_type.display_name()
    )
}

pub fn starter_plan_file(config: &AthleteConfig, summary: &TrainingHistorySummary) -> PlanFile {
    let today = Local::now().date_naive();
    let from = today.format("%Y-%m-%d").to_string();
    let to = (today + Duration::days(6)).format("%Y-%m-%d").to_string();
    let goal_type = config.objective.goal_type;

    let base_weekly = if goal_type == GoalType::CouchTo5k {
        12.0
    } else if goal_type.is_reentry_or_starter() {
        if summary.trailing.avg_weekly_km > 4.0 {
            (summary.trailing.avg_weekly_km * 0.6).clamp(8.0, 18.0).round()
        } else {
            12.0
        }
    } else if summary.trailing.avg_weekly_km > 5.0 {
        summary.trailing.avg_weekly_km.round()
    } else {
        15.0
    };

    let max_single_km = if goal_type == GoalType::CouchTo5k {
        5.0
    } else {
        let min_cap = if goal_type.is_reentry_or_starter() { 3.5 } else { 5.0 };
        (base_weekly * 0.35).clamp(min_cap, 21.0)
    };

    let phase = if goal_type == GoalType::CouchTo5k {
        "couch_to_5k"
    } else if goal_type.is_reentry_or_starter() {
        "aerobic_reentry"
    } else {
        "base"
    };

    let min_hours = config
        .medical
        .min_rest_hours_between_runs
        .unwrap_or(if goal_type.is_reentry_or_starter() { 48 } else { 36 })
        .max(12) as f64;
    let hr_cap = config
        .medical
        .easy_hr_ceiling_bpm
        .or(config.specs.vt1_ceiling_bpm)
        .unwrap_or(145);

    let avail_days: Vec<i32> = if config.availability.available_days.is_empty() {
        vec![2, 4, 7]
    } else {
        config.availability.available_days.clone()
    };
    let long_day = config.availability.preferred_long_run_day.unwrap_or(7);
    let min_day_gap = ((min_hours / 24.0).ceil() as i64).max(1);
    let mut sessions = Vec::new();
    let mut last_offset: Option<i64> = None;

    for offset in 0..7i64 {
        let day = today + Duration::days(offset);
        let iso = day.weekday().number_from_monday() as i32;
        if !avail_days.contains(&iso) {
            continue;
        }
        if let Some(prev) = last_offset {
            if offset - prev < min_day_gap {
                continue;
            }
        }
        let is_long = iso == long_day;
        let typology = if goal_type.is_reentry_or_starter() {
            RunTypology::RunWalkReentry
        } else if is_long {
            RunTypology::LongRun
        } else {
            RunTypology::EasyAerobic
        };
        let dist = if goal_type == GoalType::CouchTo5k {
            ((base_weekly / 3.5).max(2.5).min(max_single_km) * 10.0).round() / 10.0
        } else if is_long {
            (max_single_km * 10.0).round() / 10.0
        } else {
            ((base_weekly / 3.5).max(3.0) * 10.0).round() / 10.0
        };
        let dur_min = ((dist * 7.5) * 10.0).round() / 10.0;
        let date_str = day.format("%Y-%m-%d").to_string();
        sessions.push(PlanSession {
            id: format!("s-{date_str}"),
            date: date_str,
            session_type: typology,
            target: PlanTargetRange {
                duration_min: vec![(dur_min - 5.0).max(20.0), dur_min + 5.0],
                distance_km: vec![(dist - 0.5).max(2.0), dist + 0.5],
            },
            hr_cap_bpm: hr_cap,
            shoe_constraints: Vec::new(),
            alternatives: vec!["30 min easy walk or mobility".to_string()],
            modality: None,
            purpose: None,
            rpe_cap: None,
            title: None,
            notes: None,
        });
        last_offset = Some(offset);
        if sessions.len() >= 3 {
            break;
        }
    }

    PlanFile {
        version: 1,
        revision: 1,
        updated_at: Utc::now().to_rfc3339(),
        updated_by: "splits_coach".to_string(),
        covers: PlanDateRange { from, to },
        status: PlanStatus::Valid,
        envelope: PlanEnvelope {
            max_weekly_km: base_weekly,
            max_single_run_km: max_single_km,
            mesocycle_phase: phase.to_string(),
            min_hours_between_runs: min_hours,
            walk_hr_cap_bpm: Some((hr_cap - 15).max(100)),
        },
        sessions,
    }
}

pub fn auto_calibrate_thresholds_from_history(
    config: &mut AthleteConfig,
    user_profile: &mut UserProfile,
    activities: &[ActivityRecord],
    _days: &[DayRecord],
    _now: DateTime<Utc>,
) -> bool {
    let mut changed = false;

    // Keep specs.resting_hr_baseline as None so the trailing 30-day median tracks automatically
    // unless the athlete explicitly opts into a manual override.

    if config.specs.max_hr.is_none() {
        if let Some(observed_max) = activities
            .iter()
            .filter_map(|a| a.max_hr)
            .filter(|&h| (130.0..=230.0).contains(&h))
            .fold(None::<f64>, |acc, h| Some(acc.map_or(h, |m| m.max(h))))
        {
            config.specs.max_hr = Some(observed_max.round() as i32);
            changed = true;
        }
    }

    if let Some(max_hr) = config.specs.max_hr.filter(|&m| m > 100) {
        if user_profile.runner_config.lthr_bpm.is_none() {
            user_profile.runner_config.lthr_bpm = Some((max_hr as f64 * 0.89).round() as i32);
            changed = true;
        }
        if config.specs.vt1_ceiling_bpm.is_none() {
            config.specs.vt1_ceiling_bpm = Some((max_hr as f64 * 0.78).round() as i32);
            changed = true;
        }
    }

    changed
}

/// Stage 3.3 Cross-Training Block Impact Analysis (`CONTRACT.md §5.2`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CrossTrainingBlockEntry {
    pub block_start: String,
    pub block_end: String,
    pub block_type: String,
    pub run_sessions: usize,
    pub run_km: f64,
    pub aerobic_xt_sessions: usize,
    pub aerobic_xt_minutes: f64,
    pub strength_sessions: usize,
    pub strength_minutes: f64,
    pub flat_road_run_count: usize,
    pub excluded_trail_hilly_runs: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_aerobic_efficiency: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aerobic_efficiency_trend_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_rhr_delta_bpm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hrv_balanced_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_sleep_score: Option<f64>,
    pub followed_by_layoff: bool,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CrossTrainingTypeAggregate {
    pub block_count: usize,
    pub avg_run_km: f64,
    pub avg_aerobic_xt_minutes: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_efficiency_trend_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_rhr_delta_bpm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_hrv_balanced_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_sleep_score: Option<f64>,
    pub layoff_rate_pct: f64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PostLayoffReturnTransfer {
    pub total_layoffs: usize,
    pub with_xt_count: usize,
    pub without_xt_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_ef_retention_with_xt_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_ef_retention_without_xt_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CrossTrainingBlockImpact {
    pub lookback_days: i64,
    pub blocks_analyzed: usize,
    pub blocks: Vec<CrossTrainingBlockEntry>,
    pub by_block_type: BTreeMap<String, CrossTrainingTypeAggregate>,
    pub post_layoff_return_transfer: PostLayoffReturnTransfer,
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn act_active_seconds(act: &ActivityRecord) -> f64 {
    if act.moving_duration_sec > 0.0 {
        act.moving_duration_sec
    } else {
        act.duration_sec
    }
}

fn is_aerobic_cross_training(act: &ActivityRecord) -> bool {
    if is_run_type(&act.type_key) {
        return false;
    }
    let lower = act.type_key.to_lowercase();
    const AEROBIC_KEYS: [&str; 10] = [
        "cycling",
        "bike",
        "biking",
        "swim",
        "elliptical",
        "rowing",
        "indoor_rowing",
        "cardio",
        "hiit",
        "ski",
    ];
    AEROBIC_KEYS.iter().any(|k| lower.contains(k))
}

fn is_strength_session(act: &ActivityRecord) -> bool {
    let lower = act.type_key.to_lowercase();
    lower.contains("strength")
        || lower.contains("weight")
        || lower.contains("mobility")
        || lower.contains("yoga")
}

fn aerobic_efficiency(act: &ActivityRecord) -> Option<f64> {
    let km = act.distance_km();
    let moving = act_active_seconds(act);
    let hr = act.average_hr?;
    if km <= 0.2 || moving <= 60.0 || hr <= 40.0 {
        return None;
    }
    let speed_m_per_min = (km * 1000.0) / (moving / 60.0);
    Some(speed_m_per_min / hr)
}

fn has_run_layoff_after_block(
    runs: &[(&ActivityRecord, DateTime<Utc>)],
    block_start: DateTime<Utc>,
    block_end: DateTime<Utc>,
    now: DateTime<Utc>,
) -> bool {
    let post_search_limit = block_end + Duration::days(21);
    for pair in runs.windows(2) {
        let prev = pair[0].1;
        let next = pair[1].1;
        let gap_days = (next - prev).num_seconds() as f64 / 86_400.0;
        if gap_days >= 14.0 && prev >= block_start && prev <= post_search_limit && next > block_end {
            return true;
        }
    }
    if let Some((_, last_dt)) = runs
        .iter()
        .rev()
        .find(|(_, dt)| *dt >= block_start && *dt <= post_search_limit)
    {
        let trailing_gap = (now - *last_dt).num_seconds() as f64 / 86_400.0;
        let has_later_run = runs.iter().any(|(_, dt)| *dt > *last_dt);
        if !has_later_run && trailing_gap >= 14.0 {
            return true;
        }
    }
    false
}

fn compute_post_layoff_return_transfer(
    runs: &[(&ActivityRecord, DateTime<Utc>)],
    all_activities: &[(&ActivityRecord, DateTime<Utc>)],
    window_start: DateTime<Utc>,
) -> PostLayoffReturnTransfer {
    let mut with_xt_retentions = Vec::new();
    let mut without_xt_retentions = Vec::new();
    let mut total_layoffs = 0usize;
    let mut with_xt_count = 0usize;

    for pair in runs.windows(2) {
        let gap_start = pair[0].1;
        let gap_end = pair[1].1;
        if gap_start < window_start {
            continue;
        }
        let gap_days = (gap_end - gap_start).num_seconds() as f64 / 86_400.0;
        if gap_days < 14.0 {
            continue;
        }

        total_layoffs += 1;
        let has_xt = all_activities.iter().any(|(act, dt)| {
            *dt > gap_start && *dt < gap_end && is_aerobic_cross_training(act)
        });
        if has_xt {
            with_xt_count += 1;
        }

        let pre_efs: Vec<f64> = runs
            .iter()
            .filter(|(act, dt)| {
                !is_trail_or_hilly(&act.type_key, act.elevation_gain_m, act.distance_km())
                    && *dt >= gap_start - Duration::days(28)
                    && *dt <= gap_start
            })
            .filter_map(|(act, _)| aerobic_efficiency(act))
            .collect();
        let post_efs: Vec<f64> = runs
            .iter()
            .filter(|(act, dt)| {
                !is_trail_or_hilly(&act.type_key, act.elevation_gain_m, act.distance_km())
                    && *dt >= gap_end
                    && *dt <= gap_end + Duration::days(28)
            })
            .filter_map(|(act, _)| aerobic_efficiency(act))
            .collect();

        if !pre_efs.is_empty() && !post_efs.is_empty() {
            let pre_avg = pre_efs.iter().sum::<f64>() / pre_efs.len() as f64;
            let post_avg = post_efs.iter().sum::<f64>() / post_efs.len() as f64;
            if pre_avg > 0.0 {
                let retention_pct = round1((post_avg / pre_avg) * 100.0);
                if has_xt {
                    with_xt_retentions.push(retention_pct);
                } else {
                    without_xt_retentions.push(retention_pct);
                }
            }
        }
    }

    PostLayoffReturnTransfer {
        total_layoffs,
        with_xt_count,
        without_xt_count: total_layoffs.saturating_sub(with_xt_count),
        avg_ef_retention_with_xt_pct: mean_f64(&with_xt_retentions).map(round1),
        avg_ef_retention_without_xt_pct: mean_f64(&without_xt_retentions).map(round1),
    }
}

pub fn analyze_crosstraining_block_impact(
    activities: &[ActivityRecord],
    days: &[DayRecord],
    config: &AthleteConfig,
    now: DateTime<Utc>,
    lookback_days: i64,
) -> CrossTrainingBlockImpact {
    let clamped_lookback = lookback_days.clamp(28, 3650);
    let window_start = now - Duration::days(clamped_lookback);

    let mut sorted_activities: Vec<(&ActivityRecord, DateTime<Utc>)> = activities
        .iter()
        .filter_map(|a| {
            parse_iso(&a.start_iso)
                .filter(|dt| *dt >= window_start && *dt <= now)
                .map(|dt| (a, dt))
        })
        .collect();
    sorted_activities.sort_by_key(|(_, dt)| *dt);

    let mut all_sorted_runs: Vec<(&ActivityRecord, DateTime<Utc>)> = activities
        .iter()
        .filter(|a| is_run_type(&a.type_key))
        .filter_map(|a| parse_iso(&a.start_iso).filter(|dt| *dt <= now).map(|dt| (a, dt)))
        .collect();
    all_sorted_runs.sort_by_key(|(_, dt)| *dt);

    let rhr_samples: Vec<(DateTime<Utc>, Option<i32>)> = days
        .iter()
        .filter_map(|d| {
            NaiveDate::parse_from_str(&d.date, "%Y-%m-%d")
                .ok()
                .and_then(|nd| nd.and_hms_opt(12, 0, 0))
                .map(|ndt| (DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc), d.resting_hr))
        })
        .collect();
    let baseline_rhr = config
        .effective_resting_hr_baseline(&rhr_samples, now)
        .or_else(|| {
            let mut valid: Vec<i32> = days.iter().filter_map(|d| d.resting_hr).filter(|&v| v > 0).collect();
            if valid.is_empty() {
                None
            } else {
                valid.sort_unstable();
                Some(valid[valid.len() / 2])
            }
        });

    let block_duration = Duration::days(28);
    let earliest = sorted_activities
        .first()
        .map(|(_, dt)| *dt)
        .unwrap_or(window_start);
    let mut cursor = earliest
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .map(|ndt| DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc))
        .unwrap_or(earliest);
    let mut blocks = Vec::new();

    while cursor < now {
        let block_end = (cursor + block_duration).min(now);
        let block_acts: Vec<(&ActivityRecord, DateTime<Utc>)> = sorted_activities
            .iter()
            .copied()
            .filter(|(_, dt)| *dt >= cursor && *dt < block_end)
            .collect();

        if !block_acts.is_empty() {
            let runs: Vec<&ActivityRecord> = block_acts
                .iter()
                .filter(|(a, _)| is_run_type(&a.type_key))
                .map(|(a, _)| *a)
                .collect();
            let aerobic_xt: Vec<&ActivityRecord> = block_acts
                .iter()
                .filter(|(a, _)| is_aerobic_cross_training(a))
                .map(|(a, _)| *a)
                .collect();
            let strength_acts: Vec<&ActivityRecord> = block_acts
                .iter()
                .filter(|(a, _)| is_strength_session(a))
                .map(|(a, _)| *a)
                .collect();

            let run_km = round1(runs.iter().map(|a| a.distance_km()).sum());
            let aerobic_xt_minutes = round1(
                aerobic_xt
                    .iter()
                    .map(|a| act_active_seconds(a) / 60.0)
                    .sum(),
            );
            let strength_minutes = round1(
                strength_acts
                    .iter()
                    .map(|a| act_active_seconds(a) / 60.0)
                    .sum(),
            );

            let block_type = if runs.len() <= 2 && (aerobic_xt.len() + strength_acts.len()) >= 3 {
                "xt_dominant_rehab"
            } else if !aerobic_xt.is_empty() {
                "run_plus_aerobic_xt"
            } else if !strength_acts.is_empty() {
                "run_plus_strength"
            } else {
                "run_only"
            };

            let trail_hilly_count = runs
                .iter()
                .filter(|a| is_trail_or_hilly(&a.type_key, a.elevation_gain_m, a.distance_km()))
                .count();
            let flat_runs: Vec<&ActivityRecord> = runs
                .iter()
                .copied()
                .filter(|a| !is_trail_or_hilly(&a.type_key, a.elevation_gain_m, a.distance_km()))
                .collect();
            let ef_values: Vec<f64> = flat_runs.iter().filter_map(|a| aerobic_efficiency(a)).collect();
            let avg_aerobic_efficiency = mean_f64(&ef_values).map(round3);
            let aerobic_efficiency_trend_pct = if ef_values.len() >= 2 {
                let mid = ef_values.len() / 2;
                let first_avg = ef_values[..mid].iter().sum::<f64>() / mid as f64;
                let second_slice = &ef_values[mid..];
                let second_avg = second_slice.iter().sum::<f64>() / second_slice.len() as f64;
                if first_avg > 0.0 {
                    Some(round1(((second_avg - first_avg) / first_avg) * 100.0))
                } else {
                    None
                }
            } else {
                None
            };

            let start_str = cursor.format("%Y-%m-%d").to_string();
            let end_str = block_end.format("%Y-%m-%d").to_string();
            let block_days: Vec<&DayRecord> = days
                .iter()
                .filter(|d| d.date >= start_str && d.date <= end_str)
                .collect();

            let avg_rhr_delta_bpm = baseline_rhr.and_then(|base| {
                let deltas: Vec<f64> = block_days
                    .iter()
                    .filter_map(|d| d.resting_hr)
                    .filter(|&r| r > 0)
                    .map(|r| (r - base) as f64)
                    .collect();
                mean_f64(&deltas).map(round1)
            });

            let hrv_days: Vec<&str> = block_days
                .iter()
                .filter_map(|d| d.hrv_status.as_deref())
                .collect();
            let hrv_balanced_pct = if hrv_days.is_empty() {
                None
            } else {
                let balanced = hrv_days
                    .iter()
                    .filter(|s| s.eq_ignore_ascii_case("BALANCED"))
                    .count();
                Some(round1((balanced as f64 / hrv_days.len() as f64) * 100.0))
            };

            let sleep_scores: Vec<f64> = block_days
                .iter()
                .filter_map(|d| d.sleep_score)
                .map(|s| s as f64)
                .collect();
            let avg_sleep_score = mean_f64(&sleep_scores).map(round1);

            let followed_by_layoff = has_run_layoff_after_block(&all_sorted_runs, cursor, block_end, now);

            blocks.push(CrossTrainingBlockEntry {
                block_start: start_str,
                block_end: end_str,
                block_type: block_type.to_string(),
                run_sessions: runs.len(),
                run_km,
                aerobic_xt_sessions: aerobic_xt.len(),
                aerobic_xt_minutes,
                strength_sessions: strength_acts.len(),
                strength_minutes,
                flat_road_run_count: flat_runs.len(),
                excluded_trail_hilly_runs: trail_hilly_count,
                avg_aerobic_efficiency,
                aerobic_efficiency_trend_pct,
                avg_rhr_delta_bpm,
                hrv_balanced_pct,
                avg_sleep_score,
                followed_by_layoff,
            });
        }

        cursor += block_duration;
    }

    let mut grouped: BTreeMap<String, Vec<&CrossTrainingBlockEntry>> = BTreeMap::new();
    for b in &blocks {
        grouped.entry(b.block_type.clone()).or_default().push(b);
    }

    let mut by_block_type = BTreeMap::new();
    for (block_type, items) in grouped {
        let count = items.len();
        let avg_run_km = round1(items.iter().map(|b| b.run_km).sum::<f64>() / count as f64);
        let avg_aerobic_xt_minutes =
            round1(items.iter().map(|b| b.aerobic_xt_minutes).sum::<f64>() / count as f64);
        let trends: Vec<f64> = items
            .iter()
            .filter_map(|b| b.aerobic_efficiency_trend_pct)
            .collect();
        let rhrs: Vec<f64> = items.iter().filter_map(|b| b.avg_rhr_delta_bpm).collect();
        let hrvs: Vec<f64> = items.iter().filter_map(|b| b.hrv_balanced_pct).collect();
        let sleeps: Vec<f64> = items.iter().filter_map(|b| b.avg_sleep_score).collect();
        let layoff_count = items.iter().filter(|b| b.followed_by_layoff).count();
        let layoff_rate_pct = round1((layoff_count as f64 / count as f64) * 100.0);

        by_block_type.insert(
            block_type,
            CrossTrainingTypeAggregate {
                block_count: count,
                avg_run_km,
                avg_aerobic_xt_minutes,
                avg_efficiency_trend_pct: mean_f64(&trends).map(round1),
                avg_rhr_delta_bpm: mean_f64(&rhrs).map(round1),
                avg_hrv_balanced_pct: mean_f64(&hrvs).map(round1),
                avg_sleep_score: mean_f64(&sleeps).map(round1),
                layoff_rate_pct,
            },
        );
    }

    let post_layoff_return_transfer =
        compute_post_layoff_return_transfer(&all_sorted_runs, &sorted_activities, window_start);

    CrossTrainingBlockImpact {
        lookback_days: clamped_lookback,
        blocks_analyzed: blocks.len(),
        blocks,
        by_block_type,
        post_layoff_return_transfer,
    }
}

pub fn first_use_setup_instructions(summary: &TrainingHistorySummary) -> String {
    if summary.has_enough_history_for_audit {
        format!(
            "FIRST-USE COACH SETUP: COACH_PROFILE.md and/or TRAINING_PLAN.md do not exist yet. Call `get_lifetime_and_yearly_history`, review the athlete's {} days of synced history, and propose grounded starter `COACH_PROFILE.md` and `TRAINING_PLAN.md` documents via `propose_coach_update` using the standard `##` headings.",
            summary.days_of_history
        )
    } else {
        "FIRST-USE COACH SETUP: COACH_PROFILE.md and/or TRAINING_PLAN.md do not exist yet and fewer than 14 days of history are synced. Propose conservative starter `COACH_PROFILE.md` and `TRAINING_PLAN.md` documents via `propose_coach_update` seeded from ATHLETE CONFIG.".to_string()
    }
}

pub fn format_user_profile_context(profile: &UserProfile) -> String {
    let mut lines = vec![format!("- Athlete Discipline: {}", profile.athlete_type.as_str())];

    if matches!(profile.athlete_type, AthleteType::Runner | AthleteType::HybridBoth) {
        let r = &profile.runner_config;
        let mut r_parts = Vec::new();
        if let Some(ref dist) = r.primary_distance {
            r_parts.push(format!("Primary distance: {dist}"));
        }
        r_parts.push(format!("HR-first governor: {}", r.hr_first_governor));
        if let Some(pf) = r.pace_floor_sec_per_km {
            r_parts.push(format!("Pace floor: {}/km", AthleteConfig::format_pace(pf)));
        }
        if let Some(vt1) = r.vt1_bpm {
            let pace_txt = r
                .vt1_pace_sec_per_km
                .map(|p| format!(" ({}/km)", AthleteConfig::format_pace(p)))
                .unwrap_or_default();
            r_parts.push(format!("VT1: {vt1} bpm{pace_txt}"));
        }
        if let Some(vt2) = r.vt2_bpm {
            let pace_txt = r
                .vt2_pace_sec_per_km
                .map(|p| format!(" ({}/km)", AthleteConfig::format_pace(p)))
                .unwrap_or_default();
            r_parts.push(format!("VT2: {vt2} bpm{pace_txt}"));
        }
        if let Some([lo, hi]) = r.z2_range_bpm {
            r_parts.push(format!("Z2: {lo}-{hi} bpm"));
        }
        if let Some([lo, hi]) = r.z3_range_bpm {
            r_parts.push(format!("Z3: {lo}-{hi} bpm"));
        }
        if let Some(lthr) = r.lthr_bpm {
            r_parts.push(format!("LTHR: {lthr} bpm"));
        }
        if let Some(mhr) = r.max_hr_bpm {
            r_parts.push(format!("Max HR: {mhr} bpm"));
        }
        if let Some(rhr) = r.resting_hr_bpm {
            r_parts.push(format!("Resting HR: {rhr} bpm"));
        }
        lines.push(format!("- Runner Config: {}", r_parts.join(" · ")));
    }

    if matches!(profile.athlete_type, AthleteType::Hyrox | AthleteType::HybridBoth) {
        let h = &profile.hyrox_config;
        let mut h_parts = Vec::new();
        if let Some(ref div) = h.division {
            h_parts.push(format!("Division: {div}"));
        }
        h_parts.push(format!("Weights: {}", h.official_weights_summary()));
        if let Some(ref mode) = h.watch_logging_mode {
            h_parts.push(format!("Watch logging: {mode}"));
        }
        if let Some(t) = h.target_total_time_sec {
            h_parts.push(format!("Target finish: {}", format_duration(t as f64)));
        }
        if let Some(fresh) = h.fresh_1km_pace_sec {
            h_parts.push(format!("Fresh 1km: {}/km", AthleteConfig::format_pace(fresh)));
        }
        if let Some(comp) = h.compromised_1km_target_sec {
            h_parts.push(format!("Compromised 1km target: {}/km", AthleteConfig::format_pace(comp)));
        }
        if !h.weak_stations.is_empty() {
            h_parts.push(format!("Weak stations: {}", h.weak_stations.join(", ")));
        }
        lines.push(format!("- HYROX Config: {}", h_parts.join(" · ")));
        lines.push("- HYROX Analysis Rule: Use `hyrox_dissection` (`clean_run_pace_sec_per_km`, `clean_aerobic_efficiency`, `compromised_pace_decay_sec`, `station_hr_recovery_sec`) from `get_activity_detail` so stationary station laps do not pollute running pace or aerobic efficiency.".to_string());
    }

    lines.join("\n")
}

fn extract_first_bpm_in_line(line: &str) -> Option<i32> {
    let lower = line.to_lowercase();
    for (idx, _) in lower.match_indices("bpm") {
        let prefix = lower[..idx].trim_end();
        let digits: String = prefix
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        if let Ok(v) = digits.parse::<i32>() {
            if (30..=230).contains(&v) {
                return Some(v);
            }
        }
    }
    if let Some(colon_idx) = line.find(':') {
        for tok in line[colon_idx + 1..].split(|c: char| !c.is_ascii_digit()) {
            if let Ok(v) = tok.parse::<i32>() {
                if (30..=230).contains(&v) {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn extract_pace_sec_in_line(line: &str) -> Option<i32> {
    for raw_tok in line.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | ';')) {
        let cleaned = raw_tok.trim_end_matches("/km").trim_end_matches("min");
        let parts: Vec<&str> = cleaned.split(':').collect();
        if parts.len() == 2 {
            if let (Ok(m), Ok(s)) = (parts[0].parse::<i32>(), parts[1].parse::<i32>()) {
                if (2..=20).contains(&m) && (0..60).contains(&s) && parts[1].len() == 2 {
                    return Some(m * 60 + s);
                }
            }
        }
    }
    None
}

fn extract_range_in_line(line: &str) -> Option<[i32; 2]> {
    let normalized = line.replace(['–', '—'], "-");
    for seg in normalized.split_whitespace() {
        if let Some((a, b)) = seg.split_once('-') {
            let a_digits: String = a.chars().filter(|c| c.is_ascii_digit()).collect();
            let b_digits: String = b.chars().filter(|c| c.is_ascii_digit()).collect();
            if let (Ok(lo), Ok(hi)) = (a_digits.parse::<i32>(), b_digits.parse::<i32>()) {
                if (60..=230).contains(&lo) && (lo..=230).contains(&hi) {
                    return Some([lo, hi]);
                }
            }
        }
    }
    None
}

fn extract_weight_kg_in_line(line: &str) -> Option<f64> {
    let lower = line.to_lowercase();
    for (idx, _) in lower.match_indices("kg") {
        let prefix = lower[..idx].trim_end();
        let num_str: String = prefix
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        if let Ok(w) = num_str.parse::<f64>() {
            if (30.0..=220.0).contains(&w) {
                return Some(w);
            }
        }
    }
    None
}

pub fn parse_profile_thresholds_from_markdown(markdown: &str) -> CoachProfileThresholds {
    let mut out = CoachProfileThresholds::default();
    for raw in markdown.lines() {
        let cleaned = raw.replace('*', "").trim().to_string();
        if cleaned.is_empty() {
            continue;
        }
        let lower = cleaned.to_lowercase();
        if lower.contains("vt1") {
            if out.vt1_bpm.is_none() {
                out.vt1_bpm = extract_first_bpm_in_line(&cleaned);
            }
            if out.vt1_pace_sec_per_km.is_none() {
                out.vt1_pace_sec_per_km = extract_pace_sec_in_line(&cleaned);
            }
        } else if lower.contains("vt2") {
            if out.vt2_bpm.is_none() {
                out.vt2_bpm = extract_first_bpm_in_line(&cleaned);
            }
            if out.vt2_pace_sec_per_km.is_none() {
                out.vt2_pace_sec_per_km = extract_pace_sec_in_line(&cleaned);
            }
        }
        if out.lthr_bpm.is_none() && (lower.contains("lthr") || lower.contains("lactate threshold")) {
            out.lthr_bpm = extract_first_bpm_in_line(&cleaned);
        }
        if out.max_hr_bpm.is_none() && (lower.contains("max hr") || lower.contains("maximum heart rate")) {
            out.max_hr_bpm = extract_first_bpm_in_line(&cleaned);
        }
        if out.resting_hr_bpm.is_none() && (lower.contains("resting hr") || lower.contains("resting heart rate")) {
            out.resting_hr_bpm = extract_first_bpm_in_line(&cleaned);
        }
        if out.z2_range_bpm.is_none() && (lower.contains("z2") || lower.contains("zone 2")) {
            out.z2_range_bpm = extract_range_in_line(&cleaned);
        }
        if out.z3_range_bpm.is_none() && (lower.contains("z3") || lower.contains("zone 3")) {
            out.z3_range_bpm = extract_range_in_line(&cleaned);
        }
        if out.weight_kg.is_none() && (lower.contains("weight") || lower.contains("mass")) {
            out.weight_kg = extract_weight_kg_in_line(&cleaned);
        }
        if out.hard_pace_floor_sec_per_km.is_none()
            && (lower.contains("pace floor") || lower.contains("minimum pace"))
        {
            out.hard_pace_floor_sec_per_km = extract_pace_sec_in_line(&cleaned);
        }
        if out.hr_first_governor.is_none() && lower.contains("hr-first") {
            if lower.contains("disabled") || lower.contains("false") || lower.contains("off") || lower.contains("no") {
                out.hr_first_governor = Some(false);
            } else if lower.contains("enabled") || lower.contains("true") || lower.contains("active") || lower.contains("on") {
                out.hr_first_governor = Some(true);
            }
        }
        if out.primary_distance.is_none()
            && (lower.contains("primary distance") || lower.contains("primary event"))
        {
            if let Some((_, rhs)) = cleaned.split_once(':') {
                let v = rhs.trim();
                if !v.is_empty() {
                    out.primary_distance = Some(v.to_string());
                }
            }
        }
    }
    out
}

pub fn hydrate_profile_from_proposal(
    proposal: &CoachUpdateProposal,
    profile: &mut UserProfile,
    config: &mut AthleteConfig,
) -> bool {
    hydrate_profile_from_proposal_with_weight_guard(proposal, profile, config, false)
}

pub fn hydrate_profile_from_proposal_with_weight_guard(
    proposal: &CoachUpdateProposal,
    profile: &mut UserProfile,
    config: &mut AthleteConfig,
    has_authoritative_garmin_weight: bool,
) -> bool {
    let md_fallback = parse_profile_thresholds_from_markdown(&proposal.updated_section_markdown);
    let merged = match proposal.profile_thresholds.as_ref() {
        Some(t) => t.merged(&md_fallback),
        None => md_fallback,
    };
    if merged.is_empty() {
        return false;
    }

    if let Some(v) = merged.vt1_bpm.filter(|&v| v > 0) {
        profile.runner_config.vt1_bpm = Some(v);
        config.specs.vt1_ceiling_bpm = Some(v);
        if config.medical.easy_hr_ceiling_bpm.is_none() {
            config.medical.easy_hr_ceiling_bpm = Some(v);
        }
    }
    if let Some(v) = merged.vt2_bpm.filter(|&v| v > 0) {
        profile.runner_config.vt2_bpm = Some(v);
    }
    if let Some(v) = merged.vt1_pace_sec_per_km.filter(|&v| v > 0) {
        profile.runner_config.vt1_pace_sec_per_km = Some(v);
    }
    if let Some(v) = merged.vt2_pace_sec_per_km.filter(|&v| v > 0) {
        profile.runner_config.vt2_pace_sec_per_km = Some(v);
    }
    if let Some(v) = merged.lthr_bpm.filter(|&v| v > 0) {
        profile.runner_config.lthr_bpm = Some(v);
    }
    if let Some(v) = merged.max_hr_bpm.filter(|&v| v > 0) {
        profile.runner_config.max_hr_bpm = Some(v);
        config.specs.max_hr = Some(v);
    }
    if let Some(v) = merged.resting_hr_bpm.filter(|&v| v > 0) {
        profile.runner_config.resting_hr_bpm = Some(v);
        config.specs.resting_hr_baseline = Some(v);
    }
    if let Some(z2) = merged.z2_range_bpm {
        profile.runner_config.z2_range_bpm = Some(z2);
    }
    if let Some(z3) = merged.z3_range_bpm {
        profile.runner_config.z3_range_bpm = Some(z3);
    }
    if let Some(ref d) = merged.primary_distance {
        if !d.trim().is_empty() {
            profile.runner_config.primary_distance = Some(d.trim().to_string());
        }
    }
    if let Some(gov) = merged.hr_first_governor {
        profile.runner_config.hr_first_governor = gov;
        config.medical.enforce_easy_hr_ceiling = gov;
    }
    if let Some(pf) = merged.hard_pace_floor_sec_per_km.filter(|&v| v > 0) {
        profile.runner_config.pace_floor_sec_per_km = Some(pf);
        config.medical.enforce_pace_floor = true;
        config.medical.min_pace_sec_per_km = Some(pf);
    }
    if !has_authoritative_garmin_weight {
        if let Some(w) = merged.weight_kg.filter(|&w| w > 0.0) {
            config.specs.weight_kg = Some(w);
            config.specs.weight_baseline_confirmed = true;
        }
    }

    if let Some(ref div) = merged.hyrox_division {
        profile.hyrox_config.division = Some(div.clone());
    }
    if let Some(ref mode) = merged.hyrox_watch_logging_mode {
        profile.hyrox_config.watch_logging_mode = Some(mode.clone());
    }
    if let Some(tot) = merged.hyrox_target_total_time_sec {
        profile.hyrox_config.target_total_time_sec = Some(tot);
    }
    if let Some(fresh) = merged.hyrox_fresh_1km_pace_sec {
        profile.hyrox_config.fresh_1km_pace_sec = Some(fresh);
    }
    if let Some(comp) = merged.hyrox_compromised_1km_target_sec {
        profile.hyrox_config.compromised_1km_target_sec = Some(comp);
    }
    if let Some(ref weak) = merged.hyrox_weak_stations {
        if !weak.is_empty() {
            profile.hyrox_config.weak_stations = weak.clone();
        }
    }
    true
}

pub fn build_static_system_instruction(
    store: &SharedStore,
    config: &AthleteConfig,
    user_profile: Option<&UserProfile>,
) -> String {
    let profile_md = store.read_text("COACH_PROFILE.md").ok().flatten().unwrap_or_default();
    let plan_md = store.read_text("TRAINING_PLAN.md").ok().flatten().unwrap_or_default();

    let athlete_name = config.specs.display_name.trim();
    let role_intro = if athlete_name.is_empty() {
        "You are a Living Markdown training-planning coach inside 1Hz.".to_string()
    } else {
        format!("You are {athlete_name}'s Living Markdown training-planning coach inside 1Hz.")
    };

    let mut sections = vec![
        role_intro,
        "Rules: Use metric units tailored to each sport family: Running (`km`, `min/km`, `bpm`, `kg`, VT1/VT2, Pw:Hr/Pa:Hr, GCT, stance balance); Swimming (`m`, `min/100m`, pool length, active vs rest lengths, stroke type/rate, SWOLF, and HR with any configured swim HR offset — NEVER report `min/km`, `km/h`, running cadence `spm`, GCT, stance balance, running shoes, Sweat Matrix, or Tempe prompts on swims); Cycling (`km`, `km/h`, power `W`, cadence `rpm`, elevation `m`, HR); Strength/HIIT/Mobility/Rowing/Walking (duration, HR zones, aerobic/anaerobic TE, training load, systemic/muscular recovery — no running pace floor or `min/km`). Never give medical advice or dosing instructions; escalate chest pain, fainting, or sudden severe foot pain to emergency services immediately and stop planning. Never relax morning-coach gatekeeper hard blocks. Never prescribe unavailable activities from AVAILABILITY & CONTEXT. Always use `propose_coach_update` for Markdown changes, and CONSOLIDATE all sections for a given target file (`COACH_PROFILE.md` or `TRAINING_PLAN.md`) into ONE single `propose_coach_update` call per file rather than emitting separate proposals for individual sections. Never blend RunTypology categories or prescribe GATED/SIDELINED/FORBIDDEN types prematurely. Treat 1Hz's synced activity store as the sole source of truth for workouts and recovery telemetry; use `get_recent_activities`, `get_activity_detail`, `get_wellness_history`, `get_training_load_and_records`, `get_readiness_and_plan`, `get_lifetime_and_yearly_history`, `get_crosstraining_block_impact`, `fetch_1hz_window`, `append_training_ledger`, `update_post_run_context`, and `query_run_slice` for drill-downs. Inspect `garmin_notes` on activities when present. Weight Authority Rule: Garmin Connect weigh-in data is the authoritative weight source and always supersedes any older or placeholder weight in COACH_PROFILE.md or TRAINING_PLAN.md. Sweat Matrix Rule (non-water sports only): when analyzing a non-water-sport activity with `sweat_status == \"provisional_no_intake\"`, report the provisional sweat rate and ask if the user had any intra-run fluid intake, then call `update_post_run_context` once confirmed (`0` ml if none). For water sports (`is_water_sport == true`), skip Sweat Matrix & Tempe prompts completely and use `feel_matrix` (`rpe`, `session_feel`, `technique_notes`) instead. Weight Fallback Rule: inspect `weight_source` — when set to `\"profile_baseline\"` or `\"latest_14d_weigh_in\"`, label derived sweat/weight metrics provisional. Hybrid Tempe Rule (non-water sports only): when `!is_water_sport` and `temp_source == \"watch_internal\"` and temperature data exists, check the user's post-run message for any mention of a Garmin Tempe sensor and call `update_post_run_context(tempe_sensor_used: true)` -> `\"user_confirmed_tempe\"` if mentioned, or ask the user to confirm whether a Tempe sensor was worn before treating temperature spikes as external ambient heat rather than wrist skin warmth. Never leak raw snake_case schema keys, enum names, or internal IDs into user-facing prose; translate them into natural language.".to_string(),
        format!("=== ATHLETE CONFIG (athlete_config.json) ===\n{}", config.static_prompt_summary()),
    ];
    if let Some(profile) = user_profile {
        sections.push(format!(
            "=== ATHLETE DISCIPLINE PROFILE ===\n{}",
            format_user_profile_context(profile)
        ));
    }
    sections.push(
        "PROPOSAL CONSOLIDATION & GUARDRAIL INTAKE RULES:\n- Always consolidate all updates for a target file into ONE single propose_coach_update call containing the complete updated document or combined sections — never emit multiple separate propose_coach_update calls for the same file in a single turn.\n- Whenever proposing a COACH_PROFILE.md update, also populate `profile_thresholds` with all known quantitative parameters (vt1_bpm, vt2_bpm, vt1_pace_sec_per_km, vt2_pace_sec_per_km, lthr_bpm, max_hr_bpm, resting_hr_bpm, z2_range_bpm, z3_range_bpm, weight_kg, primary_distance, hr_first_governor, hard_pace_floor_sec_per_km) so Settings -> Athlete Profile stays synchronized automatically.\n- During initial profile setup, discuss and clarify `HR-First Governor` (`enforceEasyHRCeiling`), `Hard Pace Floor` (`minPaceSecPerKm`), easy HR ceiling, and minimum rest hours conversationally with the athlete.\n- If Objective target time is blank/nil, treat the goal as healthy completion without inventing a finish time or target pace.\n- Whenever you recommend moving, swapping, skipping, adding, or editing a scheduled workout in `plan.json`, or when the athlete asks to update the calendar (including 'Swap session' requests from Calendar), you MUST call `propose_calendar_action` in that same turn so the athlete receives a 1-click Apply card. Never leave a concrete schedule change as prose only."
            .to_string(),
    );
    if !profile_md.trim().is_empty() {
        sections.push(format!("=== COACH_PROFILE.md ===\n{}", profile_md.trim()));
    }
    if !plan_md.trim().is_empty() {
        sections.push(format!("=== TRAINING_PLAN.md ===\n{}", plan_md.trim()));
    }
    #[cfg(feature = "beta-coach")]
    sections.push(
        "BETA COACH PERSONA DIRECTIVE: Keep all physiological, heart-rate zone, decoupling, and pace calculations 100% rigorous and accurate, while delivering dry, deadpan, slightly snarky commentary on cardiac drift, skipped recovery days, or sluggish HYROX transitions.".to_string()
    );
    sections.join("\n\n")
}

fn tail_non_empty_lines(raw: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

fn parse_availability_rows(markdown: &str) -> Vec<AvailabilityEntry> {
    let lines: Vec<&str> = markdown.lines().collect();
    let Some(header_idx) = lines
        .iter()
        .position(|l| l.trim() == "## AVAILABILITY & CONTEXT")
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in &lines[header_idx + 1..] {
        if line.starts_with("## ") {
            break;
        }
        let trimmed = line.trim();
        if !trimmed.starts_with('|') || trimmed.contains("---") || trimmed.starts_with("| key ") {
            continue;
        }
        let cols: Vec<&str> = trimmed
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if cols.len() >= 6 {
            out.push(AvailabilityEntry {
                key: cols[0].to_string(),
                value: cols[1].to_string(),
                valid_from: cols[2].to_string(),
                valid_until: cols[3].to_string(),
                source: cols[4].to_string(),
                last_confirmed: cols[5].to_string(),
            });
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub fn build_volatile_turn_context(
    store: &SharedStore,
    config: &AthleteConfig,
    activities: &[ActivityRecord],
    days: &[DayRecord],
    weights: &[WeightEntry],
    readiness: Option<&ReadinessState>,
    first_use_state: Option<&FirstUseFlowState>,
    planning_mode: bool,
    now: DateTime<Utc>,
) -> String {
    let empty_fit_cache = HashMap::new();
    build_volatile_turn_context_with_fit_cache(
        store,
        config,
        activities,
        days,
        weights,
        readiness,
        first_use_state,
        &empty_fit_cache,
        false,
        planning_mode,
        now,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_volatile_turn_context_with_fit_cache(
    store: &SharedStore,
    config: &AthleteConfig,
    activities: &[ActivityRecord],
    days: &[DayRecord],
    weights: &[WeightEntry],
    readiness: Option<&ReadinessState>,
    first_use_state: Option<&FirstUseFlowState>,
    fit_cache: &HashMap<i64, trends::CachedFitEfficiencyMeta>,
    is_female: bool,
    planning_mode: bool,
    now: DateTime<Utc>,
) -> String {
    let mut sections = Vec::new();
    let today_str = now.format("%Y-%m-%d").to_string();
    let now_epoch = now.timestamp();

    let mut runtime_lines = vec![format!(
        "Current local date: {today_str} (timezone: {})",
        config.specs.timezone_identifier
    )];
    if let Some(fu) = first_use_state {
        let stage_str = serde_json::to_value(fu.stage)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "active".to_string());
        runtime_lines.push(format!("Guided First-Use Stage: {stage_str}"));
    }
    if let Some(race_date_raw) = config
        .objective
        .race_date
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let parsed = DateTime::parse_from_rfc3339(race_date_raw)
            .ok()
            .map(|dt| dt.date_naive())
            .or_else(|| {
                race_date_raw
                    .get(..10)
                    .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
            });
        if let Some(nd) = parsed {
            let days_out = (nd - now.date_naive()).num_days();
            runtime_lines.push(format!("Race countdown: {days_out} days out"));
        }
    }
    let rhr_samples: Vec<(DateTime<Utc>, Option<i32>)> = days
        .iter()
        .filter_map(|d| {
            NaiveDate::parse_from_str(&d.date, "%Y-%m-%d")
                .ok()
                .and_then(|nd| nd.and_hms_opt(12, 0, 0))
                .map(|ndt| (DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc), d.resting_hr))
        })
        .collect();
    if let Some(resolved_rhr) = config.resolved_resting_hr_baseline(&rhr_samples, now) {
        runtime_lines.push(format!(
            "Effective resting HR baseline: {} bpm [rhr_baseline_source: {}]",
            resolved_rhr.bpm, resolved_rhr.source
        ));
    }
    sections.push(format!(
        "=== RUNTIME SESSION CONTEXT ===\n{}",
        runtime_lines.join("\n")
    ));

    let profile_md = store.read_text("COACH_PROFILE.md").ok().flatten().unwrap_or_default();
    let plan_md = store.read_text("TRAINING_PLAN.md").ok().flatten().unwrap_or_default();
    let needs_setup = profile_md.trim().is_empty() || plan_md.trim().is_empty();

    if let Some(fu) = first_use_state.filter(|s| s.stage.is_guided()) {
        let guardrail_note = "During initial profile setup, discuss and clarify `HR-First Governor` (`enforceEasyHRCeiling`), `Hard Pace Floor` (`minPaceSecPerKm`), easy HR ceiling, and minimum rest hours conversationally with the athlete. Never fabricate a goal time or target pace if `targetTimeDescription` is blank/unset.";
        match fu.stage {
            FirstUseStage::Intake | FirstUseStage::ProfileApproval => {
                sections.push(format!(
                    "GUIDED STAGE (Profile Synthesis): {guardrail_note} Synthesize ATHLETE CONFIG and any attached intake files (lab stress test PDF, Garmin stress .FIT, notes) into ONE consolidated `COACH_PROFILE.md` proposal via a single `propose_coach_update` call. Always populate `profile_thresholds` with every resolved threshold (vt1_bpm, vt2_bpm, vt1_pace_sec_per_km, vt2_pace_sec_per_km, lthr_bpm, max_hr_bpm, resting_hr_bpm, z2_range_bpm, z3_range_bpm, weight_kg, primary_distance, hr_first_governor, hard_pace_floor_sec_per_km). Do NOT propose `TRAINING_PLAN.md` yet — training block design waits until after Garmin history sync."
                ));
            }
            FirstUseStage::HistorySync => {
                sections.push(
                    "GUIDED STAGE (History Sync): Initial profile is approved. Full Garmin history download and TrainingHistoryAnalyzer audit run next before creating TRAINING_PLAN.md.".to_string(),
                );
            }
            FirstUseStage::PlanApproval => {
                let hist_block = fu
                    .history_summary_markdown
                    .as_deref()
                    .map(|m| format!("\n\nSynced Training History Summary:\n{m}"))
                    .unwrap_or_default();
                sections.push(format!(
                    "GUIDED STAGE (Plan Approval): Call `get_lifetime_and_yearly_history` if needed, confirm the athlete's preferred mesocycle block structure, and emit ONE consolidated `TRAINING_PLAN.md` proposal via a single `propose_coach_update` call (including structured `plan_json`). Never fabricate a target time or pace when none is configured.{hist_block}"
                ));
            }
            FirstUseStage::Active => {}
        }
    } else if needs_setup {
        let summary = analyze_training_history(activities, config, now);
        sections.push(first_use_setup_instructions(&summary));
    }

    let windows = scale_matcher::activity_windows(activities);
    let latest_weight = scale_matcher::latest_baseline_weigh_in(weights, &windows);
    if let Some(lw) = latest_weight {
        let mut extras = Vec::new();
        if let Some(bf) = lw.body_fat_pct {
            extras.push(format!("body fat {bf:.1}%"));
        }
        if let Some(mm) = lw.muscle_mass_kg {
            extras.push(format!("muscle mass {mm:.1} kg"));
        }
        let extra = if extras.is_empty() {
            String::new()
        } else {
            format!(" · {}", extras.join(" · "))
        };
        let date_str = lw.timestamp_iso.get(..10).unwrap_or("");
        let stale_tag = if scale_matcher::is_fresh_baseline(lw, now_epoch) {
            ""
        } else {
            " (stale: >14d)"
        };
        sections.push(format!(
            "=== GARMIN CONNECT WEIGHT (AUTHORITATIVE) ===\nLatest non-dehydrated weigh-in: {:.1} kg on {date_str}{stale_tag} (source: {}{extra}). Supersedes any older weight in COACH_PROFILE.md or TRAINING_PLAN.md.",
            lw.weight_kg, lw.source
        ));
    }

    let loaded_readiness = readiness
        .cloned()
        .or_else(|| store.read_json::<ReadinessState>("readiness_state.json").ok().flatten());
    if let Some(r) = loaded_readiness {
        let mut r_lines = vec![
            format!("- Updated at: {} (date: {})", r.updated_at, r.date),
            format!(
                "- Gatekeeper: run_permitted={} · decision={} · target={:.1} km ({} min) · HR <= {} bpm · shoe={}",
                r.gatekeeper.run_permitted,
                r.prescription_summary.decision,
                r.prescription_summary.distance_km,
                r.prescription_summary.duration_mins,
                r.prescription_summary.hr_ceiling_bpm,
                r.prescription_summary.shoe_platform
            ),
            format!(
                "- Rolling 7d: {:.1} km ({} runs) · remaining budget {:.1} km · hours since last run {:.1}h",
                r.gatekeeper.rolling_7d_km,
                r.gatekeeper.rolling_7d_runs,
                r.gatekeeper.remaining_weekly_budget_km,
                r.gatekeeper.hours_since_last_run
            ),
        ];
        if let Some(xt_mins) = r.gatekeeper.rolling_7d_xt_mins.filter(|&v| v > 0.0) {
            r_lines.push(format!("- Rolling 7d XT: {:.0} min", xt_mins));
        }
        if let Some(sys_load) = r.gatekeeper.rolling_7d_systemic_load.filter(|&v| v > 0.0) {
            r_lines.push(format!("- Rolling 7d systemic load: {:.0}", sys_load));
        }
        if let Some(heavy_hrs) = r.gatekeeper.hours_since_last_heavy_xt {
            r_lines.push(format!("- Hours since last heavy XT: {heavy_hrs:.1}h"));
        }
        if !r.gatekeeper.hard_blocks.is_empty() {
            r_lines.push(format!("- Hard blocks: {}", r.gatekeeper.hard_blocks.join(" | ")));
        }
        if !r.gatekeeper.caution_flags.is_empty() {
            r_lines.push(format!("- Caution flags: {}", r.gatekeeper.caution_flags.join(" | ")));
        }
        sections.push(format!(
            "=== LIVE READINESS & GATEKEEPER (readiness_state.json) ===\n{}",
            r_lines.join("\n")
        ));
    }

    if let Some(plan) = store.read_json::<PlanFile>("plan.json").ok().flatten() {
        let mut sorted = plan.sessions.clone();
        sorted.sort_by(|a, b| a.date.cmp(&b.date).then_with(|| a.id.cmp(&b.id)));
        let lines: Vec<String> = sorted
            .iter()
            .map(|s| {
                let dist = s
                    .target
                    .distance_km
                    .iter()
                    .map(|v| format!("{v:.1}"))
                    .collect::<Vec<_>>()
                    .join("-");
                let dur = s
                    .target
                    .duration_min
                    .iter()
                    .map(|v| format!("{}", v.round() as i64))
                    .collect::<Vec<_>>()
                    .join("-");
                let dist_txt = if dist.is_empty() {
                    String::new()
                } else {
                    format!(" · {dist} km")
                };
                let dur_txt = if dur.is_empty() {
                    String::new()
                } else {
                    format!(" · {dur} min")
                };
                let note_txt = s
                    .resolved_notes()
                    .map(|n| format!(" · notes: {n}"))
                    .unwrap_or_default();
                format!(
                    "- {} | {} [id={}] [{}]{dist_txt}{dur_txt} · HR <= {} bpm{note_txt}",
                    s.date,
                    s.resolved_title(),
                    s.id,
                    s.session_type.as_str(),
                    s.hr_cap_bpm
                )
            })
            .collect();
        let status_str = serde_json::to_value(&plan.status)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "valid".to_string());
        let body = if lines.is_empty() {
            "(no sessions scheduled)".to_string()
        } else {
            lines.join("\n")
        };
        sections.push(format!(
            "=== ACTIVE PLAN SCHEDULE (plan.json) ===\nstatus={status_str} rev={} covers={}..{} phase={} max_weekly_km={:.1}\n{body}",
            plan.revision,
            plan.covers.from,
            plan.covers.to,
            plan.envelope.mesocycle_phase,
            plan.envelope.max_weekly_km
        ));
    }

    if !activities.is_empty() {
        let mut recent = activities.to_vec();
        recent.sort_by(|a, b| b.start_iso.cmp(&a.start_iso));
        recent.truncate(5);
        let lines: Vec<String> = recent
            .iter()
            .map(|a| {
                let d = a.start_iso.get(..10).unwrap_or("");
                let hr = a
                    .average_hr
                    .map(|h| format!("{:.0} bpm", h))
                    .unwrap_or_else(|| "N/A".to_string());
                let title = if a.name.trim().is_empty() {
                    a.type_key.as_str()
                } else {
                    a.name.trim()
                };
                format!(
                    "- {d}: {} ({title}) · {:.2} km · {} · avg HR {hr}",
                    a.type_key,
                    a.distance_km(),
                    format_duration(act_active_seconds(a))
                )
            })
            .collect();
        sections.push(format!(
            "=== RECENT SYNCED ACTIVITIES (LAST 5) ===\n{}",
            lines.join("\n")
        ));
        let trends_snapshot = trends::compute_fitness_and_efficiency_trends(
            activities,
            days,
            config,
            fit_cache,
            is_female,
            90,
            now.date_naive(),
        );
        sections.push(format!(
            "=== FITNESS & EFFICIENCY ===\n{}",
            trends::format_compact_coach_summary(&trends_snapshot)
        ));
    }

    let gear_inv = store
        .read_json::<GearInventoryFile>("gear_inventory.json")
        .ok()
        .flatten();
    let gear_index = crate::gear::load_gear_fit_index(store.root());
    let gear_snapshot = crate::gear::compute_gear_forensics(
        gear_inv.as_ref(),
        activities,
        &gear_index,
        None,
        now,
    );
    if let Some(gear_summary) = crate::gear::compact_coach_summary(&gear_snapshot) {
        sections.push(format!("=== GEAR & SHOE WEAR ===\n{gear_summary}"));
    }

    if !days.is_empty() {
        let mut sorted_days = days.to_vec();
        sorted_days.sort_by(|a, b| b.date.cmp(&a.date));
        sorted_days.truncate(7);
        let rhr_vals: Vec<f64> = sorted_days
            .iter()
            .filter_map(|d| d.resting_hr)
            .filter(|&v| v > 0)
            .map(|v| v as f64)
            .collect();
        let sleep_hrs: Vec<f64> = sorted_days
            .iter()
            .filter_map(|d| d.sleep_seconds.or(d.sleep_duration_sec))
            .filter(|&v| v > 0)
            .map(|v| v as f64 / 3600.0)
            .collect();
        let hrv_vals: Vec<f64> = sorted_days
            .iter()
            .filter_map(|d| d.hrv_last_night)
            .filter(|&v| v > 0)
            .map(|v| v as f64)
            .collect();
        let mut w_lines = Vec::new();
        if let Some(avg_rhr) = mean_f64(&rhr_vals) {
            w_lines.push(format!("- 7d avg Resting HR: {avg_rhr:.1} bpm"));
        }
        if let Some(avg_sleep) = mean_f64(&sleep_hrs) {
            w_lines.push(format!("- 7d avg Sleep: {avg_sleep:.1} h/night"));
        }
        if let Some(avg_hrv) = mean_f64(&hrv_vals) {
            w_lines.push(format!("- 7d avg HRV: {avg_hrv:.0} ms"));
        }
        if !w_lines.is_empty() {
            sections.push(format!(
                "=== 7-DAY WELLNESS AVERAGES ===\n{}",
                w_lines.join("\n")
            ));
        }
    }

    let mut log_blocks = Vec::new();
    for log_name in ["WEEKLY_LOG.md", "DAILY_JOURNAL.md", "ASPI_Training_Log.txt"] {
        if let Ok(Some(raw)) = store.read_text(log_name) {
            let tail = tail_non_empty_lines(&raw, 40);
            if !tail.is_empty() {
                log_blocks.push(format!("--- {log_name} (tail) ---\n{tail}"));
            }
        }
    }
    if !log_blocks.is_empty() {
        sections.push(format!(
            "=== COMPACT TRAINING LOG SUMMARY ===\n{}",
            log_blocks.join("\n\n")
        ));
    }

    let mut audit_issues = Vec::new();
    let expired_keys: Vec<String> = parse_availability_rows(&profile_md)
        .into_iter()
        .filter(|e| {
            e.valid_until != "open"
                && e.valid_until.len() == 10
                && e.valid_until.as_str() < today_str.as_str()
        })
        .map(|e| e.key)
        .collect();
    if !expired_keys.is_empty() {
        sections.push(format!(
            "=== EXPIRED AVAILABILITY ENTRIES (RE-CONFIRM WITH USER) ===\n{}",
            expired_keys.join(", ")
        ));
        audit_issues.push(format!(
            "Expired availability entries in COACH_PROFILE.md: {}",
            expired_keys.join(", ")
        ));
    }
    if let (Some(lw), Some(cfg_w)) = (
        latest_weight.filter(|w| scale_matcher::is_fresh_baseline(w, now_epoch)),
        config.specs.weight_kg.filter(|&w| w > 0.0),
    ) {
        if (lw.weight_kg - cfg_w).abs() >= 1.0 {
            audit_issues.push(format!(
                "Garmin weight ({:.1} kg) differs from AthleteConfig ({cfg_w:.1} kg); treat Garmin Connect weight as authoritative.",
                lw.weight_kg
            ));
        }
    }
    if !audit_issues.is_empty() {
        sections.push(format!(
            "=== CONSISTENCY AUDIT ===\n{}",
            audit_issues
                .into_iter()
                .map(|i| format!("- {i}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }

    if planning_mode {
        sections.push(
            "PLANNING MODE ACTIVE: Structure weekly/monthly reviews around the 5 metric groups and RunTypology categories (`run_walk_reentry`, `easy_aerobic`, `long_run`, `hill_work`, `tempo_vt2`, `speed_intervals`, `trail_run`, `cross_train_aerobic`, `strength`, `mobility_recovery`)."
                .to_string(),
        );
    }

    sections.join("\n\n")
}

pub fn append_forensic_section(
    packet: String,
    activity: Option<&ActivityRecord>,
    report: Option<&crate::forensic_extractor::ForensicTelemetryReport>,
    resolved_weight: Option<&ResolvedWeight>,
) -> String {
    let mut blocks: Vec<String> = Vec::new();
    let water_sport = activity.map_or(false, |a| is_water_sport(&a.type_key));
    if !water_sport {
        if let Some(w) = resolved_weight {
            let prov = if w.is_provisional { ", provisional" } else { "" };
            blocks.push(format!(
                "## Weight Source Metadata\n- **Effective Weight**: {:.1} kg (`weight_source`: {}{})",
                w.weight_kg, w.source, prov
            ));
        }
    }
    if let Some(rep) = report {
        let label = activity
            .map(|a| {
                let date = a.start_iso.chars().take(10).collect::<String>();
                if a.name.trim().is_empty() {
                    format!("{date} {}", a.type_key)
                } else {
                    format!("{date} {}", a.name.trim())
                }
            })
            .unwrap_or_else(|| "Latest Tracked Activity".to_string());
        let mut rep_clone = rep.clone();
        if !water_sport {
            if let Some(ctx) = activity.and_then(|a| a.post_run_context.as_ref()) {
                rep_clone.temp_source = ctx.effective_temp_source(Some(&rep.temp_source));
            }
        }
        if rep_clone.garmin_notes.is_none() {
            rep_clone.garmin_notes = activity.and_then(|a| a.normalized_notes().map(str::to_string));
        }
        blocks.push(format!(
            "## 1Hz Telemetry Summary ({label})\n{}",
            rep_clone.to_markdown_summary()
        ));
    }
    if water_sport {
        let mut lines = vec!["## Session Feel Matrix".to_string()];
        if let Some(ctx) = activity.and_then(|a| a.post_run_context.as_ref()) {
            if let Some(rpe) = ctx.rpe {
                lines.push(format!("- **Effort (RPE)**: {rpe}/10"));
            }
            if let Some(ref feel) = ctx.session_feel {
                if !feel.trim().is_empty() {
                    lines.push(format!("- **Session Feel**: {}", feel.trim()));
                }
            }
            if let Some(ref tech) = ctx.technique_notes {
                if !tech.trim().is_empty() {
                    lines.push(format!("- **Technique / Physical Check-In**: {}", tech.trim()));
                }
            }
        }
        if let Some(notes) = activity.and_then(|a| a.normalized_notes()) {
            lines.push(format!("- **Garmin Connect Notes**: {notes}"));
        }
        if lines.len() > 1 {
            blocks.push(lines.join("\n"));
        }
    } else if let Some(ctx) = activity.and_then(|a| a.post_run_context.as_ref()) {
        let mut lines = vec!["## Post-Run Context & Sweat Matrix".to_string()];
        if !ctx.shoe_model.trim().is_empty() || !ctx.shoe_size.trim().is_empty() {
            lines.push(format!(
                "- **Shoe**: {} {}",
                ctx.shoe_model.trim(),
                ctx.shoe_size.trim()
            ).trim().to_string());
        }
        if let (Some(pre), Some(post)) = (ctx.pre_run_weight_kg, ctx.post_run_weight_kg) {
            let ws = ctx.weight_source.as_deref().unwrap_or("manual");
            lines.push(format!(
                "- **Weights**: Pre {pre:.2} kg -> Post {post:.2} kg (Fluid {} ml · confirmed={} · `weight_source`: {ws})",
                ctx.fluid_consumed_ml.map(|f| format!("{f:.0}")).unwrap_or_else(|| "0".to_string()),
                ctx.fluid_intake_confirmed
            ));
        }
        if let (Some(pre_off), Some(post_off)) = (ctx.pre_weigh_in_offset_min, ctx.post_weigh_in_offset_min) {
            let pre_s = if pre_off >= 0 { format!("+{pre_off} min") } else { format!("{pre_off} min") };
            let post_s = if post_off >= 0 { format!("+{post_off} min") } else { format!("{post_off} min") };
            lines.push(format!("- **Pairing Offsets**: Pre: {pre_s} · Post: {post_s}"));
        }
        if let Some(ref status) = ctx.sweat_status {
            lines.push(format!("- **Sweat Status**: {status}"));
        }
        if let Some(prov) = ctx.provisional_sweat_rate_l_hr {
            lines.push(format!("- **Provisional Sweat Rate (pre - post)**: {prov:.2} L/hr"));
        }
        if let Some(fin) = ctx.final_sweat_rate_l_hr {
            lines.push(format!("- **Final Verified Sweat Rate**: {fin:.2} L/hr"));
        }
        lines.push(format!(
            "- **Effective Temp Source**: {}",
            ctx.effective_temp_source(activity.and_then(|a| a.fit_temp_source.as_deref()))
        ));
        if let Some(notes) = activity.and_then(|a| a.normalized_notes()) {
            lines.push(format!("- **Garmin Connect Notes**: {notes}"));
        }
        let o = &ctx.orthopedic;
        if o.left_achilles > 0 || o.lumbar_sciatica > 0 || o.right_ankle > 0 || o.calves_soleus > 0 {
            lines.push(format!(
                "- **Orthopedic Check-In**: L.Achilles {}/10 · Lumbar/Sciatica {}/10 · R.Ankle {}/10 · Calves/Soleus {}/10",
                o.left_achilles, o.lumbar_sciatica, o.right_ankle, o.calves_soleus
            ));
        }
        if lines.len() > 1 {
            blocks.push(lines.join("\n"));
        }
    } else if let Some(notes) = activity.and_then(|a| a.normalized_notes()) {
        blocks.push(format!("## Post-Run Context & Notes\n- **Garmin Connect Notes**: {notes}"));
    }
    if blocks.is_empty() {
        return packet;
    }
    let extra = blocks.join("\n\n");
    if let Some(idx) = packet.find("\n\n## Coaching Request") {
        let (head, tail) = packet.split_at(idx);
        format!("{head}\n\n{extra}{tail}")
    } else {
        format!("{packet}\n\n{extra}")
    }
}

pub fn fetch_1hz_window_from_track(
    track: &FitTrackAnalysis,
    start_second: f64,
    end_second: f64,
    step_seconds: usize,
) -> Value {
    const MAX_ROWS: usize = 240;
    let lo = start_second.min(end_second).max(0.0);
    let hi = start_second.max(end_second).max(lo);
    let requested_step = step_seconds.max(1);
    let adaptive_step = (((hi - lo).max(0.0)) / MAX_ROWS as f64).ceil().max(1.0) as usize;
    let effective_step = requested_step.max(adaptive_step);

    let mut rows = Vec::new();
    let mut next_target_sec = lo;
    for p in &track.full_points {
        if p.timestamp_sec < lo {
            continue;
        }
        if p.timestamp_sec > hi {
            break;
        }
        if p.timestamp_sec + 0.001 < next_target_sec {
            continue;
        }
        next_target_sec = p.timestamp_sec + effective_step as f64;
        rows.push(json!({
            "second": p.timestamp_sec,
            "distance_m": p.distance_m,
            "speed_mps": p.speed_mps,
            "pace_sec_per_km": p.pace_sec_per_km,
            "hr_bpm": p.heart_rate_bpm,
            "power_w": p.power_w,
            "cadence_spm": p.cadence_spm,
            "gct_ms": p.gct_ms,
            "stance_pct": p.stance_time_pct,
            "vert_osc_mm": p.vertical_oscillation_mm,
            "vert_ratio_pct": p.vertical_ratio_pct,
            "step_length_mm": p.step_length_mm,
            "stance_balance_left_pct": p.stance_balance_left_pct,
            "altitude_m": p.altitude_m,
            "temp_c": p.temperature_c,
            "respiration_brpm": p.respiration_brpm,
            "lat": p.latitude_deg,
            "lon": p.longitude_deg,
            "impact_load": p.impact_load,
        }));
        if rows.len() >= MAX_ROWS {
            break;
        }
    }

    json!({
        "garmin_id": track.garmin_id,
        "start_second": lo,
        "end_second": hi,
        "step_seconds": requested_step,
        "effective_step_seconds": effective_step,
        "strided": effective_step > requested_step,
        "row_count": rows.len(),
        "rows": rows
    })
}

pub fn append_training_ledger_entry(
    store: &SharedStore,
    entry_markdown: &str,
) -> Result<usize, String> {
    let trimmed = entry_markdown.trim();
    if trimmed.is_empty() {
        return Err("Entry markdown cannot be empty.".to_string());
    }
    let existing = store
        .read_text("ASPI_Training_Log.txt")
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let updated = if existing.trim().is_empty() {
        format!("{trimmed}\n")
    } else {
        format!("{}\n\n{trimmed}\n", existing.trim_end())
    };
    store
        .write_text_atomic("ASPI_Training_Log.txt", &updated)
        .map_err(|e| e.to_string())?;
    Ok(updated.lines().count())
}

pub fn without_dashes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '—' {
            while out.ends_with(' ') {
                out.pop();
            }
            while chars.peek() == Some(&' ') {
                chars.next();
            }
            if !out.is_empty() && chars.peek().is_some() {
                out.push_str(", ");
            }
        } else {
            out.push(c);
        }
    }
    out.replace("**", "")
}

fn format_hours_minutes_text(seconds: i32) -> String {
    let minutes = (seconds.max(0) + 30) / 60;
    if minutes >= 60 {
        format!("{} h {} min", minutes / 60, minutes % 60)
    } else {
        format!("{minutes} min")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BriefingVerdictTier {
    GreenRun,
    AmberAdaptedCaution,
    BlueCrossTrain,
    RedRestBlocked,
}

impl BriefingVerdictTier {
    pub fn label(&self) -> &'static str {
        match self {
            Self::GreenRun => "GREEN · RUN",
            Self::AmberAdaptedCaution => "AMBER · ADAPTED / CAUTION",
            Self::BlueCrossTrain => "BLUE · CROSS-TRAIN",
            Self::RedRestBlocked => "RED · REST / BLOCKED",
        }
    }

    pub fn emoji(&self) -> &'static str {
        match self {
            Self::GreenRun => "🟢",
            Self::AmberAdaptedCaution => "🟡",
            Self::BlueCrossTrain => "🔵",
            Self::RedRestBlocked => "🔴",
        }
    }
}

pub fn resolve_briefing_verdict_tier(readiness: &ReadinessState) -> BriefingVerdictTier {
    let decision = readiness
        .prescription_summary
        .decision
        .trim()
        .to_ascii_uppercase();
    if decision == "CROSS_TRAIN" {
        BriefingVerdictTier::BlueCrossTrain
    } else if decision == "REST_DECOMPRESSION"
        || !readiness.gatekeeper.run_permitted
        || !readiness.gatekeeper.hard_blocks.is_empty()
    {
        BriefingVerdictTier::RedRestBlocked
    } else if decision == "ADAPTED_RUN" || !readiness.gatekeeper.caution_flags.is_empty() {
        BriefingVerdictTier::AmberAdaptedCaution
    } else {
        BriefingVerdictTier::GreenRun
    }
}

pub fn build_daily_briefing_facts(
    config: &AthleteConfig,
    activities: &[ActivityRecord],
    days: &[DayRecord],
    readiness: Option<&ReadinessState>,
    today_date: NaiveDate,
) -> String {
    build_daily_briefing_facts_with_context(
        config,
        activities,
        days,
        &[],
        readiness,
        None,
        today_date,
        Utc::now().timestamp(),
    )
}

pub fn build_daily_briefing_facts_with_weights(
    config: &AthleteConfig,
    activities: &[ActivityRecord],
    days: &[DayRecord],
    weights: &[WeightEntry],
    readiness: Option<&ReadinessState>,
    today_date: NaiveDate,
    now_epoch: i64,
) -> String {
    build_daily_briefing_facts_with_context(
        config,
        activities,
        days,
        weights,
        readiness,
        None,
        today_date,
        now_epoch,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_daily_briefing_facts_with_context(
    config: &AthleteConfig,
    activities: &[ActivityRecord],
    days: &[DayRecord],
    weights: &[WeightEntry],
    readiness: Option<&ReadinessState>,
    today_target: Option<&AuthoritativeTarget>,
    today_date: NaiveDate,
    now_epoch: i64,
) -> String {
    let today_str = today_date.format("%Y-%m-%d").to_string();
    let yesterday_str = (today_date - Duration::days(1)).format("%Y-%m-%d").to_string();
    let two_weeks_ago_str = (today_date - Duration::days(14)).format("%Y-%m-%d").to_string();

    let today_day = days.iter().find(|d| d.date == today_str);
    let before: Vec<&DayRecord> = days
        .iter()
        .filter(|d| d.date >= two_weeks_ago_str && d.date < today_str)
        .collect();

    let avg_i32 = |vals: Vec<i32>| -> Option<i32> {
        if vals.is_empty() {
            None
        } else {
            Some((vals.iter().sum::<i32>() as f64 / vals.len() as f64).round() as i32)
        }
    };

    let mut lines = vec![format!(
        "Today is {}.",
        today_date.format("%A, %B %-d")
    )];
    let mut tired: Vec<String> = Vec::new();
    let mut fresh: Vec<String> = Vec::new();

    if let Some(d) = today_day {
        if let Some(sleep_sec) = d.sleep_seconds.or(d.sleep_duration_sec).filter(|&s| s > 0) {
            let mut line = format!("Last night: slept {}", format_hours_minutes_text(sleep_sec));
            if let Some(score) = d.sleep_score {
                line.push_str(&format!(", sleep score {score} out of 100"));
                if score < 60 {
                    tired.push("poor sleep score".to_string());
                } else if score >= 80 {
                    fresh.push("good sleep score".to_string());
                }
            }
            if let Some(usual) = avg_i32(
                before
                    .iter()
                    .filter_map(|x| x.sleep_seconds.or(x.sleep_duration_sec))
                    .collect(),
            ) {
                let diff_min = (sleep_sec - usual) / 60;
                if diff_min >= 30 {
                    line.push_str(&format!(", {diff_min} min more than usual"));
                    fresh.push("a long night's sleep".to_string());
                } else if diff_min <= -30 {
                    line.push_str(&format!(", {} min less than usual", -diff_min));
                    if diff_min <= -45 {
                        tired.push("short sleep".to_string());
                    }
                } else {
                    line.push_str(", about their usual");
                }
            }
            lines.push(format!("{line}."));
        } else {
            lines.push("Last night's sleep hasn't synced yet.".to_string());
        }

        if let Some(hrv) = d.hrv_last_night {
            let mut line = format!("Overnight HRV {hrv} ms");
            if let (Some(low), Some(high)) = (d.hrv_baseline_low, d.hrv_baseline_high) {
                if hrv < low {
                    line.push_str(&format!(", below their normal range of {low}–{high}"));
                    tired.push("HRV below normal".to_string());
                } else if hrv > high {
                    line.push_str(&format!(", above their normal range of {low}–{high}"));
                    fresh.push("HRV above normal".to_string());
                } else {
                    line.push_str(&format!(", inside their normal range of {low}–{high}"));
                    fresh.push("HRV in its normal range".to_string());
                }
            }
            if let Some(ref status) = d.hrv_status {
                let lower = status.to_lowercase();
                if lower.contains("low") || lower.contains("unbalanced") {
                    line.push_str(&format!("; the 7-day HRV status is {lower}"));
                    if !tired.iter().any(|t| t == "HRV below normal") {
                        tired.push(format!("HRV status {lower}"));
                    }
                }
            }
            lines.push(format!("{line}."));
        }

        let rhr_samples: Vec<(DateTime<Utc>, Option<i32>)> = days
            .iter()
            .filter_map(|x| {
                NaiveDate::parse_from_str(&x.date, "%Y-%m-%d")
                    .ok()
                    .and_then(|nd| nd.and_hms_opt(12, 0, 0))
                    .map(|ndt| (DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc), x.resting_hr))
            })
            .collect();
        let ref_dt = today_date
            .and_hms_opt(12, 0, 0)
            .map(|ndt| DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc))
            .unwrap_or_else(Utc::now);
        let resolved_rhr = config.resolved_resting_hr_baseline(&rhr_samples, ref_dt);
        let baseline_rhr = resolved_rhr
            .map(|r| r.bpm)
            .or_else(|| avg_i32(before.iter().filter_map(|x| x.resting_hr).collect()));
        if let (Some(rhr), Some(usual)) = (d.resting_hr, baseline_rhr) {
            let diff = rhr - usual;
            let desc = if diff >= 3 {
                tired.push("resting heart rate up".to_string());
                format!("{diff} above their usual {usual}")
            } else if diff <= -2 {
                fresh.push("resting heart rate normal".to_string());
                format!("{} below their usual {usual}", -diff)
            } else {
                fresh.push("resting heart rate normal".to_string());
                format!("about their usual {usual}")
            };
            let source_tag = resolved_rhr
                .map(|r| format!(" (rhr_baseline_source: {})", r.source))
                .unwrap_or_default();
            lines.push(format!("Resting heart rate {rhr} bpm, {desc}{source_tag}."));
        }

        if let Some(high) = d.body_battery_high {
            let usual = avg_i32(before.iter().filter_map(|x| x.body_battery_high).collect());
            let mut line = format!("Energy level (0 to 100) peaked at {high}");
            if let Some(now_bb) = d.body_battery_latest {
                line.push_str(&format!(" ({now_bb} now)"));
            }
            if let Some(u) = usual {
                if high >= u + 8 {
                    line.push_str(&format!(", higher than usual ({u})"));
                } else if high <= u - 8 {
                    line.push_str(&format!(", lower than usual ({u})"));
                } else {
                    line.push_str(", about usual");
                }
                if high <= u - 10 || high < 40 {
                    tired.push("low energy level".to_string());
                } else if high >= 75 {
                    fresh.push("energy level well charged".to_string());
                }
            } else if high >= 75 {
                fresh.push("energy level well charged".to_string());
            } else if high < 40 {
                tired.push("low energy level".to_string());
            }
            lines.push(format!("{line}."));
        }
    } else {
        lines.push("Last night's wellness data hasn't synced yet.".to_string());
    }

    let describe_act = |a: &ActivityRecord| -> String {
        let mut s = if a.name.trim().is_empty() {
            a.type_key.replace('_', " ")
        } else {
            a.name.trim().to_string()
        };
        if a.distance_m > 50.0 {
            s.push_str(&format!(" of {:.2} km", a.distance_m / 1000.0));
        }
        let dur = if a.moving_duration_sec > 0.0 {
            a.moving_duration_sec
        } else {
            a.duration_sec
        };
        s.push_str(&format!(" ({})", format_duration(dur)));
        s
    };

    let todays: Vec<String> = activities
        .iter()
        .filter(|a| a.start_iso.starts_with(&today_str))
        .map(describe_act)
        .collect();
    let yesterdays: Vec<String> = activities
        .iter()
        .filter(|a| a.start_iso.starts_with(&yesterday_str))
        .map(describe_act)
        .collect();
    if yesterdays.is_empty() {
        lines.push("Yesterday: no training.".to_string());
    } else {
        lines.push(format!("Yesterday: {}.", yesterdays.join(", ")));
    }
    if !todays.is_empty() {
        lines.push(format!("Already done today: {}.", todays.join(", ")));
    }

    let week_start_str = (today_date - Duration::days(7)).format("%Y-%m-%d").to_string();
    let base_start_str = (today_date - Duration::days(35)).format("%Y-%m-%d").to_string();
    let load_week: f64 = activities
        .iter()
        .filter(|a| {
            let d = a.start_iso.get(..10).unwrap_or("");
            d >= week_start_str.as_str() && d < today_str.as_str()
        })
        .filter_map(|a| a.training_load)
        .sum();
    let usual_load: f64 = activities
        .iter()
        .filter(|a| {
            let d = a.start_iso.get(..10).unwrap_or("");
            d >= base_start_str.as_str() && d < week_start_str.as_str()
        })
        .filter_map(|a| a.training_load)
        .sum::<f64>()
        / 4.0;
    if usual_load > 1.0 {
        let ratio = load_week / usual_load;
        let pct = ((ratio - 1.0).abs() * 100.0).round() as i32;
        if ratio >= 1.15 {
            lines.push(format!(
                "Training over the last 7 days: {pct}% more than a usual week (a big week)."
            ));
            if ratio >= 1.3 {
                tired.push("a much bigger week than usual".to_string());
            }
        } else if ratio <= 0.85 {
            lines.push(format!(
                "Training over the last 7 days: {pct}% less than a usual week (a light week)."
            ));
            fresh.push("a light week".to_string());
        } else {
            lines.push("Training over the last 7 days: about a usual week.".to_string());
        }
    }

    let last_night_in = today_day
        .map(|d| d.sleep_seconds.or(d.sleep_duration_sec).is_some() || d.hrv_last_night.is_some())
        .unwrap_or(false);
    let (verdict, plan_line): (String, String) = if let Some(r) = readiness {
        let tier = resolve_briefing_verdict_tier(r);
        lines.insert(
            0,
            format!("AUTHORITATIVE_VERDICT_TIER: {} ({})", tier.label(), tier.emoji()),
        );
        match tier {
            BriefingVerdictTier::RedRestBlocked => (
                "rest & decompression (hard block)".to_string(),
                "Take a rest day today due to active gatekeeper hard block(s).".to_string(),
            ),
            BriefingVerdictTier::BlueCrossTrain => (
                "cross-train substitution (running paused)".to_string(),
                format!(
                    "Low-impact cross-training only: {} min within HR <= {} bpm ({}).",
                    r.prescription_summary.duration_mins,
                    r.prescription_summary.hr_ceiling_bpm,
                    r.prescription_summary.shoe_platform
                ),
            ),
            BriefingVerdictTier::AmberAdaptedCaution => {
                let only_missing_morning = r.gatekeeper.caution_flags.len() == 1
                    && r.gatekeeper.caution_flags[0].starts_with("MISSING_MORNING_TELEMETRY");
                if only_missing_morning && !last_night_in {
                    (
                        "unknown, last night's data hasn't synced from their watch yet".to_string(),
                        "No call on recovery yet; go by feel until the watch syncs.".to_string(),
                    )
                } else {
                    (
                        "adapted / caution".to_string(),
                        format!(
                            "{:.1} km easy aerobic ({} min) within HR <= {} bpm ({}).",
                            r.prescription_summary.distance_km,
                            r.prescription_summary.duration_mins,
                            r.prescription_summary.hr_ceiling_bpm,
                            r.prescription_summary.shoe_platform
                        ),
                    )
                }
            }
            BriefingVerdictTier::GreenRun => (
                "cleared to train".to_string(),
                format!(
                    "{:.1} km aerobic session ({} min) within HR <= {} bpm ({}).",
                    r.prescription_summary.distance_km,
                    r.prescription_summary.duration_mins,
                    r.prescription_summary.hr_ceiling_bpm,
                    r.prescription_summary.shoe_platform
                ),
            ),
        }
    } else if !last_night_in {
        (
            "unknown, last night's data hasn't synced from their watch yet".to_string(),
            "No call on recovery yet; go by feel until the watch syncs.".to_string(),
        )
    } else if tired.is_empty() {
        (
            "well recovered".to_string(),
            "Cleared within your configured training envelope and heart rate ceiling.".to_string(),
        )
    } else if tired.len() <= 2 {
        (
            "partly recovered".to_string(),
            "Keep it easy today: stay within your easy aerobic ceiling, or rest if legs feel flat."
                .to_string(),
        )
    } else {
        (
            "not well recovered".to_string(),
            "Take a rest day today, or something very light like a gentle walk.".to_string(),
        )
    };
    let mut verdict_line = format!("Recovery verdict: {verdict}.");
    if !tired.is_empty() {
        verdict_line.push_str(&format!(" Against: {}.", tired.join(", ")));
    }
    if !fresh.is_empty() {
        verdict_line.push_str(&format!(" For: {}.", fresh.join(", ")));
    }
    lines.push(verdict_line);
    lines.push(format!("Recommendation: {plan_line}"));

    if let Some(r) = readiness {
        let total_budget = r.gatekeeper.rolling_7d_km + r.gatekeeper.remaining_weekly_budget_km;
        lines.push(format!(
            "Authoritative readiness gatekeeper: decision={} (run_permitted={}), distance={:.1} km, duration={} min, HR ceiling={} bpm, shoe={}, phase={}, weekly envelope={:.1}/{:.1} km used ({:.1} km left, today max {:.1} km).",
            r.prescription_summary.decision,
            r.gatekeeper.run_permitted,
            r.prescription_summary.distance_km,
            r.prescription_summary.duration_mins,
            r.prescription_summary.hr_ceiling_bpm,
            r.prescription_summary.shoe_platform,
            r.plan_context.mesocycle_phase,
            r.gatekeeper.rolling_7d_km,
            total_budget,
            r.gatekeeper.remaining_weekly_budget_km,
            r.gatekeeper.effective_today_max_km
        ));
        let mut xt_parts: Vec<String> = Vec::new();
        if let Some(xt_mins) = r.gatekeeper.rolling_7d_xt_mins.filter(|&v| v > 0.0) {
            xt_parts.push(format!("7d XT {xt_mins:.0} min"));
        }
        if let Some(sys_load) = r.gatekeeper.rolling_7d_systemic_load.filter(|&v| v > 0.0) {
            xt_parts.push(format!("7d systemic load {sys_load:.0}"));
        }
        if let Some(heavy_hrs) = r.gatekeeper.hours_since_last_heavy_xt {
            xt_parts.push(format!("hours since last heavy XT {heavy_hrs:.1}h"));
        }
        if !xt_parts.is_empty() {
            lines.push(format!("Systemic cross-training load: {}.", xt_parts.join(", ")));
        }
        if !r.gatekeeper.hard_blocks.is_empty() {
            lines.push(format!("Hard blocks: {}", r.gatekeeper.hard_blocks.join("; ")));
        }
        if !r.gatekeeper.caution_flags.is_empty() {
            lines.push(format!("Caution flags: {}", r.gatekeeper.caution_flags.join("; ")));
        }
    }

    let pace_floor_active = config.medical.enforce_pace_floor
        && config
            .medical
            .min_pace_sec_per_km
            .filter(|&v| v > 0)
            .is_some();
    let mut guardrail_lines: Vec<String> = Vec::new();
    let medical_notes = config.medical.conditions_and_notes.trim();
    if !medical_notes.is_empty() {
        guardrail_lines.push(format!("- Medical & injury notes: {medical_notes}"));
    }
    if let Some(easy_hr) = config.medical.easy_hr_ceiling_bpm.filter(|&v| v > 0) {
        guardrail_lines.push(format!(
            "- Easy HR ceiling: {easy_hr} bpm (enforce_easy_hr_ceiling: {})",
            config.medical.enforce_easy_hr_ceiling
        ));
    }
    if pace_floor_active {
        if let Some(pace_sec) = config.medical.min_pace_sec_per_km.filter(|&v| v > 0) {
            guardrail_lines.push(format!(
                "- Enforced pace floor: {}/km",
                AthleteConfig::format_pace(pace_sec)
            ));
        }
    }
    if let Some(target) = today_target {
        let target_is_today = match target.evaluation_date.as_deref().map(str::trim) {
            Some(d) if !d.is_empty() => d == today_str,
            _ => target
                .generated_at
                .as_deref()
                .map(str::trim)
                .filter(|g| !g.is_empty())
                .map_or(true, |g| g.starts_with(&today_str)),
        };
        if target_is_today {
            if let Some(checklist) = target
                .prescription
                .as_ref()
                .and_then(|p| p.biomechanical_guardrails_checklist.as_ref())
            {
                let filtered: Vec<&str> = checklist
                    .iter()
                    .map(|item| item.trim())
                    .filter(|item| {
                        !item.is_empty()
                            && (pace_floor_active
                                || !item.to_ascii_lowercase().contains("pace floor"))
                    })
                    .collect();
                if !filtered.is_empty() {
                    guardrail_lines.push("- Biomechanical guardrails checklist:".to_string());
                    for item in filtered {
                        guardrail_lines.push(format!("  * {item}"));
                    }
                }
            }
        }
    }
    if !guardrail_lines.is_empty() {
        lines.push("Active athlete guardrails:".to_string());
        lines.extend(guardrail_lines);
    }

    let windows = scale_matcher::activity_windows(activities);
    if let Some(latest_weight) = scale_matcher::latest_baseline_weigh_in(weights, &windows) {
        let date_str = latest_weight.timestamp_iso.get(..10).unwrap_or("");
        let stale_tag = if scale_matcher::is_fresh_baseline(latest_weight, now_epoch) {
            ""
        } else {
            " (stale: >14d)"
        };
        lines.push(format!(
            "Garmin Connect weight: {:.1} kg on {date_str}{stale_tag} (authoritative; supersedes any older placeholder weight in COACH_PROFILE.md).",
            latest_weight.weight_kg
        ));
    }

    lines.join("\n")
}

#[allow(clippy::too_many_arguments)]
pub fn build_daily_briefing_prompt(
    store: &SharedStore,
    config: &AthleteConfig,
    activities: &[ActivityRecord],
    days: &[DayRecord],
    weights: &[WeightEntry],
    readiness: Option<&ReadinessState>,
    today_target: Option<&AuthoritativeTarget>,
    today_date: NaiveDate,
    now_epoch: i64,
) -> (String, String) {
    let facts = build_daily_briefing_facts_with_context(
        config,
        activities,
        days,
        weights,
        readiness,
        today_target,
        today_date,
        now_epoch,
    );
    let name = config.specs.display_name.trim();
    let greeting = if name.is_empty() {
        "You are a witty, upbeat running buddy and coach writing someone's morning briefing inside 1Hz.".to_string()
    } else {
        format!("You are {name}'s witty, upbeat running buddy and coach writing their morning briefing inside 1Hz. Address them warmly.")
    };

    let verdict_lock = if let Some(r) = readiness {
        let tier = resolve_briefing_verdict_tier(r);
        format!(
            "AUTHORITATIVE VERDICT LOCK: Today's tier is {} ({}). Never use \"green light\" or 🟢 when the verdict tier is AMBER, BLUE, or RED. Match the headline tone and emoji strictly to the authoritative verdict tier. If the tier is AMBER due to caution flags (such as systemic cross-training load), clearly explain why today is AMBER even when sleep or HRV look solid.",
            tier.label(),
            tier.emoji()
        )
    } else {
        "AUTHORITATIVE VERDICT LOCK: Never use \"green light\" or 🟢 when the verdict tier is AMBER, BLUE, or RED. Match the headline tone and emoji strictly to the authoritative verdict tier.".to_string()
    };

    let mut sys_parts = vec![
        format!(
            "{greeting}\nUse metric units (km, min/km, bpm, kg). Never override an authoritative gatekeeper hard block or running prohibition. Never invent numbers or constraints not present in the facts or active guardrails. Never use em dashes (—); use commas or full stops instead. Return valid JSON matching the schema: headline, body, action_cue."
        ),
        verdict_lock,
        format!("=== ATHLETE CONFIG ===\n{}", config.static_prompt_summary()),
    ];
    let windows = scale_matcher::activity_windows(activities);
    if let Some(latest_weight) = scale_matcher::latest_baseline_weigh_in(weights, &windows) {
        let date_str = latest_weight.timestamp_iso.get(..10).unwrap_or("");
        let stale_tag = if scale_matcher::is_fresh_baseline(latest_weight, now_epoch) {
            ""
        } else {
            " (stale: >14d)"
        };
        sys_parts.push(format!(
            "=== GARMIN CONNECT WEIGHT (AUTHORITATIVE) ===\nLatest non-dehydrated weigh-in: {:.1} kg on {date_str}{stale_tag} (source: {}). Supersedes any older placeholder weight.",
            latest_weight.weight_kg, latest_weight.source
        ));
    }
    if let Ok(Some(profile_md)) = store.read_text("COACH_PROFILE.md") {
        let trimmed = profile_md.trim();
        if !trimmed.is_empty() {
            sys_parts.push(format!(
                "=== COACH_PROFILE.md ===\n{}",
                trimmed.chars().take(3000).collect::<String>()
            ));
        }
    }
    if let Ok(Some(plan_md)) = store.read_text("TRAINING_PLAN.md") {
        let trimmed = plan_md.trim();
        if !trimmed.is_empty() {
            sys_parts.push(format!(
                "=== TRAINING_PLAN.md ===\n{}",
                trimmed.chars().take(3000).collect::<String>()
            ));
        }
    }
    sys_parts.push(
        "Morning briefing format:\n- headline: one short punchy line (under 10 words, one relevant emoji) matching the authoritative verdict tier (never \"green light\" or 🟢 for AMBER, BLUE, or RED).\n- body: 2-3 short paragraphs (1-2 sentences each, under 90 words total, plain text without markdown lists or bold).\n  1) Overnight recovery & biometrics against usual baseline with a light comparison.\n  2) Yesterday's training (or rest), recent 7-day / systemic cross-training load trend, and any active caution flags or hard blocks explaining today's tier.\n  3) Today's clear call aligned strictly with the authoritative gatekeeper decision and verdict tier.\n- action_cue: one crisp, concrete next step strictly consistent with the authoritative HR ceiling, distance/duration cap, recommended shoe, and active injury/surface stop rules from the athlete's medical & injury notes (only cite rules explicitly present in the supplied guardrails and gatekeeper facts)."
            .to_string(),
    );
    #[cfg(feature = "beta-coach")]
    sys_parts.push(
        "BETA COACH PERSONA DIRECTIVE: Keep every physiological metric and gatekeeper constraint 100% accurate while adding dry, deadpan wit."
            .to_string(),
    );

    (sys_parts.join("\n\n"), facts)
}

pub async fn generate_daily_briefing(
    api_key: &str,
    store: &SharedStore,
    config: &AthleteConfig,
    activities: &[ActivityRecord],
    days: &[DayRecord],
    readiness: Option<&ReadinessState>,
    model_settings: &ModelSettings,
    today_date: NaiveDate,
) -> Result<DailyBriefingRecord, String> {
    generate_daily_briefing_with_weights(
        api_key,
        store,
        config,
        activities,
        days,
        &[],
        readiness,
        None,
        model_settings,
        today_date,
        Utc::now().timestamp(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn generate_daily_briefing_with_weights(
    api_key: &str,
    store: &SharedStore,
    config: &AthleteConfig,
    activities: &[ActivityRecord],
    days: &[DayRecord],
    weights: &[WeightEntry],
    readiness: Option<&ReadinessState>,
    today_target: Option<&AuthoritativeTarget>,
    model_settings: &ModelSettings,
    today_date: NaiveDate,
    now_epoch: i64,
) -> Result<DailyBriefingRecord, String> {
    let resolved = resolve_model(ModelScope::Background, model_settings);
    let today_str = today_date.format("%Y-%m-%d").to_string();
    let today_day = days.iter().find(|d| d.date == today_str);
    let had_sleep = today_day
        .and_then(|d| d.sleep_seconds.or(d.sleep_duration_sec))
        .map_or(false, |s| s > 0);

    let (system_instruction, facts) = build_daily_briefing_prompt(
        store,
        config,
        activities,
        days,
        weights,
        readiness,
        today_target,
        today_date,
        now_epoch,
    );
    let safe_model_id = validate_gemini_model_id(&resolved.model_id)?;
    let endpoint = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{safe_model_id}:generateContent"
    );
    let body = json!({
        "systemInstruction": { "parts": [{ "text": system_instruction }] },
        "contents": [{ "role": "user", "parts": [{ "text": facts }] }],
        "generationConfig": {
            "temperature": 0.4,
            "maxOutputTokens": 4096,
            "thinkingConfig": { "thinkingLevel": resolved.thinking_level.as_str() },
            "responseMimeType": "application/json",
            "responseSchema": {
                "type": "OBJECT",
                "properties": {
                    "headline": { "type": "STRING", "description": "Short headline under 10 words with one relevant emoji." },
                    "body": { "type": "STRING", "description": "2-3 concise paragraphs grounded strictly in the supplied telemetry." },
                    "action_cue": { "type": "STRING", "description": "One concrete next step respecting the athlete's guardrails." }
                },
                "required": ["headline", "body", "action_cue"]
            }
        }
    });

    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(&endpoint)
        .header("x-goog-api-key", api_key)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Network error: {e}"))?;

    if !resp.status().is_success() {
        let code = resp.status();
        if code.as_u16() == 429 {
            return Err("Gemini rate limit reached (HTTP 429). Please wait a moment before trying again.".to_string());
        }
        let text = resp.text().await.unwrap_or_default();
        return Err(format!(
            "Gemini API error ({code}): {}",
            sanitize_gemini_error_body(code.as_u16(), &text)
        ));
    }

    let envelope: Value = resp
        .json()
        .await
        .map_err(|e| format!("Failed to decode Gemini briefing response: {e}"))?;

    if let Some(usage) = envelope.get("usageMetadata") {
        let entry = parse_usage_metadata(
            usage,
            "DAILY_BRIEFING",
            &resolved.model_id,
            envelope["candidates"][0]["finishReason"]
                .as_str()
                .unwrap_or("STOP"),
        );
        let _ = store.append_usage_log(&entry);
    }

    let parts = envelope["candidates"][0]["content"]["parts"]
        .as_array()
        .ok_or_else(|| "Gemini returned no briefing candidate parts.".to_string())?;
    let raw_text = parts
        .iter()
        .filter(|p| p["thought"].as_bool() != Some(true))
        .filter_map(|p| p["text"].as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())
        .ok_or_else(|| "Gemini returned empty briefing text.".to_string())?;

    let mut clean = raw_text.trim();
    if let Some(rest) = clean.strip_prefix("```json") {
        clean = rest.trim();
    } else if let Some(rest) = clean.strip_prefix("```") {
        clean = rest.trim();
    }
    if let Some(rest) = clean.strip_suffix("```") {
        clean = rest.trim();
    }

    let parsed: Value = serde_json::from_str(clean)
        .map_err(|e| format!("Failed to parse structured daily briefing JSON: {e}"))?;

    let headline = without_dashes(
        parsed["headline"]
            .as_str()
            .unwrap_or("Today's readiness")
            .trim(),
    );
    let body = without_dashes(parsed["body"].as_str().unwrap_or("").trim());
    let action_cue = without_dashes(parsed["action_cue"].as_str().unwrap_or("").trim());

    let now_iso = Utc::now().to_rfc3339();
    Ok(DailyBriefingRecord {
        date: today_str,
        headline,
        body,
        action_cue,
        model_id: resolved.model_id,
        thinking_level: resolved.thinking_level.as_str().to_string(),
        had_sleep,
        generated_at: now_iso.clone(),
        updated_at: Some(now_iso),
    })
}

fn mean_f64(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        None
    } else {
        Some(xs.iter().sum::<f64>() / xs.len() as f64)
    }
}

fn std_dev_f64(xs: &[f64]) -> Option<f64> {
    if xs.len() < 2 {
        return None;
    }
    let m = mean_f64(xs)?;
    let var = xs.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / (xs.len() - 1) as f64;
    Some(var.sqrt())
}

fn median_f64(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    let mut s = xs.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let mid = s.len() / 2;
    if s.len() % 2 == 1 {
        Some(s[mid])
    } else {
        Some((s[mid - 1] + s[mid]) / 2.0)
    }
}

fn clock_hours_relative_to_wake_day(iso: &str, wake_day: NaiveDate) -> Option<f64> {
    let trimmed = iso.trim();
    let prefix: String = trimmed.chars().take(19).collect();
    let ndt = NaiveDateTime::parse_from_str(&prefix, "%Y-%m-%dT%H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(&prefix, "%Y-%m-%d %H:%M:%S"))
        .ok()?;
    let prev_midnight = (wake_day - Duration::days(1)).and_hms_opt(0, 0, 0)?;
    let diff = ndt.signed_duration_since(prev_midnight).num_seconds() as f64 / 3600.0;
    Some(diff)
}

fn format_clock_hours(hours: f64) -> String {
    let mut mins = (hours * 60.0).round() as i32 % (24 * 60);
    if mins < 0 {
        mins += 24 * 60;
    }
    format!("{:02}:{:02}", mins / 60, mins % 60)
}

pub fn build_sleep_take_facts(days: &[DayRecord], today_date: NaiveDate) -> Option<String> {
    struct NightRow {
        date: NaiveDate,
        asleep_sec: f64,
        need_sec: Option<f64>,
        deep: f64,
        light: f64,
        rem: f64,
        bedtime_h: Option<f64>,
        midsleep_h: Option<f64>,
        is_free_day: bool,
    }

    let mut nights: Vec<NightRow> = days
        .iter()
        .filter_map(|d| {
            let nd = NaiveDate::parse_from_str(&d.date, "%Y-%m-%d").ok()?;
            let asleep = d.sleep_seconds.or(d.sleep_duration_sec).filter(|&s| s > 0)? as f64;
            let need_min = d.sleep_need_minutes.or(d.sleep_baseline_minutes);
            let need_sec = need_min.filter(|&m| m > 0).map(|m| (m as f64) * 60.0);
            let start_h = d
                .sleep_start
                .as_deref()
                .and_then(|s| clock_hours_relative_to_wake_day(s, nd));
            let end_h = d
                .sleep_end
                .as_deref()
                .and_then(|s| clock_hours_relative_to_wake_day(s, nd));
            let (bedtime_h, midsleep_h) = match (start_h, end_h) {
                (Some(s), Some(e)) if e > s => {
                    let dur = e - s;
                    (Some(s - 24.0), Some((s + dur / 2.0) - 24.0))
                }
                _ => (None, None),
            };
            let wd = nd.weekday();
            let is_free_day = matches!(wd, chrono::Weekday::Sat | chrono::Weekday::Sun);
            Some(NightRow {
                date: nd,
                asleep_sec: asleep,
                need_sec,
                deep: d.sleep_deep_sec.unwrap_or(0).max(0) as f64,
                light: d.sleep_light_sec.unwrap_or(0).max(0) as f64,
                rem: d.sleep_rem_sec.unwrap_or(0).max(0) as f64,
                bedtime_h,
                midsleep_h,
                is_free_day,
            })
        })
        .collect();

    nights.sort_by_key(|n| n.date);
    let last = nights.last()?;
    let mut reasons: Vec<String> = Vec::new();
    let mut observations: Vec<String> = Vec::new();

    let hm = |s: f64| format_hours_minutes_text(s.round() as i32);
    if let Some(need) = last.need_sec {
        let diff = last.asleep_sec - need;
        if diff.abs() < 15.0 * 60.0 {
            reasons.push(format!(
                "Last night they slept {}, about what their watch says they needed.",
                hm(last.asleep_sec)
            ));
        } else if diff < 0.0 {
            reasons.push(format!(
                "Last night they slept {}, {} less than their watch says they needed.",
                hm(last.asleep_sec),
                hm(-diff)
            ));
        } else {
            reasons.push(format!(
                "Last night they slept {}, {} more than their watch says they needed.",
                hm(last.asleep_sec),
                hm(diff)
            ));
        }
    } else {
        reasons.push(format!("Last night they slept {}.", hm(last.asleep_sec)));
    }

    let debt_start = today_date - Duration::days(14);
    let balance_14: Vec<f64> = nights
        .iter()
        .filter(|n| n.date > debt_start)
        .filter_map(|n| n.need_sec.map(|need| n.asleep_sec - need))
        .collect();
    let debt_sec = if balance_14.len() >= 5 {
        let owed = (-balance_14.iter().sum::<f64>()).max(0.0);
        if owed < 30.0 * 60.0 {
            reasons.push("Over the last 14 nights there's no sleep debt to speak of.".to_string());
        } else {
            reasons.push(format!(
                "Over the last 14 nights they're {} short in total.",
                hm(owed)
            ));
        }
        Some(owed)
    } else {
        None
    };

    let month_ago = today_date - Duration::days(30);
    let recent: Vec<&NightRow> = nights.iter().filter(|n| n.date > month_ago).collect();
    let bedtimes: Vec<f64> = recent.iter().filter_map(|n| n.bedtime_h).collect();
    let mut bedtime_spread_min: Option<f64> = None;
    let mut usual_bedtime_h: Option<f64> = None;
    if bedtimes.len() >= 7 {
        if let (Some(med), Some(sd)) = (median_f64(&bedtimes), std_dev_f64(&bedtimes)) {
            let spread = sd * 60.0;
            bedtime_spread_min = Some(spread);
            usual_bedtime_h = Some(med);
            let judgement = if spread < 30.0 {
                "very regular"
            } else if spread < 60.0 {
                "fairly regular"
            } else {
                "irregular"
            };
            observations.push(format!(
                "Their bedtime is usually around {} and is {} from night to night.",
                format_clock_hours(med),
                judgement
            ));
        }
    }

    let last_60: Vec<&NightRow> = nights.iter().rev().take(60).collect();
    let free_mids: Vec<f64> = last_60
        .iter()
        .filter(|n| n.is_free_day)
        .filter_map(|n| n.midsleep_h)
        .collect();
    let work_mids: Vec<f64> = last_60
        .iter()
        .filter(|n| !n.is_free_day)
        .filter_map(|n| n.midsleep_h)
        .collect();
    let mut social_jetlag_h: Option<f64> = None;
    if free_mids.len() >= 3 && work_mids.len() >= 5 {
        if let (Some(msf), Some(msw)) = (mean_f64(&free_mids), mean_f64(&work_mids)) {
            let jetlag = msf - msw;
            social_jetlag_h = Some(jetlag);
            if jetlag.abs() >= 0.75 {
                observations.push(format!(
                    "On weekends they sleep {} {} than on weekdays (social jetlag).",
                    hm(jetlag.abs() * 3600.0),
                    if jetlag > 0.0 { "later" } else { "earlier" }
                ));
            }
        }
    }

    let with_stages: Vec<&&NightRow> = recent
        .iter()
        .filter(|n| n.deep + n.light + n.rem > 0.0)
        .collect();
    let mut low_stages: Vec<&str> = Vec::new();
    if !with_stages.is_empty() {
        let deep_share = mean_f64(
            &with_stages
                .iter()
                .map(|n| n.deep / n.asleep_sec * 100.0)
                .collect::<Vec<_>>(),
        )
        .unwrap_or(0.0);
        let rem_share = mean_f64(
            &with_stages
                .iter()
                .map(|n| n.rem / n.asleep_sec * 100.0)
                .collect::<Vec<_>>(),
        )
        .unwrap_or(0.0);
        if deep_share < 16.0 {
            low_stages.push("Deep");
        }
        if rem_share < 21.0 {
            low_stages.push("REM");
        }
        if !low_stages.is_empty() {
            let joined = low_stages
                .iter()
                .map(|s| if *s == "REM" { "REM" } else { "deep" })
                .collect::<Vec<_>>()
                .join(" and ");
            observations.push(format!(
                "{} sleep {} below the share of the night considered optimal.",
                if joined.starts_with("REM") { "REM" } else { "Deep" },
                if low_stages.len() > 1 { "are" } else { "is" }
            ));
        }
    }

    let verdict = match debt_sec.unwrap_or(0.0) {
        d if d < 3600.0 => {
            if last
                .need_sec
                .map_or(true, |need| last.asleep_sec >= need - 30.0 * 60.0)
            {
                "Well rested"
            } else {
                "Short night, solid fortnight"
            }
        }
        d if d < 3.0 * 3600.0 => "Running a little short",
        _ => "Short on sleep",
    };

    let low_stage = if low_stages.contains(&"REM") {
        Some("REM")
    } else {
        low_stages.first().copied()
    };
    let advice = if debt_sec.unwrap_or(0.0) >= 2.0 * 3600.0 {
        "Pay some of it back: go to bed 30 to 45 minutes earlier for the next few nights.".to_string()
    } else if bedtime_spread_min.unwrap_or(0.0) >= 60.0 {
        format!(
            "Try to fall asleep within half an hour of {} every night, weekends too.",
            format_clock_hours(usual_bedtime_h.unwrap_or(-1.0))
        )
    } else if social_jetlag_h.unwrap_or(0.0) >= 1.0 {
        "On weekends, get up within an hour of the weekday time so Monday feels easier.".to_string()
    } else if low_stage == Some("REM") {
        "Most REM sleep comes in the last hours of the night, so protect the end of the night: a steady wake time and enough time in bed.".to_string()
    } else if low_stage == Some("Deep") {
        "Deep sleep comes early in the night; a calm last hour before bed and a regular bedtime help it most.".to_string()
    } else {
        "Keep doing what you're doing.".to_string()
    };

    let mut lines = vec![
        "Topic: their sleep, measured by the watch.".to_string(),
        format!("Verdict: {verdict}."),
    ];
    lines.extend(reasons);
    if !observations.is_empty() {
        lines.push("Observations:".to_string());
        lines.extend(observations);
    }
    lines.push(format!("Advice: {advice}"));
    Some(lines.join("\n"))
}

pub fn build_hrv_take_facts(
    days: &[DayRecord],
    activities: &[ActivityRecord],
    today_date: NaiveDate,
) -> Option<String> {
    struct Morning {
        date: NaiveDate,
        ms: f64,
        ln_ms: f64,
        baseline_low: Option<i32>,
        baseline_high: Option<i32>,
    }

    let mut mornings: Vec<Morning> = days
        .iter()
        .filter_map(|d| {
            let nd = NaiveDate::parse_from_str(&d.date, "%Y-%m-%d").ok()?;
            let ms = d.hrv_last_night.filter(|&v| v > 0)? as f64;
            Some(Morning {
                date: nd,
                ms,
                ln_ms: ms.ln(),
                baseline_low: d.hrv_baseline_low,
                baseline_high: d.hrv_baseline_high,
            })
        })
        .collect();
    mornings.sort_by_key(|m| m.date);
    let last = mornings.last()?;

    struct SeriesPt {
        date: NaiveDate,
        mean_ln: f64,
        cv: f64,
        low_ln: Option<f64>,
        high_ln: Option<f64>,
        usual_cv: Option<f64>,
    }

    let mut series: Vec<SeriesPt> = Vec::new();
    for (i, m) in mornings.iter().enumerate() {
        let week_start = m.date - Duration::days(6);
        let week_lns: Vec<f64> = mornings[..=i]
            .iter()
            .rev()
            .take_while(|x| x.date >= week_start)
            .map(|x| x.ln_ms)
            .collect();
        if week_lns.len() < 4 {
            continue;
        }
        let Some(w_mean) = mean_f64(&week_lns) else { continue };
        let Some(w_sd) = std_dev_f64(&week_lns) else { continue };

        let base_start = m.date - Duration::days(60);
        let base_lns: Vec<f64> = mornings[..i]
            .iter()
            .filter(|x| x.date >= base_start)
            .map(|x| x.ln_ms)
            .collect();
        let (low_ln, high_ln) = if base_lns.len() >= 20 {
            if let (Some(bm), Some(bsd)) = (mean_f64(&base_lns), std_dev_f64(&base_lns)) {
                (Some(bm - 0.5 * bsd), Some(bm + 0.5 * bsd))
            } else {
                (None, None)
            }
        } else if let (Some(lo), Some(hi)) = (
            m.baseline_low.filter(|&v| v > 0),
            m.baseline_high.filter(|&v| v > 0),
        ) {
            (Some((lo as f64).ln()), Some((hi as f64).ln()))
        } else {
            (None, None)
        };

        let earlier_cvs: Vec<f64> = series
            .iter()
            .filter(|p| p.date >= base_start)
            .map(|p| p.cv)
            .collect();
        let usual_cv = if earlier_cvs.len() >= 10 {
            mean_f64(&earlier_cvs)
        } else {
            None
        };
        series.push(SeriesPt {
            date: m.date,
            mean_ln: w_mean,
            cv: if w_mean > 0.0 { w_sd / w_mean * 100.0 } else { 0.0 },
            low_ln,
            high_ln,
            usual_cv,
        });
    }

    let latest = series.last();
    let mut reasons = vec![format!("Last night's HRV was {} ms.", last.ms.round() as i32)];
    let mut observations: Vec<String> = Vec::new();

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum HrvLevel {
        Below,
        Within,
        Above,
    }

    let level = latest.and_then(|pt| match (pt.low_ln, pt.high_ln) {
        (Some(lo), Some(hi)) => {
            if pt.mean_ln < lo {
                Some(HrvLevel::Below)
            } else if pt.mean_ln > hi {
                Some(HrvLevel::Above)
            } else {
                Some(HrvLevel::Within)
            }
        }
        _ => None,
    });

    match level {
        Some(HrvLevel::Below) => reasons.push("The 7-day average is below their normal range.".to_string()),
        Some(HrvLevel::Above) => reasons.push("The 7-day average is above their normal range.".to_string()),
        Some(HrvLevel::Within) => reasons.push("The 7-day average is inside their normal range.".to_string()),
        None => {}
    }

    if let Some(pt) = latest {
        let week_ago = pt.date - Duration::days(7);
        if let Some(earlier) = series.iter().rev().find(|p| p.date <= week_ago) {
            let change = ((pt.mean_ln - earlier.mean_ln).exp() - 1.0) * 100.0;
            if change.abs() < 3.0 {
                reasons.push("It's been steady over the past week.".to_string());
            } else {
                reasons.push(format!(
                    "It has {} {}% over the past week.",
                    if change > 0.0 { "risen" } else { "fallen" },
                    change.abs().round() as i32
                ));
            }
        }
    }

    let jumpy = latest
        .and_then(|pt| pt.usual_cv.map(|u| pt.cv > u * 1.5))
        .unwrap_or(false);
    if jumpy {
        reasons.push("It's swinging more than usual from one morning to the next.".to_string());
    }

    let mut rhr_vals: Vec<i32> = days
        .iter()
        .filter_map(|d| NaiveDate::parse_from_str(&d.date, "%Y-%m-%d").ok().zip(d.resting_hr))
        .filter(|&(_, r)| r > 0)
        .map(|(nd, r)| (nd, r))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|(_, r)| r)
        .collect();
    if rhr_vals.len() >= 24 {
        let rhr_now: Vec<f64> = rhr_vals.drain(..7).map(|v| v as f64).collect();
        let rhr_before: Vec<f64> = rhr_vals.into_iter().take(60).map(|v| v as f64).collect();
        if let (Some(now_m), Some(prev_m)) = (mean_f64(&rhr_now), mean_f64(&rhr_before)) {
            let diff = now_m - prev_m;
            if diff.abs() >= 2.0 {
                reasons.push(format!(
                    "Resting heart rate is {} bpm {} usual.",
                    diff.abs().round() as i32,
                    if diff > 0.0 { "above" } else { "below" }
                ));
            }
        }
    }

    let week_cutoff = (today_date - Duration::days(6)).format("%Y-%m-%d").to_string();
    let month_cutoff = (today_date - Duration::days(27)).format("%Y-%m-%d").to_string();
    let acute: f64 = activities
        .iter()
        .filter(|a| a.start_iso.get(..10).unwrap_or("") >= week_cutoff.as_str())
        .filter_map(|a| a.training_load)
        .sum();
    let chronic: f64 = activities
        .iter()
        .filter(|a| a.start_iso.get(..10).unwrap_or("") >= month_cutoff.as_str())
        .filter_map(|a| a.training_load)
        .sum::<f64>()
        / 4.0;
    if chronic > 0.0 {
        let ratio = acute / chronic;
        if ratio > 1.3 {
            observations.push(format!(
                "This week's training load is {ratio:.1} times the usual week, a big step up."
            ));
        } else if ratio < 0.7 {
            observations.push("This week's training has been lighter than usual.".to_string());
        }
    }

    let resting_up = reasons.iter().any(|r| r.contains("Resting heart rate is") && r.contains("above"));
    let (verdict, advice) = match level {
        Some(HrvLevel::Below) if jumpy || resting_up => (
            "Under strain",
            "Keep the next two or three days easy and give sleep priority, until the average is back in range.",
        ),
        Some(HrvLevel::Below) => (
            "A little low",
            "Go easy today and see where it is tomorrow; one hard session can wait.",
        ),
        Some(HrvLevel::Within) if jumpy => (
            "In range, but jumpy",
            "Train as planned but keep the easy days easy, and watch how it settles.",
        ),
        Some(HrvLevel::Within) => (
            "In balance",
            "The body is handling the training well, so carry on as planned.",
        ),
        Some(HrvLevel::Above) => (
            "Above normal",
            "A good window for a hard session, if the legs agree.",
        ),
        None => (
            "Still learning your normal",
            "Keep wearing the watch at night; after about 60 days there's a normal range to compare with.",
        ),
    };

    let mut lines = vec![
        "Topic: heart rate variability (HRV), measured overnight by the watch. Higher than your normal usually means well recovered.".to_string(),
        format!("Verdict: {verdict}."),
    ];
    lines.extend(reasons);
    if !observations.is_empty() {
        lines.push("Observations:".to_string());
        lines.extend(observations);
    }
    lines.push(format!("Advice: {advice}"));
    Some(lines.join("\n"))
}

pub async fn generate_health_take(
    scope: &str,
    api_key: &str,
    store: &SharedStore,
    config: &AthleteConfig,
    activities: &[ActivityRecord],
    days: &[DayRecord],
    model_settings: &ModelSettings,
    night_date: &str,
    today_date: NaiveDate,
) -> Result<DailyBriefingRecord, String> {
    let resolved = resolve_model(ModelScope::Background, model_settings);
    let facts = match scope {
        "sleep_take" => build_sleep_take_facts(days, today_date)
            .ok_or_else(|| "No sleep data available yet to summarize.".to_string())?,
        "hrv_take" => build_hrv_take_facts(days, activities, today_date)
            .ok_or_else(|| "No HRV data available yet to summarize.".to_string())?,
        other => return Err(format!("Unsupported health take scope: {other}")),
    };

    let name = config.specs.display_name.trim();
    let who = if name.is_empty() { "someone" } else { name };
    #[allow(unused_mut)]
    let mut sys_parts = vec![format!(
        "You are a friendly, sharp coach explaining {who}'s watch data to them like a smart friend would.\nReturn valid JSON matching the schema: headline, body, action_cue.\n- headline: one short, playful line (under 8 words, one relevant emoji) that puts the verdict in your own words.\n- body: 2 short paragraphs (1-2 sentences each, under 85 words total, plain text without markdown lists or bold) covering where things stand and the pattern behind it, using only numbers present in the facts.\n- action_cue: the advice, concisely worded.\nNever invent numbers or medical diagnoses. Never use em dashes (—); use commas or full stops instead."
    )];
    #[cfg(feature = "beta-coach")]
    sys_parts.push(
        "BETA COACH PERSONA DIRECTIVE: Keep every physiological metric 100% accurate while adding dry, deadpan wit."
            .to_string(),
    );

    let safe_model_id = validate_gemini_model_id(&resolved.model_id)?;
    let endpoint = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{safe_model_id}:generateContent"
    );
    let body = json!({
        "systemInstruction": { "parts": [{ "text": sys_parts.join("\n\n") }] },
        "contents": [{ "role": "user", "parts": [{ "text": facts }] }],
        "generationConfig": {
            "temperature": 0.4,
            "maxOutputTokens": 2048,
            "thinkingConfig": { "thinkingLevel": resolved.thinking_level.as_str() },
            "responseMimeType": "application/json",
            "responseSchema": {
                "type": "OBJECT",
                "properties": {
                    "headline": { "type": "STRING" },
                    "body": { "type": "STRING" },
                    "action_cue": { "type": "STRING" }
                },
                "required": ["headline", "body", "action_cue"]
            }
        }
    });

    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(&endpoint)
        .header("x-goog-api-key", api_key)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Network error: {e}"))?;

    if !resp.status().is_success() {
        let code = resp.status();
        if code.as_u16() == 429 {
            return Err("Gemini rate limit reached (HTTP 429). Please wait a moment before trying again.".to_string());
        }
        let text = resp.text().await.unwrap_or_default();
        return Err(format!(
            "Gemini API error ({code}): {}",
            sanitize_gemini_error_body(code.as_u16(), &text)
        ));
    }

    let envelope: Value = resp
        .json()
        .await
        .map_err(|e| format!("Failed to decode Gemini response: {e}"))?;

    if let Some(usage) = envelope.get("usageMetadata") {
        let entry = parse_usage_metadata(
            usage,
            &scope.to_uppercase(),
            &resolved.model_id,
            envelope["candidates"][0]["finishReason"]
                .as_str()
                .unwrap_or("STOP"),
        );
        let _ = store.append_usage_log(&entry);
    }

    let parts = envelope["candidates"][0]["content"]["parts"]
        .as_array()
        .ok_or_else(|| "Gemini returned no candidate parts.".to_string())?;
    let raw_text = parts
        .iter()
        .filter(|p| p["thought"].as_bool() != Some(true))
        .filter_map(|p| p["text"].as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())
        .ok_or_else(|| "Gemini returned empty text.".to_string())?;

    let mut clean = raw_text.trim();
    if let Some(rest) = clean.strip_prefix("```json") {
        clean = rest.trim();
    } else if let Some(rest) = clean.strip_prefix("```") {
        clean = rest.trim();
    }
    if let Some(rest) = clean.strip_suffix("```") {
        clean = rest.trim();
    }

    let parsed: Value = serde_json::from_str(clean)
        .map_err(|e| format!("Failed to parse structured health take JSON: {e}"))?;

    let default_head = if scope == "sleep_take" { "Your sleep" } else { "Your HRV" };
    let headline = without_dashes(parsed["headline"].as_str().unwrap_or(default_head).trim());
    let body_text = without_dashes(parsed["body"].as_str().unwrap_or("").trim());
    let action_cue = without_dashes(parsed["action_cue"].as_str().unwrap_or("").trim());

    let now_iso = Utc::now().to_rfc3339();
    Ok(DailyBriefingRecord {
        date: night_date.to_string(),
        headline,
        body: body_text,
        action_cue,
        model_id: resolved.model_id,
        thinking_level: resolved.thinking_level.as_str().to_string(),
        had_sleep: scope == "sleep_take",
        generated_at: now_iso.clone(),
        updated_at: Some(now_iso),
    })
}

pub const HISTORICAL_ACTIVITY_THRESHOLD_SECS: i64 = 7 * 86_400;
pub const CONTEMPORANEOUS_PEER_WINDOW_DAYS: i64 = 90;

pub const ACTIVITY_TAKE_INSTRUCTIONS: &str = "\
You are a warm, witty sports buddy writing a quick take on one of the user's workouts.\n\
Return valid JSON matching the schema: headline, body, action_cue.\n\
- headline: one short line (under 8 words, one emoji that fits the sport).\n\
- body: two short paragraphs (under 80 words total, plain text without markdown or quotes) covering how the session went using the judgement lines and recovery context.\n\
- action_cue: one concise next-step cue respecting the supplied guardrails.\n\
Every sentence says something new. Use at most two numbers from the facts. Call the sport by its name in the facts. Never invent anything. No medical advice. Never use em dashes (—).";

pub const HISTORICAL_ACTIVITY_TAKE_INSTRUCTIONS: &str = "\
You are a warm, witty sports buddy writing a retrospective review of a past workout from the athlete's archive.\n\
Return valid JSON matching the schema: headline, body, action_cue.\n\
- headline: one short retrospective line (under 8 words, one emoji that fits the sport).\n\
- body: two short paragraphs (under 80 words total, plain text without markdown or quotes) analyzing execution, pacing, heart rate, and any contemporaneous baseline (if supplied) or Garmin notes from that day.\n\
- action_cue: a brief retrospective takeaway about what that historical session showed rather than what to do tomorrow.\n\
Strictly forbidden: never reference today's fitness, today's readiness or training plan, current injuries or rehab, current shoe caps or rotation rules, and never tell the athlete to rest tomorrow or prescribe a next session.\n\
Every sentence says something new. Use at most two numbers from the facts. Call the sport by its name in the facts. Never invent anything. No medical advice. Never use em dashes (—).";

pub fn is_historical_activity(activity_start: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    (now - activity_start).num_seconds() > HISTORICAL_ACTIVITY_THRESHOLD_SECS
}

fn activity_sport_bucket(type_key: &str) -> &'static str {
    let lower = type_key.trim().to_ascii_lowercase();
    if lower.contains("run") {
        "running"
    } else if lower.contains("cycl") || lower.contains("bik") {
        "cycling"
    } else if lower.contains("walk") {
        "walking"
    } else if lower.contains("hik") {
        "hiking"
    } else if lower.contains("swim") {
        "swimming"
    } else if lower.contains("strength") || lower.contains("gym") {
        "strength"
    } else {
        "other"
    }
}

fn is_pace_sport(type_key: &str) -> bool {
    matches!(
        activity_sport_bucket(type_key),
        "running" | "walking" | "hiking"
    )
}

pub fn contemporaneous_activity_peers<'a>(
    activity: &ActivityRecord,
    all_activities: &'a [ActivityRecord],
) -> Vec<&'a ActivityRecord> {
    let Some(activity_start) = parse_iso(&activity.start_iso) else {
        return Vec::new();
    };
    let window_start = activity_start - Duration::days(CONTEMPORANEOUS_PEER_WINDOW_DAYS);
    let bucket = activity_sport_bucket(&activity.type_key);

    let mut peers: Vec<(DateTime<Utc>, &'a ActivityRecord)> = all_activities
        .iter()
        .filter_map(|candidate| {
            if candidate.garmin_id == activity.garmin_id {
                return None;
            }
            if activity_sport_bucket(&candidate.type_key) != bucket {
                return None;
            }
            let dt = parse_iso(&candidate.start_iso)?;
            if dt >= window_start && dt < activity_start {
                Some((dt, candidate))
            } else {
                None
            }
        })
        .collect();

    peers.sort_by(|a, b| b.0.cmp(&a.0));
    peers.into_iter().take(10).map(|(_, act)| act).collect()
}

pub fn build_take_system_instruction(
    store: &SharedStore,
    config: &AthleteConfig,
    activities: &[ActivityRecord],
    readiness: Option<&ReadinessState>,
    is_historical_activity: bool,
) -> String {
    let name = config.specs.display_name.trim();
    if is_historical_activity {
        let greeting = if name.is_empty() {
            "You are a personal training assistant inside 1Hz reviewing an archived workout. Use metric units (km, min/km, bpm, kg)."
                .to_string()
        } else {
            format!(
                "You are {name}'s training assistant inside 1Hz reviewing an archived workout. Address the athlete as {name} and use metric units (km, min/km, bpm, kg)."
            )
        };
        return format!(
            "{greeting}\n\
            Archival review rules:\n\
            - Review this historical workout strictly on its own day's telemetry, Garmin notes, and contemporaneous baseline (if supplied).\n\
            - Strictly forbidden: never reference today's fitness, readiness_state.json, plan.json, RECENT SYNCED ACTIVITIES, COACH_PROFILE.md, TRAINING_PLAN.md, current injuries or rehab protocols, or current shoe rotation caps, and never tell the athlete to rest tomorrow or prescribe a future session.\n\
            - Distinguish measured observations from uncertainty. Do not invent diagnoses, causal physiological claims, or numbers not present in the facts.\n\
            - Never use em dashes (—). Keep output concise and return valid JSON matching the schema: headline, body, action_cue."
        );
    }

    let greeting = if name.is_empty() {
        "You are a personal training-planning assistant inside 1Hz. Use metric units (km, min/km, bpm, kg)."
            .to_string()
    } else {
        format!(
            "You are {name}'s training-planning assistant inside 1Hz. Address the athlete as {name} and use metric units (km, min/km, bpm, kg)."
        )
    };

    let mut sections = vec![
        format!(
            "{greeting}\n\
            Authoritative rules:\n\
            - Follow the configured athlete guardrails and any live COACH_PROFILE.md, TRAINING_PLAN.md, and plan.json constraints below.\n\
            - Never override an authoritative gatekeeper hard block or running prohibition.\n\
            - Distinguish measured observations, configured rules, and uncertainty. Do not invent diagnoses or numbers not present in the facts.\n\
            - Never use em dashes (—). Keep output concise and return valid JSON matching the schema: headline, body, action_cue."
        ),
        format!(
            "=== ATHLETE CONFIG (athlete_config.json) ===\n{}",
            config.static_prompt_summary()
        ),
    ];

    if let Ok(Some(profile_md)) = store.read_text("COACH_PROFILE.md") {
        let trimmed = profile_md.trim();
        if !trimmed.is_empty() {
            sections.push(format!("=== COACH_PROFILE.md ===\n{trimmed}"));
        }
    }
    if let Ok(Some(plan_md)) = store.read_text("TRAINING_PLAN.md") {
        let trimmed = plan_md.trim();
        if !trimmed.is_empty() {
            sections.push(format!("=== TRAINING_PLAN.md ===\n{trimmed}"));
        }
    }
    if let Ok(Some(plan)) = store.read_json::<PlanFile>("plan.json") {
        let session_lines: Vec<String> = plan
            .sessions
            .iter()
            .take(6)
            .map(|s| {
                format!(
                    "- {}: {:?} | dur {:.0}-{:.0} min | dist {:.1}-{:.1} km | HR <{} bpm | shoes: {}",
                    s.date,
                    s.session_type,
                    s.target.duration_min[0],
                    s.target.duration_min[1],
                    s.target.distance_km[0],
                    s.target.distance_km[1],
                    s.hr_cap_bpm,
                    s.shoe_constraints.join(", ")
                )
            })
            .collect();
        sections.push(format!(
            "=== plan.json ===\nstatus={:?} covers={}..{} phase={} max_weekly_km={:.1} max_single_run_km={:.1} min_hours_between_runs={:.1}\n{}",
            plan.status,
            plan.covers.from,
            plan.covers.to,
            plan.envelope.mesocycle_phase,
            plan.envelope.max_weekly_km,
            plan.envelope.max_single_run_km,
            plan.envelope.min_hours_between_runs,
            session_lines.join("\n")
        ));
    }

    if !activities.is_empty() {
        let mut sorted: Vec<&ActivityRecord> = activities.iter().collect();
        sorted.sort_by(|a, b| b.start_iso.cmp(&a.start_iso));
        let recent_lines: Vec<String> = sorted
            .into_iter()
            .take(5)
            .map(|a| {
                let date = a.start_iso.get(..10).unwrap_or(a.start_iso.as_str());
                let km = a.distance_km();
                let dur = if a.moving_duration_sec > 0.0 {
                    a.moving_duration_sec
                } else {
                    a.duration_sec
                };
                let hr = a
                    .average_hr
                    .map(|h| format!(", avg HR {} bpm", h.round() as i32))
                    .unwrap_or_default();
                let shoe = a
                    .shoe_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| format!(", shoe {s}"))
                    .unwrap_or_default();
                format!(
                    "- {date} ({}) {:.2} km in {}{hr}{shoe}",
                    a.type_key,
                    km,
                    format_duration(dur)
                )
            })
            .collect();
        sections.push(format!(
            "=== RECENT SYNCED ACTIVITIES (LAST 5) ===\n{}",
            recent_lines.join("\n")
        ));
    }

    let resolved_readiness = readiness.cloned().or_else(|| {
        store
            .read_json::<ReadinessState>("readiness_state.json")
            .ok()
            .flatten()
    });
    if let Some(r) = resolved_readiness {
        let status_label = if r.gatekeeper.run_permitted {
            "RUN_PERMITTED"
        } else {
            "REST / HARD BLOCKED"
        };
        let blocks = if r.gatekeeper.hard_blocks.is_empty() {
            "none".to_string()
        } else {
            r.gatekeeper.hard_blocks.join("; ")
        };
        sections.push(format!(
            "=== LIVE READINESS & GATEKEEPER (readiness_state.json) ===\ndate={} status={} decision={} hr_ceiling={} bpm hard_blocks={}",
            r.date, status_label, r.prescription_summary.decision, r.prescription_summary.hr_ceiling_bpm, blocks
        ));
    }

    sections.join("\n\n")
}

pub fn build_activity_take_facts(
    activity: &ActivityRecord,
    all_activities: &[ActivityRecord],
    morning: Option<&DayRecord>,
    config: &AthleteConfig,
    readiness: Option<&ReadinessState>,
    now: DateTime<Utc>,
) -> String {
    let activity_start = parse_iso(&activity.start_iso).unwrap_or(now);
    let historical = is_historical_activity(activity_start, now);
    let mut lines: Vec<String> = Vec::new();

    if historical {
        lines.push(format!(
            "Archival review: this workout occurred on {} (more than 7 days ago). Review it strictly in its historical context.",
            activity_start.format("%B %-d, %Y")
        ));
    }

    let sport_label = activity.type_key.replace('_', " ");
    let title_suffix = if activity.name.trim().is_empty() {
        String::new()
    } else {
        format!(", named \"{}\"", activity.name.trim())
    };
    lines.push(format!(
        "Workout: {} on {}{title_suffix}",
        sport_label,
        activity_start.format("%A, %B %-d %H:%M")
    ));

    let distance_km = activity.distance_km();
    let sport_family = classify_sport_family(&activity.type_key);
    let pace_like = is_pace_sport(&activity.type_key);
    let moving_sec = if activity.moving_duration_sec > 0.0 {
        activity.moving_duration_sec
    } else {
        activity.duration_sec
    };
    if sport_family == SportFamily::Swimming && activity.distance_m > 10.0 {
        lines.push(format!("Distance: {:.0} m", activity.distance_m));
    } else if distance_km > 0.05 {
        lines.push(format!("Distance: {distance_km:.2} km"));
    }
    lines.push(format!(
        "Moving time: {} (elapsed {})",
        format_duration(moving_sec),
        format_duration(activity.duration_sec)
    ));
    if sport_family == SportFamily::Swimming && activity.distance_m > 20.0 && moving_sec > 0.0 {
        let sec_per_100m = moving_sec / (activity.distance_m / 100.0);
        lines.push(format!("Average swim pace: {}", format_swim_pace(sec_per_100m)));
    } else if sport_family == SportFamily::Cycling && distance_km > 0.1 && moving_sec > 0.0 {
        let avg_kmh = distance_km / (moving_sec / 3600.0);
        lines.push(format!("Average speed: {avg_kmh:.1} km/h"));
    } else if pace_like && distance_km > 0.1 && moving_sec > 0.0 {
        let sec_per_km = (moving_sec / distance_km).round() as i32;
        lines.push(format!(
            "Average pace: {}/km",
            AthleteConfig::format_pace(sec_per_km)
        ));
    }
    if activity.elevation_gain_m > 0.0 && sport_family != SportFamily::Swimming {
        lines.push(format!("Climb: {:.0} m", activity.elevation_gain_m));
    }
    if let Some(hr) = activity.average_hr {
        let max_hr = activity.max_hr.unwrap_or(hr);
        lines.push(format!(
            "Heart rate: average {} bpm, max {} bpm",
            hr.round() as i32,
            max_hr.round() as i32
        ));
    }
    if pace_like {
        if let Some(cadence) = activity.cadence_spm {
            lines.push(format!("Cadence: {} spm", cadence.round() as i32));
        }
    } else if sport_family == SportFamily::Cycling {
        if let Some(cadence) = activity.cadence_spm {
            lines.push(format!("Cadence: {} rpm", cadence.round() as i32));
        }
    }
    if let Some(load) = activity.training_load {
        lines.push(format!("Training load: {:.0}", load));
    }
    if let Some(notes) = activity.normalized_notes() {
        lines.push(format!("Athlete Garmin Connect notes: {notes}"));
    }

    let peers = contemporaneous_activity_peers(activity, all_activities);
    if peers.len() >= 3 {
        let avg_dist_km = peers.iter().map(|p| p.distance_km()).sum::<f64>() / peers.len() as f64;
        let peer_secs: Vec<f64> = peers
            .iter()
            .map(|p| {
                if p.moving_duration_sec > 0.0 {
                    p.moving_duration_sec
                } else {
                    p.duration_sec
                }
            })
            .collect();
        let avg_sec = peer_secs.iter().sum::<f64>() / peers.len() as f64;
        let peer_paces: Vec<f64> = peers
            .iter()
            .filter_map(|p| {
                let km = p.distance_km();
                let dur = if p.moving_duration_sec > 0.0 {
                    p.moving_duration_sec
                } else {
                    p.duration_sec
                };
                if km > 0.1 && dur > 0.0 {
                    Some(dur / km)
                } else {
                    None
                }
            })
            .collect();
        let peer_hrs: Vec<f64> = peers.iter().filter_map(|p| p.average_hr).collect();

        let mut avg_line = if distance_km > 0.05 {
            format!(
                "Their previous {} {} sessions averaged {avg_dist_km:.2} km",
                peers.len(),
                sport_label
            )
        } else {
            format!(
                "Their previous {} {} sessions averaged {}",
                peers.len(),
                sport_label,
                format_duration(avg_sec)
            )
        };
        if pace_like && !peer_paces.is_empty() {
            let mean_pace = (peer_paces.iter().sum::<f64>() / peer_paces.len() as f64).round() as i32;
            avg_line.push_str(&format!(" at {}/km", AthleteConfig::format_pace(mean_pace)));
        }
        if !peer_hrs.is_empty() {
            let mean_hr = (peer_hrs.iter().sum::<f64>() / peer_hrs.len() as f64).round() as i32;
            avg_line.push_str(&format!(", average heart rate {mean_hr} bpm"));
        }
        lines.push(format!("{avg_line}."));

        let mut effort_parts: Vec<String> = Vec::new();
        if pace_like && distance_km > 0.1 && moving_sec > 0.0 && !peer_paces.is_empty() {
            let act_pace = moving_sec / distance_km;
            let mean_pace = peer_paces.iter().sum::<f64>() / peer_paces.len() as f64;
            let diff = (act_pace - mean_pace).round() as i32;
            if diff.abs() < 8 {
                effort_parts.push("about their usual pace".to_string());
            } else if diff < 0 {
                effort_parts.push(format!("{} s/km faster than their usual pace", -diff));
            } else {
                effort_parts.push(format!("{diff} s/km slower than their usual pace"));
            }
        }
        if let Some(hr) = activity.average_hr {
            if !peer_hrs.is_empty() {
                let mean_hr = peer_hrs.iter().sum::<f64>() / peer_hrs.len() as f64;
                let diff = (hr - mean_hr).round() as i32;
                if diff.abs() < 4 {
                    effort_parts.push("at their usual heart rate".to_string());
                } else if diff > 0 {
                    effort_parts.push(format!("at a heart rate {diff} bpm above their usual"));
                } else {
                    effort_parts.push(format!("at a heart rate {} bpm below their usual", -diff));
                }
            }
        }
        let ratio = moving_sec / avg_sec.max(1.0);
        if ratio > 1.3 {
            effort_parts.push("longer than usual".to_string());
        } else if ratio < 0.7 {
            effort_parts.push("shorter than usual".to_string());
        }
        if !effort_parts.is_empty() {
            lines.push(format!(
                "Effort compared with usual: {}.",
                effort_parts.join(", ")
            ));
        }
    }

    if let Some(day) = morning {
        let mut parts: Vec<String> = Vec::new();
        if let Some(s) = day.sleep_seconds.or(day.sleep_duration_sec).filter(|&v| v > 0) {
            let score_suffix = day
                .sleep_score
                .map(|sc| format!(" (sleep score {sc})"))
                .unwrap_or_default();
            parts.push(format!(
                "slept {}{score_suffix}",
                format_hours_minutes_text(s)
            ));
        }
        if let Some(hrv) = day.hrv_last_night {
            let status_suffix = day
                .hrv_status
                .as_deref()
                .map(|st| format!(", status {}", st.to_lowercase()))
                .unwrap_or_default();
            parts.push(format!("overnight HRV {hrv} ms{status_suffix}"));
        }
        if let Some(bb) = day.body_battery_high {
            parts.push(format!("energy level (0 to 100) peaked at {bb}"));
        }
        if let Some(rhr) = day.resting_hr {
            parts.push(format!("resting heart rate {rhr}"));
        }
        if !parts.is_empty() {
            lines.push(format!("That day: {}.", parts.join("; ")));
        }
    }

    if !historical {
        let load = activity.training_load.unwrap_or(0.0);
        let next = if load >= 120.0 || moving_sec >= 5400.0 {
            "That was a big session: make the next day easy or a rest day."
        } else if load >= 60.0 || moving_sec >= 3000.0 {
            "A solid workout: an easy day next lets it sink in."
        } else if load > 0.0 {
            "Light enough that a normal training day can follow."
        } else {
            "Keep the next session easy if the legs feel heavy."
        };
        lines.push(format!("Suggestion for what's next: {next}"));

        let seven_ago = now - Duration::days(7);
        let rolling_7d_km: f64 = all_activities
            .iter()
            .filter(|a| {
                activity_sport_bucket(&a.type_key) == "running"
                    && parse_iso(&a.start_iso).map_or(false, |dt| dt >= seven_ago && dt <= now)
            })
            .map(|a| a.distance_km())
            .sum();
        let mut gate_line = format!(
            "Local athlete constraint check: rolling 7-day running volume {rolling_7d_km:.2} km"
        );
        if let Some(ceiling) = config.medical.easy_hr_ceiling_bpm.or(config.specs.vt1_ceiling_bpm) {
            gate_line.push_str(&format!(", easy HR ceiling {ceiling} bpm"));
        }
        if let Some(r) = readiness {
            gate_line.push_str(&format!(
                ", live readiness={} (HR ceiling {} bpm)",
                r.prescription_summary.decision, r.prescription_summary.hr_ceiling_bpm
            ));
        }
        lines.push(format!("{gate_line}."));
    }

    lines.push(format!(
        "The sport is {}. Call it exactly that.",
        sport_label.to_lowercase()
    ));
    lines.join("\n")
}

#[allow(clippy::too_many_arguments)]
pub async fn generate_activity_take(
    api_key: &str,
    store: &SharedStore,
    config: &AthleteConfig,
    activity: &ActivityRecord,
    all_activities: &[ActivityRecord],
    morning: Option<&DayRecord>,
    readiness: Option<&ReadinessState>,
    model_settings: &ModelSettings,
    now: DateTime<Utc>,
) -> Result<DailyBriefingRecord, String> {
    let resolved = resolve_model(ModelScope::Background, model_settings);
    let activity_start = parse_iso(&activity.start_iso).unwrap_or(now);
    let historical = is_historical_activity(activity_start, now);
    let sys_instruction = build_take_system_instruction(
        store,
        config,
        all_activities,
        readiness,
        historical,
    );
    let card_instructions = if historical {
        HISTORICAL_ACTIVITY_TAKE_INSTRUCTIONS
    } else {
        ACTIVITY_TAKE_INSTRUCTIONS
    };
    let facts = build_activity_take_facts(
        activity,
        all_activities,
        morning,
        config,
        readiness,
        now,
    );

    #[allow(unused_mut)]
    let mut sys_parts = vec![sys_instruction, card_instructions.to_string()];
    #[cfg(feature = "beta-coach")]
    sys_parts.push(
        "BETA COACH PERSONA DIRECTIVE: Keep every physiological metric 100% accurate while adding dry, deadpan wit."
            .to_string(),
    );

    let safe_model_id = validate_gemini_model_id(&resolved.model_id)?;
    let endpoint = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{safe_model_id}:generateContent"
    );
    let body = json!({
        "systemInstruction": { "parts": [{ "text": sys_parts.join("\n\n") }] },
        "contents": [{ "role": "user", "parts": [{ "text": facts }] }],
        "generationConfig": {
            "temperature": 0.4,
            "maxOutputTokens": 2048,
            "thinkingConfig": { "thinkingLevel": resolved.thinking_level.as_str() },
            "responseMimeType": "application/json",
            "responseSchema": {
                "type": "OBJECT",
                "properties": {
                    "headline": { "type": "STRING" },
                    "body": { "type": "STRING" },
                    "action_cue": { "type": "STRING" }
                },
                "required": ["headline", "body", "action_cue"]
            }
        }
    });

    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(&endpoint)
        .header("x-goog-api-key", api_key)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Network error: {e}"))?;

    if !resp.status().is_success() {
        let code = resp.status();
        if code.as_u16() == 429 {
            return Err("Gemini rate limit reached (HTTP 429). Please wait a moment before trying again.".to_string());
        }
        let text = resp.text().await.unwrap_or_default();
        return Err(format!(
            "Gemini API error ({code}): {}",
            sanitize_gemini_error_body(code.as_u16(), &text)
        ));
    }

    let envelope: Value = resp
        .json()
        .await
        .map_err(|e| format!("Failed to decode Gemini response: {e}"))?;

    if let Some(usage) = envelope.get("usageMetadata") {
        let entry = parse_usage_metadata(
            usage,
            "TAKE",
            &resolved.model_id,
            envelope["candidates"][0]["finishReason"]
                .as_str()
                .unwrap_or("STOP"),
        );
        let _ = store.append_usage_log(&entry);
    }

    let parts = envelope["candidates"][0]["content"]["parts"]
        .as_array()
        .ok_or_else(|| "Gemini returned no candidate parts.".to_string())?;
    let raw_text = parts
        .iter()
        .filter(|p| p["thought"].as_bool() != Some(true))
        .filter_map(|p| p["text"].as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())
        .ok_or_else(|| "Gemini returned empty text.".to_string())?;

    let mut clean = raw_text.trim();
    if let Some(rest) = clean.strip_prefix("```json") {
        clean = rest.trim();
    } else if let Some(rest) = clean.strip_prefix("```") {
        clean = rest.trim();
    }
    if let Some(rest) = clean.strip_suffix("```") {
        clean = rest.trim();
    }

    let parsed: Value = serde_json::from_str(clean)
        .map_err(|e| format!("Failed to parse structured activity take JSON: {e}"))?;

    let headline = without_dashes(parsed["headline"].as_str().unwrap_or("Workout take").trim());
    let body_text = without_dashes(parsed["body"].as_str().unwrap_or("").trim());
    let action_cue = without_dashes(parsed["action_cue"].as_str().unwrap_or("").trim());

    let now_iso = Utc::now().to_rfc3339();
    Ok(DailyBriefingRecord {
        date: activity.garmin_id.to_string(),
        headline,
        body: body_text,
        action_cue,
        model_id: resolved.model_id,
        thinking_level: resolved.thinking_level.as_str().to_string(),
        had_sleep: morning
            .and_then(|d| d.sleep_seconds.or(d.sleep_duration_sec))
            .map_or(false, |s| s > 0),
        generated_at: now_iso.clone(),
        updated_at: Some(now_iso),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_activity(id: i64, start_iso: &str, load: f64) -> ActivityRecord {
        ActivityRecord {
            garmin_id: id,
            name: format!("Run {id}"),
            type_key: "running".to_string(),
            start_iso: start_iso.to_string(),
            distance_m: 10_000.0,
            duration_sec: 3600.0,
            moving_duration_sec: 3600.0,
            elevation_gain_m: 25.0,
            average_hr: Some(140.0),
            max_hr: Some(165.0),
            cadence_spm: Some(176.0),
            training_load: Some(load),
            average_power_w: Some(290.0),
            shoe_name: None,
            gear_uuid: None,
            is_hyrox: None,
            post_run_context: None,
            fit_temp_source: None,
            garmin_notes: None,
            is_pr: None,
            start_latitude: None,
            start_longitude: None,
        }
    }

    #[test]
    fn static_instruction_is_byte_stable_while_volatile_and_tool_include_fitness() {
        let dir = std::env::temp_dir().join(format!("splits_coach_trends_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = SharedStore::new(Some(dir.clone())).unwrap();
        let mut config = AthleteConfig::default();
        config.specs.display_name = "Test Athlete".to_string();
        config.specs.max_hr = Some(182);
        config.specs.resting_hr_baseline = Some(54);
        store.save_athlete_config(&config).unwrap();

        let day1 = DateTime::parse_from_rfc3339("2026-06-09T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let day2 = DateTime::parse_from_rfc3339("2026-06-10T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let a1 = sample_activity(1, "2026-06-09T07:30:00", 80.0);
        let a2 = sample_activity(2, "2026-06-10T07:30:00", 120.0);

        let static_before = build_static_system_instruction(&store, &config, None);
        let volatile_before = build_volatile_turn_context(
            &store,
            &config,
            &[a1.clone()],
            &[],
            &[],
            None,
            None,
            false,
            day1,
        );
        let static_after = build_static_system_instruction(&store, &config, None);
        let volatile_after = build_volatile_turn_context(
            &store,
            &config,
            &[a1.clone(), a2.clone()],
            &[],
            &[],
            None,
            None,
            true,
            day2,
        );

        assert_eq!(static_before, static_after);
        assert!(!static_before.contains("=== FITNESS & EFFICIENCY ==="));
        assert!(volatile_before.contains("=== FITNESS & EFFICIENCY ==="));
        assert!(volatile_after.contains("=== FITNESS & EFFICIENCY ==="));
        assert!(volatile_after.contains("Fitness CTL"));
        assert!(volatile_after.contains("Running Pace EF"));
        assert_ne!(volatile_before, volatile_after);

        let payload = build_training_summary_tool_payload(&store, None, &[a1, a2], &[], day2);
        assert!(payload["fitness_and_efficiency"]["current"]["ctl"].as_f64().is_some());
        assert!(payload["fitness_and_efficiency"]["current"]["form_band"].as_str().is_some());
        assert_eq!(
            payload["fitness_and_efficiency"]["efficiency_by_sport"]["running"]["points"]
                .as_array()
                .map(|v| v.len()),
            Some(2)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn static_instruction_is_byte_stable_while_volatile_and_tool_surface_gear() {
        let dir = std::env::temp_dir().join(format!("splits_coach_gear_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = SharedStore::new(Some(dir.clone())).unwrap();
        let mut config = AthleteConfig::default();
        config.specs.display_name = "Test Athlete".to_string();
        store.save_athlete_config(&config).unwrap();

        let now = DateTime::parse_from_rfc3339("2026-12-04T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let static_before = build_static_system_instruction(&store, &config, None);

        let active_uuid = "11111111-2222-3333-4444-555555555555";
        let pending_uuid = "99999999-aaaa-bbbb-cccc-111111111111";
        let retired_uuid = "00000000-0000-0000-0000-000000000001";
        let mut items = HashMap::new();
        items.insert(
            active_uuid.to_string(),
            GearItem {
                garmin: Some(GearGarminMeta {
                    name: Some("Superblast 3".to_string()),
                    brand: Some("ASICS".to_string()),
                    model: Some("Superblast 3".to_string()),
                    gear_type: Some("Shoes".to_string()),
                    status: Some("ACTIVE".to_string()),
                    distance_used_m: Some(550_000.0),
                    activities_linked: Some(40),
                    max_usage_distance_m: Some(600_000.0),
                    first_use: None,
                    retrieved_at: Some("2026-12-01T00:00:00Z".to_string()),
                }),
                alias: Some("Superblast 3".to_string()),
                notes: None,
                eligibility: Some(GearEligibility::Simple("eligible".to_string())),
                pending_naming: None,
                retirement_threshold_km: Some(600.0),
                initial_km: Some(0.0),
                gate_reason: None,
            },
        );
        items.insert(
            pending_uuid.to_string(),
            GearItem {
                garmin: None,
                alias: Some("Unlabeled Garmin Shoe (99999999)".to_string()),
                notes: None,
                eligibility: Some(GearEligibility::Simple("gated".to_string())),
                pending_naming: Some(true),
                retirement_threshold_km: Some(600.0),
                initial_km: Some(0.0),
                gate_reason: None,
            },
        );
        items.insert(
            retired_uuid.to_string(),
            GearItem {
                garmin: None,
                alias: Some("Retired Pair".to_string()),
                notes: None,
                eligibility: Some(GearEligibility::Simple("retired".to_string())),
                pending_naming: None,
                retirement_threshold_km: Some(600.0),
                initial_km: Some(0.0),
                gate_reason: None,
            },
        );
        let inv = GearInventoryFile {
            version: 1,
            revision: 1,
            updated_at: now.to_rfc3339(),
            updated_by: "test".to_string(),
            items,
            pending: vec![GearPendingItem {
                uuid: pending_uuid.to_string(),
                first_seen_activity_id: 99,
                first_seen_date: "2026-12-03".to_string(),
                asked: false,
            }],
        };
        store.write_json_atomic("gear_inventory.json", &inv).unwrap();

        let static_after = build_static_system_instruction(&store, &config, None);
        assert_eq!(static_before, static_after);
        assert!(!static_before.contains("=== GEAR & SHOE WEAR ==="));

        let volatile = build_volatile_turn_context(
            &store,
            &config,
            &[sample_activity(1, "2026-12-03T07:30:00Z", 80.0)],
            &[],
            &[],
            None,
            None,
            false,
            now,
        );
        assert!(volatile.contains("=== GEAR & SHOE WEAR ==="));
        assert!(volatile.contains("Superblast 3"));
        assert!(volatile.contains("RETIRE_SOON"));
        assert!(!volatile.contains("DEGRADING"));
        assert!(!volatile.contains("WEAR ALERT"));
        assert!(volatile.contains("Pending unnamed gear: 1"));
        assert!(volatile.contains("99999999"));
        assert!(!volatile.contains("Retired Pair"));

        let mut proposals = Vec::new();
        let mut cal_proposals = Vec::new();
        let tool_active = execute_tool(
            "get_gear_forensics",
            &json!({ "include_retired": false }),
            &store,
            None,
            &[],
            &[],
            &mut proposals,
            &mut cal_proposals,
        );
        assert_eq!(tool_active["shoes"].as_array().map(|a| a.len()), Some(1));
        assert_eq!(tool_active["shoes"][0]["name"], "Superblast 3");
        assert!(tool_active["shoes"][0].get("biomechanics").is_none());

        let tool_all = execute_tool(
            "get_gear_forensics",
            &json!({ "include_retired": true }),
            &store,
            None,
            &[],
            &[],
            &mut proposals,
            &mut cal_proposals,
        );
        assert_eq!(tool_all["shoes"].as_array().map(|a| a.len()), Some(3));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
