use crate::models::{
    AthleteConfig, CrossTrainingModality, GearInventoryFile, PlanFile, PlanSession, RunTypology,
    RunnerConfig,
};
use crate::readiness;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

pub const FIT_EPOCH_OFFSET_SECS: i64 = 631_065_600;
pub const FIT_USB_HELPER_NOTE: &str =
    "Copy to GARMIN/NEWFILES/ over USB — Garmin Connect does not import workout .FIT files.";

const FIT_CRC_TABLE: [u16; 16] = [
    0x0000, 0xCC01, 0xD801, 0x1400, 0xF001, 0x3C00, 0x2800, 0xE401, 0xA001, 0x6C00, 0x7800, 0xB401,
    0x5000, 0x9C01, 0x8801, 0x4400,
];

/// Official Garmin FIT SDK 4-bit nibble CRC-16 checksum.
pub fn fit_crc16(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &byte in bytes {
        let tmp = FIT_CRC_TABLE[(crc & 0x0F) as usize];
        crc = (crc >> 4) & 0x0FFF;
        crc = crc ^ tmp ^ FIT_CRC_TABLE[(byte & 0x0F) as usize];

        let tmp = FIT_CRC_TABLE[(crc & 0x0F) as usize];
        crc = (crc >> 4) & 0x0FFF;
        crc = crc ^ tmp ^ FIT_CRC_TABLE[((byte >> 4) & 0x0F) as usize];
    }
    crc
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FitWorkoutSport {
    Generic = 0,
    Running = 1,
    Cycling = 2,
    Swimming = 5,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FitWorkoutSubSport {
    Generic = 0,
    Trail = 3,
    IndoorCycling = 6,
    LapSwimming = 17,
    StrengthTraining = 20,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FitWorkoutDurationType {
    Time = 0,
    Distance = 1,
    Open = 5,
    RepeatUntilStepsCmplt = 6,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FitWorkoutTargetType {
    Speed = 0,
    HeartRate = 1,
    Open = 2,
    Invalid = 0xFF,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FitWorkoutIntensity {
    Active = 0,
    Rest = 1,
    Warmup = 2,
    Cooldown = 3,
    Recovery = 4,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkoutStepSpec {
    pub name: String,
    pub duration_type: FitWorkoutDurationType,
    pub duration_value: u32,
    pub target_type: FitWorkoutTargetType,
    pub target_value: u32,
    pub custom_target_low: u32,
    pub custom_target_high: u32,
    pub intensity: FitWorkoutIntensity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredWorkout {
    pub name: String,
    pub sport: FitWorkoutSport,
    pub sub_sport: FitWorkoutSubSport,
    pub capabilities: u32,
    pub steps: Vec<WorkoutStepSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFitFileId {
    pub file_type: u8,
    pub manufacturer: u16,
    pub product: u16,
    pub serial_number: u32,
    pub time_created_raw: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFitWorkoutHeader {
    pub sport: u8,
    pub sub_sport: u8,
    pub capabilities: u32,
    pub num_valid_steps: u16,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFitWorkoutStep {
    pub message_index: u16,
    pub name: String,
    pub duration_type: u8,
    pub duration_value: u32,
    pub target_type: u8,
    pub target_value: u32,
    pub custom_target_low: u32,
    pub custom_target_high: u32,
    pub intensity: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFitWorkout {
    pub header_size: u8,
    pub protocol_version: u8,
    pub profile_version: u16,
    pub data_size: u32,
    pub header_crc: u16,
    pub computed_header_crc: u16,
    pub file_crc: u16,
    pub computed_file_crc: u16,
    pub file_id: DecodedFitFileId,
    pub workout: DecodedFitWorkoutHeader,
    pub steps: Vec<DecodedFitWorkoutStep>,
}

// MARK: - Filenames & Slugs

pub fn slug_from_text(text: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if ch.is_alphanumeric() {
            // Simple ASCII-safe folding for common Latin accents
            let mapped = fold_accent_char(ch);
            for mc in mapped.chars() {
                if mc.is_ascii_alphanumeric() {
                    out.push(mc.to_ascii_lowercase());
                    last_dash = false;
                }
            }
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "workout".to_string()
    } else {
        trimmed.chars().take(48).collect::<String>().trim_matches('-').to_string()
    }
}

fn fold_accent_char(ch: char) -> &'static str {
    match ch {
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' => "a",
        'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => "e",
        'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => "i",
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' => "o",
        'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => "u",
        'ñ' | 'Ñ' => "n",
        'ç' | 'Ç' => "c",
        _ => "",
    }
}

pub fn ics_filename(session: &PlanSession) -> String {
    format!("{}_{}.ics", session.date, slug_from_text(&session.resolved_title()))
}

pub fn fit_filename(session: &PlanSession) -> String {
    format!("{}_{}.fit", session.date, slug_from_text(&session.resolved_title()))
}

pub fn plan_ics_filename(plan: &PlanFile, today_str: &str) -> String {
    let date_part = if today_str.trim().is_empty() {
        plan.covers.from.as_str()
    } else {
        today_str.trim()
    };
    format!("Splits-Coach_Plan_{date_part}.ics")
}

// MARK: - RFC 5545 .ICS Calendar Export

pub fn export_session_ics(
    session: &PlanSession,
    config: Option<&AthleteConfig>,
    gear_inventory: Option<&GearInventoryFile>,
    generated_at: DateTime<Utc>,
) -> String {
    let title = format!("{} — Splits Coach", session.resolved_title());
    export_ics_events(
        std::slice::from_ref(session),
        &title,
        config,
        gear_inventory,
        generated_at,
    )
}

pub fn export_plan_ics(
    plan: &PlanFile,
    config: Option<&AthleteConfig>,
    gear_inventory: Option<&GearInventoryFile>,
    generated_at: DateTime<Utc>,
) -> String {
    let mut sorted = plan.sessions.clone();
    sorted.sort_by(|a, b| a.date.cmp(&b.date).then_with(|| a.id.cmp(&b.id)));
    let name = format!(
        "Splits Coach Training Plan ({} to {})",
        plan.covers.from, plan.covers.to
    );
    export_ics_events(&sorted, &name, config, gear_inventory, generated_at)
}

fn export_ics_events(
    sessions: &[PlanSession],
    calendar_name: &str,
    config: Option<&AthleteConfig>,
    gear_inventory: Option<&GearInventoryFile>,
    generated_at: DateTime<Utc>,
) -> String {
    let tz_id = resolved_timezone_id(config);
    let dt_stamp = generated_at.format("%Y%m%dT%H%M%SZ").to_string();

    let mut lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        "VERSION:2.0".to_string(),
        "PRODID:-//Splits Coach//Training Calendar//EN".to_string(),
        "CALSCALE:GREGORIAN".to_string(),
        "METHOD:PUBLISH".to_string(),
        fold_ics_line(&format!("X-WR-CALNAME:{}", escape_ics_text(calendar_name))),
    ];

    for session in sessions {
        let sport_label = display_sport_label(session);
        let summary = format!("{} ({})", session.resolved_title(), sport_label);
        let description = build_ics_description(session, config, gear_inventory);
        let uid = deterministic_uid(session);
        let dur_mins = resolved_planned_duration_minutes(session);
        let (dt_start, dt_end) = format_start_end_props(&session.date, dur_mins, tz_id.as_deref());

        lines.push("BEGIN:VEVENT".to_string());
        lines.push(fold_ics_line(&format!("UID:{uid}")));
        lines.push(format!("DTSTAMP:{dt_stamp}"));
        lines.push(dt_start);
        lines.push(dt_end);
        lines.push(fold_ics_line(&format!("SUMMARY:{}", escape_ics_text(&summary))));
        lines.push(fold_ics_line(&format!("DESCRIPTION:{}", escape_ics_text(&description))));
        lines.push(fold_ics_line(&format!(
            "CATEGORIES:{},Splits Coach",
            escape_ics_text(&sport_label)
        )));
        lines.push("STATUS:CONFIRMED".to_string());
        lines.push("END:VEVENT".to_string());
    }

    lines.push("END:VCALENDAR".to_string());
    format!("{}\r\n", lines.join("\r\n"))
}

pub fn deterministic_uid(session: &PlanSession) -> String {
    let trimmed = session.id.trim();
    let base = if trimmed.is_empty() {
        format!("{}-{}", session.date, session.session_type.as_str())
    } else {
        trimmed.to_string()
    };
    let safe: String = base
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    format!("splits-coach-{safe}@splits.coach")
}

pub fn escape_ics_text(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace('\n', "\\n")
}

/// Folds an iCalendar line per RFC 5545 §3.1 so no physical line exceeds 75 UTF-8 octets.
pub fn fold_ics_line(line: &str) -> String {
    if line.len() <= 75 {
        return line.to_string();
    }
    let mut result = String::new();
    let mut current = String::new();
    let mut current_octets = 0usize;
    let mut max_octets = 75usize;

    for ch in line.chars() {
        let ch_octets = ch.len_utf8();
        if current_octets + ch_octets > max_octets && !current.is_empty() {
            if !result.is_empty() {
                result.push_str("\r\n ");
            }
            result.push_str(&current);
            current.clear();
            current.push(ch);
            current_octets = ch_octets;
            max_octets = 74; // leading space takes 1 octet on continuation lines
        } else {
            current.push(ch);
            current_octets += ch_octets;
        }
    }
    if !current.is_empty() {
        if !result.is_empty() {
            result.push_str("\r\n ");
        }
        result.push_str(&current);
    }
    result
}

pub fn recommended_shoe_label(
    session: &PlanSession,
    gear_inventory: Option<&GearInventoryFile>,
) -> Option<String> {
    if !session.session_type.is_running_session() {
        return None;
    }
    let mut eligible = Vec::new();
    if let Some(inv) = gear_inventory {
        for item in inv.items.values() {
            if item.canonical_status() == "eligible" {
                let name = item.display_name();
                if !name.is_empty() {
                    eligible.push(name);
                }
            }
        }
        eligible.sort();
    }
    let clean_constraints: Vec<String> = session
        .shoe_constraints
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    if !eligible.is_empty() {
        return Some(readiness::resolve_shoe_platform(&clean_constraints, &eligible));
    }
    clean_constraints.into_iter().next()
}

fn build_ics_description(
    session: &PlanSession,
    config: Option<&AthleteConfig>,
    gear_inventory: Option<&GearInventoryFile>,
) -> String {
    let mut parts = vec![format!("Session Type: {}", session.session_type.display_name())];
    if let Some(dist) = format_range(&session.target.distance_km, "km", 1) {
        parts.push(format!("Target Distance: {dist}"));
    }
    if let Some(dur) = format_range(&session.target.duration_min, "min", 0) {
        parts.push(format!("Target Duration: {dur}"));
    }
    let effective_cap = resolved_hr_cap(session, config, None);
    parts.push(format!("HR Ceiling: <= {effective_cap} bpm"));

    if session.session_type.is_running_session() {
        if let Some(cfg) = config {
            if cfg.medical.enforce_pace_floor {
                if let Some(min_pace) = cfg.medical.min_pace_sec_per_km.filter(|&p| p > 0) {
                    parts.push(format!(
                        "Pace Floor: <= {}:{:02} /km",
                        min_pace / 60,
                        min_pace % 60
                    ));
                }
            }
        }
    }

    if let Some(rpe) = session.rpe_cap.filter(|&r| r > 0) {
        parts.push(format!("RPE Cap: <= {rpe}/10"));
    }
    if let Some(shoe) = recommended_shoe_label(session, gear_inventory) {
        parts.push(format!("Recommended Shoe: {shoe}"));
    }
    if let Some(notes) = session.resolved_notes() {
        parts.push(format!("Notes: {notes}"));
    }
    if !session.alternatives.is_empty() {
        parts.push(format!("Alternatives: {}", session.alternatives.join("; ")));
    }
    parts.join("\n")
}

// MARK: - Structured Workout Auto-Parser

pub fn build_structured_workout(
    session: &PlanSession,
    config: Option<&AthleteConfig>,
    runner_config: Option<&RunnerConfig>,
) -> StructuredWorkout {
    let (sport, sub_sport) = resolve_fit_sport(session);
    let hr_cap = resolved_hr_cap(session, config, runner_config);
    let easy_cap = resolved_easy_hr_cap(config, runner_config, hr_cap);
    let (hr_low, hr_high) = make_hr_target(hr_cap);
    let (easy_low, easy_high) = make_hr_target(easy_cap);

    let combined_text = [
        session.title.as_deref(),
        session.purpose.as_deref(),
        session.notes.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" ");

    let pace_range = parse_pace_target_mm_per_sec(&combined_text);
    let (main_target_type, main_low, main_high) = if let (Some((p_low, p_high)), FitWorkoutSport::Running) =
        (pace_range, sport)
    {
        (FitWorkoutTargetType::Speed, p_low, p_high)
    } else if matches!(
        session.session_type,
        RunTypology::MobilityRecovery | RunTypology::Strength
    ) {
        if session.hr_cap_bpm > 0 {
            (FitWorkoutTargetType::HeartRate, hr_low, hr_high)
        } else {
            (FitWorkoutTargetType::Open, 0, 0)
        }
    } else {
        (FitWorkoutTargetType::HeartRate, hr_low, hr_high)
    };

    if let Some(interval) = parse_interval_pattern(&combined_text) {
        let total_min = resolved_planned_duration_minutes(session);
        let warmup_ms: u32 = if total_min >= 40 { 600_000 } else { 300_000 };
        let cooldown_ms: u32 = if total_min >= 40 { 600_000 } else { 300_000 };

        let warmup_step = WorkoutStepSpec {
            name: "Warmup".to_string(),
            duration_type: FitWorkoutDurationType::Time,
            duration_value: warmup_ms,
            target_type: FitWorkoutTargetType::HeartRate,
            target_value: 0,
            custom_target_low: easy_low,
            custom_target_high: easy_high,
            intensity: FitWorkoutIntensity::Warmup,
        };

        let work_step = WorkoutStepSpec {
            name: interval.step_label,
            duration_type: if interval.is_distance {
                FitWorkoutDurationType::Distance
            } else {
                FitWorkoutDurationType::Time
            },
            duration_value: interval.duration_value,
            target_type: main_target_type,
            target_value: 0,
            custom_target_low: main_low,
            custom_target_high: main_high,
            intensity: FitWorkoutIntensity::Active,
        };

        let is_strength = sub_sport == FitWorkoutSubSport::StrengthTraining;
        let recovery_step = WorkoutStepSpec {
            name: "Recovery".to_string(),
            duration_type: if interval.recovery_is_distance {
                FitWorkoutDurationType::Distance
            } else {
                FitWorkoutDurationType::Time
            },
            duration_value: interval.recovery_value,
            target_type: if is_strength {
                FitWorkoutTargetType::Open
            } else {
                FitWorkoutTargetType::HeartRate
            },
            target_value: 0,
            custom_target_low: if is_strength { 0 } else { easy_low },
            custom_target_high: if is_strength { 0 } else { easy_high },
            intensity: FitWorkoutIntensity::Recovery,
        };

        let repeat_step = WorkoutStepSpec {
            name: format!("Repeat {}x", interval.reps),
            duration_type: FitWorkoutDurationType::RepeatUntilStepsCmplt,
            duration_value: 1, // step index of work_step (after warmup at 0)
            target_type: FitWorkoutTargetType::Invalid,
            target_value: interval.reps,
            custom_target_low: 0,
            custom_target_high: 0,
            intensity: FitWorkoutIntensity::Active,
        };

        let cooldown_step = WorkoutStepSpec {
            name: "Cooldown".to_string(),
            duration_type: FitWorkoutDurationType::Time,
            duration_value: cooldown_ms,
            target_type: FitWorkoutTargetType::HeartRate,
            target_value: 0,
            custom_target_low: easy_low,
            custom_target_high: easy_high,
            intensity: FitWorkoutIntensity::Cooldown,
        };

        return StructuredWorkout {
            name: session.resolved_title(),
            sport,
            sub_sport,
            capabilities: 0x0000_0020,
            steps: vec![warmup_step, work_step, recovery_step, repeat_step, cooldown_step],
        };
    }

    let primary_duration_min = session.target.duration_min.first().copied().unwrap_or(0.0);
    let primary_distance_km = session.target.distance_km.first().copied().unwrap_or(0.0);
    let wants_three_part = matches!(
        session.session_type,
        RunTypology::TempoVt2
            | RunTypology::HillWork
            | RunTypology::LongRun
            | RunTypology::TrailRun
            | RunTypology::EasyAerobic
            | RunTypology::RunWalkReentry
            | RunTypology::CrossTrainAerobic
    ) && (primary_duration_min >= 25.0 || primary_distance_km >= 4.0);

    if wants_three_part {
        let warmup_min: f64 = if primary_duration_min >= 45.0 || primary_distance_km >= 8.0 {
            10.0
        } else {
            5.0
        };
        let cooldown_min: f64 = 5.0;

        let warmup_step = WorkoutStepSpec {
            name: "Warmup".to_string(),
            duration_type: FitWorkoutDurationType::Time,
            duration_value: (warmup_min * 60_000.0).round() as u32,
            target_type: FitWorkoutTargetType::HeartRate,
            target_value: 0,
            custom_target_low: easy_low,
            custom_target_high: easy_high,
            intensity: FitWorkoutIntensity::Warmup,
        };

        let is_distance_sport = matches!(
            sport,
            FitWorkoutSport::Running | FitWorkoutSport::Cycling | FitWorkoutSport::Swimming
        );
        let (main_dur_type, main_dur_val) =
            if primary_distance_km >= 4.0 && primary_duration_min <= 0.0 && is_distance_sport {
                (
                    FitWorkoutDurationType::Distance,
                    (primary_distance_km * 100_000.0).round() as u32,
                )
            } else {
                let effective_total = if primary_duration_min > 0.0 {
                    primary_duration_min
                } else {
                    (primary_distance_km * 6.5).max(25.0)
                };
                let main_min = (effective_total - warmup_min - cooldown_min).max(10.0);
                (
                    FitWorkoutDurationType::Time,
                    (main_min * 60_000.0).round() as u32,
                )
            };

        let main_step = WorkoutStepSpec {
            name: main_step_name(session).to_string(),
            duration_type: main_dur_type,
            duration_value: main_dur_val,
            target_type: main_target_type,
            target_value: 0,
            custom_target_low: main_low,
            custom_target_high: main_high,
            intensity: FitWorkoutIntensity::Active,
        };

        let cooldown_step = WorkoutStepSpec {
            name: "Cooldown".to_string(),
            duration_type: FitWorkoutDurationType::Time,
            duration_value: (cooldown_min * 60_000.0).round() as u32,
            target_type: FitWorkoutTargetType::HeartRate,
            target_value: 0,
            custom_target_low: easy_low,
            custom_target_high: easy_high,
            intensity: FitWorkoutIntensity::Cooldown,
        };

        return StructuredWorkout {
            name: session.resolved_title(),
            sport,
            sub_sport,
            capabilities: 0x0000_0020,
            steps: vec![warmup_step, main_step, cooldown_step],
        };
    }

    // Safe single-step fallback
    let is_distance_sport = matches!(
        sport,
        FitWorkoutSport::Running | FitWorkoutSport::Cycling | FitWorkoutSport::Swimming
    );
    let (fb_dur_type, fb_dur_val) = if primary_duration_min > 0.0 {
        (
            FitWorkoutDurationType::Time,
            (primary_duration_min * 60_000.0).round() as u32,
        )
    } else if primary_distance_km > 0.0 && is_distance_sport {
        (
            FitWorkoutDurationType::Distance,
            (primary_distance_km * 100_000.0).round() as u32,
        )
    } else {
        (FitWorkoutDurationType::Open, 0)
    };

    let single_step = WorkoutStepSpec {
        name: main_step_name(session).to_string(),
        duration_type: fb_dur_type,
        duration_value: fb_dur_val,
        target_type: main_target_type,
        target_value: 0,
        custom_target_low: main_low,
        custom_target_high: main_high,
        intensity: FitWorkoutIntensity::Active,
    };

    StructuredWorkout {
        name: session.resolved_title(),
        sport,
        sub_sport,
        capabilities: 0x0000_0020,
        steps: vec![single_step],
    }
}

// MARK: - Binary Garmin .FIT Workout Encoder & Verification Decoder

pub fn export_session_fit(
    session: &PlanSession,
    config: Option<&AthleteConfig>,
    runner_config: Option<&RunnerConfig>,
    created_at: DateTime<Utc>,
) -> Vec<u8> {
    let workout = build_structured_workout(session, config, runner_config);
    encode_workout_fit(&workout, &session.id, created_at)
}

pub fn encode_workout_fit(
    workout: &StructuredWorkout,
    session_id: &str,
    created_at: DateTime<Utc>,
) -> Vec<u8> {
    let mut payload: Vec<u8> = Vec::new();

    // 1. Global 0: file_id (local 0, little-endian, 5 fields)
    payload.extend_from_slice(&[0x40, 0x00, 0x00]);
    payload.extend_from_slice(&0u16.to_le_bytes());
    payload.push(5);
    payload.extend_from_slice(&[0, 1, 0x00]); // type (enum)
    payload.extend_from_slice(&[1, 2, 0x84]); // manufacturer (uint16)
    payload.extend_from_slice(&[2, 2, 0x84]); // product (uint16)
    payload.extend_from_slice(&[3, 4, 0x8C]); // serial_number (uint32z)
    payload.extend_from_slice(&[4, 4, 0x86]); // time_created (uint32)

    let fit_time_created = (created_at.timestamp() - FIT_EPOCH_OFFSET_SECS).max(0) as u32;
    let serial = deterministic_serial_number(session_id);

    payload.push(0x00); // data local 0
    payload.push(5); // file_type = 5 (workout)
    payload.extend_from_slice(&1u16.to_le_bytes()); // manufacturer = 1 (Garmin)
    payload.extend_from_slice(&65534u16.to_le_bytes()); // product
    payload.extend_from_slice(&serial.to_le_bytes());
    payload.extend_from_slice(&fit_time_created.to_le_bytes());

    // 2. Global 26: workout (local 1, little-endian, 5 fields)
    let wkt_name_bytes = utf8_null_terminated(&workout.name, 64);
    payload.extend_from_slice(&[0x41, 0x00, 0x00]);
    payload.extend_from_slice(&26u16.to_le_bytes());
    payload.push(5);
    payload.extend_from_slice(&[4, 1, 0x00]); // sport
    payload.extend_from_slice(&[5, 4, 0x8C]); // capabilities
    payload.extend_from_slice(&[6, 2, 0x84]); // num_valid_steps
    payload.extend_from_slice(&[8, wkt_name_bytes.len() as u8, 0x07]); // wkt_name
    payload.extend_from_slice(&[11, 1, 0x00]); // sub_sport

    payload.push(0x01); // data local 1
    payload.push(workout.sport as u8);
    payload.extend_from_slice(&workout.capabilities.to_le_bytes());
    let num_steps = workout.steps.len().min(u16::MAX as usize) as u16;
    payload.extend_from_slice(&num_steps.to_le_bytes());
    payload.extend_from_slice(&wkt_name_bytes);
    payload.push(workout.sub_sport as u8);

    // 3. Global 27: workout_step (local 2, little-endian, 9 fields)
    const STEP_NAME_LEN: usize = 32;
    payload.extend_from_slice(&[0x42, 0x00, 0x00]);
    payload.extend_from_slice(&27u16.to_le_bytes());
    payload.push(9);
    payload.extend_from_slice(&[254, 2, 0x84]); // message_index
    payload.extend_from_slice(&[0, STEP_NAME_LEN as u8, 0x07]); // wkt_step_name
    payload.extend_from_slice(&[1, 1, 0x00]); // duration_type
    payload.extend_from_slice(&[2, 4, 0x86]); // duration_value
    payload.extend_from_slice(&[3, 1, 0x00]); // target_type
    payload.extend_from_slice(&[4, 4, 0x86]); // target_value
    payload.extend_from_slice(&[5, 4, 0x86]); // custom_target_value_low
    payload.extend_from_slice(&[6, 4, 0x86]); // custom_target_value_high
    payload.extend_from_slice(&[7, 1, 0x00]); // intensity

    for (idx, step) in workout.steps.iter().enumerate() {
        payload.push(0x02); // data local 2
        payload.extend_from_slice(&(idx as u16).to_le_bytes());
        payload.extend_from_slice(&utf8_fixed_null_padded(&step.name, STEP_NAME_LEN));
        payload.push(step.duration_type as u8);
        payload.extend_from_slice(&step.duration_value.to_le_bytes());
        payload.push(step.target_type as u8);
        payload.extend_from_slice(&step.target_value.to_le_bytes());
        payload.extend_from_slice(&step.custom_target_low.to_le_bytes());
        payload.extend_from_slice(&step.custom_target_high.to_le_bytes());
        payload.push(step.intensity as u8);
    }

    // 14-byte FIT header (protocol 2.0 = 0x20, profile 21.165 = 0x52AD)
    let mut header = Vec::with_capacity(14);
    header.extend_from_slice(&[14u8, 0x20, 0xAD, 0x52]);
    header.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    header.extend_from_slice(b".FIT");
    let header_crc = fit_crc16(&header);
    header.extend_from_slice(&header_crc.to_le_bytes());

    let file_crc = fit_crc16(&payload);
    let mut full = Vec::with_capacity(header.len() + payload.len() + 2);
    full.extend_from_slice(&header);
    full.extend_from_slice(&payload);
    full.extend_from_slice(&file_crc.to_le_bytes());
    full
}

pub fn decode_workout_fit(data: &[u8]) -> Result<DecodedFitWorkout, String> {
    if data.len() < 16 {
        return Err("Workout FIT data is truncated.".to_string());
    }
    let header_size = data[0] as usize;
    if header_size != 14 || data.len() < header_size + 2 {
        return Err("Invalid FIT header size.".to_string());
    }
    if &data[8..12] != b".FIT" {
        return Err("Missing .FIT header signature.".to_string());
    }

    let protocol_version = data[1];
    let profile_version = u16::from_le_bytes([data[2], data[3]]);
    let data_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    let header_crc = u16::from_le_bytes([data[12], data[13]]);
    let computed_header_crc = fit_crc16(&data[..12]);
    if header_crc != computed_header_crc {
        return Err(format!(
            "Header CRC-16 mismatch (expected 0x{computed_header_crc:04X}, got 0x{header_crc:04X})."
        ));
    }

    let payload_start = header_size;
    let payload_end = payload_start + data_size as usize;
    if payload_end + 2 > data.len() {
        return Err("Workout FIT payload is truncated.".to_string());
    }

    let file_crc = u16::from_le_bytes([data[payload_end], data[payload_end + 1]]);
    let computed_file_crc = fit_crc16(&data[payload_start..payload_end]);
    if file_crc != computed_file_crc {
        return Err(format!(
            "Payload CRC-16 mismatch (expected 0x{computed_file_crc:04X}, got 0x{file_crc:04X})."
        ));
    }

    struct FieldDef {
        num: u8,
        size: usize,
        base_type: u8,
    }
    struct Def {
        global: u16,
        big_endian: bool,
        fields: Vec<FieldDef>,
    }

    fn read_uint(slice: &[u8], big_endian: bool) -> u32 {
        let mut val: u32 = 0;
        for (i, &b) in slice.iter().take(4).enumerate() {
            let shift = 8 * (if big_endian { slice.len().min(4) - 1 - i } else { i }) as u32;
            val |= (b as u32) << shift;
        }
        val
    }

    fn read_string(slice: &[u8]) -> String {
        let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        String::from_utf8_lossy(&slice[..end]).to_string()
    }

    let mut defs: HashMap<u8, Def> = HashMap::new();
    let mut file_id: Option<DecodedFitFileId> = None;
    let mut workout_header: Option<DecodedFitWorkoutHeader> = None;
    let mut steps: Vec<DecodedFitWorkoutStep> = Vec::new();

    let mut p = payload_start;
    while p < payload_end {
        let rec_header = data[p];
        p += 1;
        if (rec_header & 0x40) != 0 {
            let local = rec_header & 0x0F;
            let has_dev = (rec_header & 0x20) != 0;
            if p + 5 > payload_end {
                return Err("Truncated FIT definition message.".to_string());
            }
            let big_endian = data[p + 1] == 1;
            let global = if big_endian {
                u16::from_be_bytes([data[p + 2], data[p + 3]])
            } else {
                u16::from_le_bytes([data[p + 2], data[p + 3]])
            };
            let count = data[p + 4] as usize;
            p += 5;
            if p + count * 3 > payload_end {
                return Err("Truncated FIT field definitions.".to_string());
            }
            let mut fields = Vec::with_capacity(count);
            for i in 0..count {
                fields.push(FieldDef {
                    num: data[p + i * 3],
                    size: data[p + i * 3 + 1] as usize,
                    base_type: data[p + i * 3 + 2],
                });
            }
            p += count * 3;
            if has_dev {
                if p >= payload_end {
                    return Err("Truncated FIT developer fields.".to_string());
                }
                let dev_count = data[p] as usize;
                p += 1 + dev_count * 3;
            }
            defs.insert(
                local,
                Def {
                    global,
                    big_endian,
                    fields,
                },
            );
        } else {
            let local = rec_header & 0x0F;
            let def = defs
                .get(&local)
                .ok_or_else(|| format!("Missing local definition {local}."))?;
            let mut ints: HashMap<u8, u32> = HashMap::new();
            let mut strings: HashMap<u8, String> = HashMap::new();
            for field in &def.fields {
                if p + field.size > payload_end {
                    return Err("Truncated FIT data record.".to_string());
                }
                let slice = &data[p..(p + field.size)];
                if (field.base_type & 0x1F) == 0x07 {
                    strings.insert(field.num, read_string(slice));
                } else {
                    ints.insert(field.num, read_uint(slice, def.big_endian));
                }
                p += field.size;
            }

            match def.global {
                0 => {
                    file_id = Some(DecodedFitFileId {
                        file_type: ints.get(&0).copied().unwrap_or(0xFF) as u8,
                        manufacturer: ints.get(&1).copied().unwrap_or(0) as u16,
                        product: ints.get(&2).copied().unwrap_or(0) as u16,
                        serial_number: ints.get(&3).copied().unwrap_or(0),
                        time_created_raw: ints.get(&4).copied().unwrap_or(0),
                    });
                }
                26 => {
                    workout_header = Some(DecodedFitWorkoutHeader {
                        sport: ints.get(&4).copied().unwrap_or(0) as u8,
                        sub_sport: ints.get(&11).copied().unwrap_or(0) as u8,
                        capabilities: ints.get(&5).copied().unwrap_or(0),
                        num_valid_steps: ints.get(&6).copied().unwrap_or(0) as u16,
                        name: strings.remove(&8).unwrap_or_default(),
                    });
                }
                27 => {
                    steps.push(DecodedFitWorkoutStep {
                        message_index: ints.get(&254).copied().unwrap_or(0) as u16,
                        name: strings.remove(&0).unwrap_or_default(),
                        duration_type: ints.get(&1).copied().unwrap_or(0xFF) as u8,
                        duration_value: ints.get(&2).copied().unwrap_or(0),
                        target_type: ints.get(&3).copied().unwrap_or(0xFF) as u8,
                        target_value: ints.get(&4).copied().unwrap_or(0),
                        custom_target_low: ints.get(&5).copied().unwrap_or(0),
                        custom_target_high: ints.get(&6).copied().unwrap_or(0),
                        intensity: ints.get(&7).copied().unwrap_or(0) as u8,
                    });
                }
                _ => {}
            }
        }
    }

    steps.sort_by_key(|s| s.message_index);

    Ok(DecodedFitWorkout {
        header_size: header_size as u8,
        protocol_version,
        profile_version,
        data_size,
        header_crc,
        computed_header_crc,
        file_crc,
        computed_file_crc,
        file_id: file_id.ok_or_else(|| "Missing required FIT message: file_id (0)".to_string())?,
        workout: workout_header
            .ok_or_else(|| "Missing required FIT message: workout (26)".to_string())?,
        steps,
    })
}

// MARK: - Private Text Parsing & Encoding Helpers

struct ParsedInterval {
    reps: u32,
    is_distance: bool,
    duration_value: u32,
    recovery_is_distance: bool,
    recovery_value: u32,
    step_label: String,
}

fn parse_interval_pattern(text: &str) -> Option<ParsedInterval> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        // Check word boundary before reps
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let reps_start = i;
        while i < len && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let Ok(reps) = text[reps_start..i].parse::<u32>() else {
            continue;
        };
        if !(2..=50).contains(&reps) {
            continue;
        }

        // Skip optional whitespace
        let mut j = i;
        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        // Match 'x', 'X', or UTF-8 '×' (C3 97)
        if j < len && (bytes[j] == b'x' || bytes[j] == b'X') {
            j += 1;
        } else if j + 1 < len && bytes[j] == 0xC3 && bytes[j + 1] == 0x97 {
            j += 2;
        } else {
            continue;
        }

        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let val_start = j;
        let mut saw_dot = false;
        while j < len && (bytes[j].is_ascii_digit() || (!saw_dot && bytes[j] == b'.')) {
            if bytes[j] == b'.' {
                saw_dot = true;
            }
            j += 1;
        }
        if val_start == j {
            continue;
        }
        let Ok(raw_val) = text[val_start..j].parse::<f64>() else {
            continue;
        };
        if raw_val <= 0.0 || !raw_val.is_finite() {
            continue;
        }

        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let unit_start = j;
        while j < len && bytes[j].is_ascii_alphabetic() {
            j += 1;
        }
        if unit_start == j {
            continue;
        }
        // Ensure word boundary after unit (not followed by digit)
        if j < len && bytes[j].is_ascii_alphanumeric() {
            continue;
        }

        let unit = text[unit_start..j].to_ascii_lowercase();
        let (is_distance, duration_value, work_sec_est, unit_short) = match unit.as_str() {
            "km" => (
                true,
                (raw_val * 100_000.0).round() as u32,
                raw_val * 300.0,
                "km",
            ),
            "m" => (
                true,
                (raw_val * 100.0).round() as u32,
                (raw_val / 1000.0) * 300.0,
                "m",
            ),
            "min" | "mins" | "minute" | "minutes" => (
                false,
                (raw_val * 60_000.0).round() as u32,
                raw_val * 60.0,
                "min",
            ),
            "sec" | "secs" | "s" => (false, (raw_val * 1_000.0).round() as u32, raw_val, "s"),
            _ => continue,
        };

        let trailing = &text[j..];
        let (rec_is_dist, rec_val) =
            parse_recovery_duration(trailing, work_sec_est, is_distance, duration_value);
        let val_fmt = if (raw_val.fract()).abs() < 1e-6 {
            format!("{}", raw_val.round() as i64)
        } else {
            format!("{raw_val:.1}")
        };

        return Some(ParsedInterval {
            reps,
            is_distance,
            duration_value,
            recovery_is_distance: rec_is_dist,
            recovery_value: rec_val,
            step_label: format!("{val_fmt}{unit_short} Work"),
        });
    }

    None
}

fn parse_recovery_duration(
    trailing: &str,
    work_sec_est: f64,
    is_distance_work: bool,
    work_val: u32,
) -> (bool, u32) {
    let lower = trailing.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let v_start = i;
        let mut saw_dot = false;
        while i < len && (bytes[i].is_ascii_digit() || (!saw_dot && bytes[i] == b'.')) {
            if bytes[i] == b'.' {
                saw_dot = true;
            }
            i += 1;
        }
        let Ok(val) = lower[v_start..i].parse::<f64>() else {
            continue;
        };
        if val <= 0.0 {
            continue;
        }
        let mut j = i;
        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let u_start = j;
        while j < len && bytes[j].is_ascii_alphabetic() {
            j += 1;
        }
        let unit = &lower[u_start..j];
        let valid_unit = matches!(
            unit,
            "min" | "mins" | "minute" | "minutes" | "sec" | "secs" | "s" | "m"
        );
        if !valid_unit {
            continue;
        }
        let before = lower[..v_start].trim_end();
        let preceded_by_sep =
            before.ends_with('/') || before.ends_with("w/") || before.ends_with("with");
        let after = lower[j..].trim_start();
        let followed_by_keyword = after.starts_with("rec")
            || after.starts_with("rest")
            || after.starts_with("recovery")
            || after.starts_with("jog")
            || after.starts_with("easy");

        if preceded_by_sep || followed_by_keyword {
            return if unit == "m" {
                (true, (val * 100.0).round() as u32)
            } else if unit.starts_with("min") {
                (false, (val * 60_000.0).round() as u32)
            } else {
                (false, (val * 1_000.0).round() as u32)
            };
        }
    }

    if is_distance_work && work_val >= 40_000 {
        return (false, 90_000);
    }
    let default_sec = (work_sec_est / 2.0).round().clamp(60.0, 180.0);
    (false, (default_sec * 1_000.0).round() as u32)
}

fn parse_pace_target_mm_per_sec(text: &str) -> Option<(u32, u32)> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let len = bytes.len();

    let parse_mmss_at = |pos: usize| -> Option<(f64, usize)> {
        let mut idx = pos;
        if idx >= len || !bytes[idx].is_ascii_digit() {
            return None;
        }
        let m_start = idx;
        while idx < len && bytes[idx].is_ascii_digit() && idx - m_start < 2 {
            idx += 1;
        }
        if idx >= len || bytes[idx] != b':' {
            return None;
        }
        let mins = lower[m_start..idx].parse::<u32>().ok()?;
        idx += 1;
        if idx + 2 > len || !bytes[idx].is_ascii_digit() || !bytes[idx + 1].is_ascii_digit() {
            return None;
        }
        let secs = lower[idx..idx + 2].parse::<u32>().ok()?;
        if secs >= 60 {
            return None;
        }
        idx += 2;
        if idx < len && bytes[idx].is_ascii_digit() {
            return None;
        }
        Some(((mins * 60 + secs) as f64, idx))
    };

    let mut i = 0;
    while i < len {
        if let Some((sec_a, after_a)) = parse_mmss_at(i) {
            let mut j = after_a;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            // Range separator '-' or UTF-8 '–' (E2 80 93)
            let has_dash = if j < len && bytes[j] == b'-' {
                j += 1;
                true
            } else if j + 2 < len && bytes[j] == 0xE2 && bytes[j + 1] == 0x80 && bytes[j + 2] == 0x93
            {
                j += 3;
                true
            } else {
                false
            };

            if has_dash {
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if let Some((sec_b, after_b)) = parse_mmss_at(j) {
                    let mut k = after_b;
                    while k < len && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if k < len && bytes[k] == b'/' {
                        k += 1;
                        while k < len && bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if lower[k..].starts_with("km") {
                            let fast_sec = sec_a.min(sec_b);
                            let slow_sec = sec_a.max(sec_b);
                            if (120.0..=900.0).contains(&fast_sec)
                                && (120.0..=900.0).contains(&slow_sec)
                            {
                                let low_mm = ((1000.0 / slow_sec) * 1000.0).round() as u32;
                                let high_mm = ((1000.0 / fast_sec) * 1000.0).round() as u32;
                                return Some((low_mm.min(high_mm), high_mm.max(low_mm + 1)));
                            }
                        }
                    }
                }
            } else if j < len && bytes[j] == b'/' {
                let mut k = j + 1;
                while k < len && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if lower[k..].starts_with("km") && (120.0..=900.0).contains(&sec_a) {
                    let fast_sec = (sec_a - 10.0).max(120.0);
                    let slow_sec = sec_a + 10.0;
                    let low_mm = ((1000.0 / slow_sec) * 1000.0).round() as u32;
                    let high_mm = ((1000.0 / fast_sec) * 1000.0).round() as u32;
                    return Some((low_mm.min(high_mm), high_mm.max(low_mm + 1)));
                }
            }
        }
        i += 1;
    }

    None
}

fn resolve_fit_sport(session: &PlanSession) -> (FitWorkoutSport, FitWorkoutSubSport) {
    match session.session_type {
        RunTypology::TrailRun => (FitWorkoutSport::Running, FitWorkoutSubSport::Trail),
        RunTypology::RunWalkReentry
        | RunTypology::EasyAerobic
        | RunTypology::LongRun
        | RunTypology::HillWork
        | RunTypology::TempoVt2
        | RunTypology::SpeedIntervals => (FitWorkoutSport::Running, FitWorkoutSubSport::Generic),
        RunTypology::Strength => (
            FitWorkoutSport::Generic,
            FitWorkoutSubSport::StrengthTraining,
        ),
        RunTypology::MobilityRecovery => (FitWorkoutSport::Generic, FitWorkoutSubSport::Generic),
        RunTypology::CrossTrainAerobic => {
            let hints = [
                session.modality.as_deref(),
                session.title.as_deref(),
                session.purpose.as_deref(),
                session.notes.as_deref(),
            ]
            .into_iter()
            .flatten()
            .map(|s| s.to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join(" ");

            if hints.contains("swim") || hints.contains("pool") {
                let open_water = hints.contains("open_water") || hints.contains("open water");
                return (
                    FitWorkoutSport::Swimming,
                    if open_water {
                        FitWorkoutSubSport::Generic
                    } else {
                        FitWorkoutSubSport::LapSwimming
                    },
                );
            }
            if hints.contains("cycl")
                || hints.contains("bike")
                || hints.contains("ride")
                || hints.contains("spin")
            {
                let indoor =
                    hints.contains("indoor") || hints.contains("trainer") || hints.contains("spin");
                return (
                    FitWorkoutSport::Cycling,
                    if indoor {
                        FitWorkoutSubSport::IndoorCycling
                    } else {
                        FitWorkoutSubSport::Generic
                    },
                );
            }
            (FitWorkoutSport::Generic, FitWorkoutSubSport::Generic)
        }
    }
}

fn display_sport_label(session: &PlanSession) -> String {
    let (sport, sub_sport) = resolve_fit_sport(session);
    match sport {
        FitWorkoutSport::Running => {
            if sub_sport == FitWorkoutSubSport::Trail {
                "Trail Run".to_string()
            } else {
                "Running".to_string()
            }
        }
        FitWorkoutSport::Cycling => {
            if sub_sport == FitWorkoutSubSport::IndoorCycling {
                "Indoor Cycling".to_string()
            } else {
                "Cycling".to_string()
            }
        }
        FitWorkoutSport::Swimming => "Swimming".to_string(),
        FitWorkoutSport::Generic => {
            if session.session_type == RunTypology::Strength {
                return "Strength".to_string();
            }
            if session.session_type == RunTypology::MobilityRecovery {
                return "Mobility & Recovery".to_string();
            }
            if let Some(m) = session
                .modality
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let mut words = Vec::new();
                for part in m.split('_').filter(|p| !p.is_empty()) {
                    let mut chars = part.chars();
                    if let Some(first) = chars.next() {
                        words.push(format!("{}{}", first.to_ascii_uppercase(), chars.as_str()));
                    }
                }
                if !words.is_empty() {
                    return words.join(" ");
                }
            }
            "Cross-Training".to_string()
        }
    }
}

fn resolved_hr_cap(
    session: &PlanSession,
    config: Option<&AthleteConfig>,
    runner_config: Option<&RunnerConfig>,
) -> i32 {
    if session.hr_cap_bpm > 0 {
        return session.hr_cap_bpm;
    }
    match session.session_type {
        RunTypology::TempoVt2 | RunTypology::SpeedIntervals => runner_config
            .and_then(|r| r.vt2_bpm.or(r.lthr_bpm))
            .or_else(|| config.and_then(|c| c.specs.vt1_ceiling_bpm.map(|v| v + 14)))
            .unwrap_or(162),
        RunTypology::CrossTrainAerobic => {
            let base = config
                .and_then(|c| c.medical.easy_hr_ceiling_bpm.or(c.specs.vt1_ceiling_bpm))
                .or_else(|| runner_config.and_then(|r| r.vt1_bpm))
                .unwrap_or(142);
            let (sport, _) = resolve_fit_sport(session);
            if sport == FitWorkoutSport::Swimming {
                if let Some(offset) = config.and_then(|c| {
                    c.availability
                        .cross_training_profile
                        .iter()
                        .find(|s| s.modality == CrossTrainingModality::Swimming)
                        .and_then(|s| s.hr_offset_bpm)
                }) {
                    return (base + offset).max(100);
                }
            }
            base
        }
        _ => config
            .and_then(|c| c.medical.easy_hr_ceiling_bpm.or(c.specs.vt1_ceiling_bpm))
            .or_else(|| runner_config.and_then(|r| r.vt1_bpm))
            .unwrap_or(145),
    }
}

fn resolved_easy_hr_cap(
    config: Option<&AthleteConfig>,
    runner_config: Option<&RunnerConfig>,
    fallback: i32,
) -> i32 {
    let configured = config
        .and_then(|c| c.medical.easy_hr_ceiling_bpm.or(c.specs.vt1_ceiling_bpm))
        .or_else(|| runner_config.and_then(|r| r.vt1_bpm))
        .unwrap_or(fallback);
    configured.min(fallback)
}

fn make_hr_target(high_bpm: i32) -> (u32, u32) {
    let clamped_high = high_bpm.clamp(95, 220);
    let clamped_low = (clamped_high - 15).max(80);
    ((clamped_low + 100) as u32, (clamped_high + 100) as u32)
}

fn main_step_name(session: &PlanSession) -> &'static str {
    match session.session_type {
        RunTypology::RunWalkReentry => "Run-Walk Main",
        RunTypology::EasyAerobic => "Easy Aerobic",
        RunTypology::LongRun => "Long Run",
        RunTypology::HillWork => "Hill Set",
        RunTypology::TempoVt2 => "Tempo VT2",
        RunTypology::SpeedIntervals => "Intervals",
        RunTypology::TrailRun => "Trail Aerobic",
        RunTypology::CrossTrainAerobic => "Aerobic XT",
        RunTypology::Strength => "Strength",
        RunTypology::MobilityRecovery => "Mobility",
    }
}

fn resolved_planned_duration_minutes(session: &PlanSession) -> i64 {
    if let Some(&max_dur) = session.target.duration_min.last().filter(|&&v| v > 0.0) {
        return (max_dur.round() as i64).max(10);
    }
    if let Some(&min_dur) = session.target.duration_min.first().filter(|&&v| v > 0.0) {
        return (min_dur.round() as i64).max(10);
    }
    if let Some(&dist_km) = session.target.distance_km.first().filter(|&&v| v > 0.0) {
        return ((dist_km * 6.5).round() as i64).max(15);
    }
    45
}

fn resolved_timezone_id(config: Option<&AthleteConfig>) -> Option<String> {
    let id = config
        .map(|c| c.specs.timezone_identifier.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("UTC");
    Some(id.to_string())
}

fn format_start_end_props(
    date_str: &str,
    duration_minutes: i64,
    tz_id: Option<&str>,
) -> (String, String) {
    if let Ok(day) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") {
        if let Some(start_dt) = day.and_hms_opt(7, 0, 0) {
            let end_dt = start_dt + Duration::minutes(duration_minutes.max(10));
            let s_fmt = start_dt.format("%Y%m%dT%H%M%S").to_string();
            let e_fmt = end_dt.format("%Y%m%dT%H%M%S").to_string();
            if let Some(tz) = tz_id.filter(|s| !s.eq_ignore_ascii_case("UTC") && !s.eq_ignore_ascii_case("GMT")) {
                return (
                    fold_ics_line(&format!("DTSTART;TZID={tz}:{s_fmt}")),
                    fold_ics_line(&format!("DTEND;TZID={tz}:{e_fmt}")),
                );
            }
            return (format!("DTSTART:{s_fmt}Z"), format!("DTEND:{e_fmt}Z"));
        }
    }
    let compact = date_str.replace('-', "");
    (
        format!("DTSTART;VALUE=DATE:{compact}"),
        format!("DTEND;VALUE=DATE:{compact}"),
    )
}

fn format_range(values: &[f64], unit: &str, decimals: usize) -> Option<String> {
    let positive: Vec<f64> = values
        .iter()
        .copied()
        .filter(|v| *v > 0.0 && v.is_finite())
        .collect();
    let first = *positive.first()?;
    let fmt_val = |v: f64| -> String {
        if decimals == 0 {
            format!("{}", v.round() as i64)
        } else if v.fract().abs() < 1e-6 {
            format!("{}", v as i64)
        } else {
            format!("{v:.decimals$}")
        }
    };
    if let Some(&last) = positive.last() {
        if (last - first).abs() > 0.05 {
            return Some(format!(
                "{}–{} {unit}",
                fmt_val(first.min(last)),
                fmt_val(first.max(last))
            ));
        }
    }
    Some(format!("{} {unit}", fmt_val(first)))
}

fn deterministic_serial_number(session_id: &str) -> u32 {
    let mut hash: u32 = 2_166_136_261;
    for &b in session_id.as_bytes() {
        hash ^= b as u32;
        hash = hash.wrapping_mul(16_777_619);
    }
    if hash == 0 {
        1
    } else {
        hash
    }
}

fn utf8_null_terminated(text: &str, max_bytes: usize) -> Vec<u8> {
    let limit = max_bytes.saturating_sub(1).max(1);
    let mut bytes = Vec::with_capacity(text.len().min(limit) + 1);
    for ch in text.chars() {
        let mut buf = [0u8; 4];
        let encoded = ch.encode_utf8(&mut buf).as_bytes();
        if bytes.len() + encoded.len() > limit {
            break;
        }
        bytes.extend_from_slice(encoded);
    }
    bytes.push(0);
    bytes
}

fn utf8_fixed_null_padded(text: &str, exact_len: usize) -> Vec<u8> {
    let mut bytes = utf8_null_terminated(text, exact_len);
    if bytes.len() < exact_len {
        bytes.resize(exact_len, 0);
    }
    bytes
}

// MARK: - Intervals.icu Wireless Garmin Push (CONTRACT §12.5)

pub const INTERVALS_ICU_BASE_URL: &str = "https://intervals.icu/api/v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntervalsWorkoutEvent {
    pub category: String,
    pub start_date_local: String,
    #[serde(rename = "type")]
    pub sport_type: String,
    pub name: String,
    pub description: String,
    pub external_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntervalsSportSetting {
    #[serde(default)]
    pub types: Vec<String>,
    #[serde(default)]
    pub max_hr: Option<i32>,
    #[serde(default)]
    pub lthr: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntervalsAthleteInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub sport_settings: Vec<IntervalsSportSetting>,
}

static INTERVALS_SPORT_SETTINGS_CACHE: Mutex<Option<(String, Vec<IntervalsSportSetting>)>> =
    Mutex::new(None);

pub fn clear_intervals_sport_settings_cache() {
    let mut guard = INTERVALS_SPORT_SETTINGS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

pub fn cache_intervals_sport_settings(api_key: &str, settings: Vec<IntervalsSportSetting>) {
    let key = api_key.trim().to_string();
    if key.is_empty() {
        return;
    }
    let mut guard = INTERVALS_SPORT_SETTINGS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some((key, settings));
}

pub fn cached_intervals_sport_settings(api_key: &str) -> Option<Vec<IntervalsSportSetting>> {
    let key = api_key.trim();
    if key.is_empty() {
        return None;
    }
    let guard = INTERVALS_SPORT_SETTINGS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .filter(|(k, _)| k == key)
        .map(|(_, s)| s.clone())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntervalsPushResult {
    pub pushed_count: usize,
    pub external_ids: Vec<String>,
}

pub fn intervals_basic_auth_header(api_key: &str) -> String {
    let trimmed = api_key.trim();
    let encoded = BASE64_STANDARD.encode(format!("API_KEY:{trimmed}").as_bytes());
    format!("Basic {encoded}")
}

pub fn intervals_external_id(session: &PlanSession) -> String {
    let trimmed = session.id.trim();
    if trimmed.is_empty() {
        format!("splits-coach-{}-{}", session.date, session.session_type.as_str())
    } else {
        format!("splits-coach-{trimmed}")
    }
}

pub fn resolved_cross_training_modality(session: &PlanSession) -> Option<CrossTrainingModality> {
    if let Some(raw) = session.modality.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        match raw.to_ascii_lowercase().as_str() {
            "cycling_indoor" => return Some(CrossTrainingModality::CyclingIndoor),
            "cycling_outdoor" => return Some(CrossTrainingModality::CyclingOutdoor),
            "swimming" => return Some(CrossTrainingModality::Swimming),
            "elliptical" => return Some(CrossTrainingModality::Elliptical),
            "rowing" => return Some(CrossTrainingModality::Rowing),
            "strength" => return Some(CrossTrainingModality::Strength),
            "mobility_yoga" => return Some(CrossTrainingModality::MobilityYoga),
            "walking" => return Some(CrossTrainingModality::Walking),
            _ => {}
        }
    }
    let hints = [
        session.modality.as_deref(),
        session.title.as_deref(),
        session.purpose.as_deref(),
        session.notes.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(|s| s.to_ascii_lowercase())
    .collect::<Vec<_>>()
    .join(" ");

    if hints.contains("swim") || hints.contains("pool") {
        return Some(CrossTrainingModality::Swimming);
    }
    if hints.contains("cycl")
        || hints.contains("bike")
        || hints.contains("ride")
        || hints.contains("spin")
        || hints.contains("trainer")
        || hints.contains("zwift")
    {
        let is_indoor = hints.contains("indoor")
            || hints.contains("trainer")
            || hints.contains("spin")
            || hints.contains("zwift");
        return Some(if is_indoor {
            CrossTrainingModality::CyclingIndoor
        } else {
            CrossTrainingModality::CyclingOutdoor
        });
    }
    if hints.contains("row") || hints.contains("erg") || hints.contains("skierg") {
        return Some(CrossTrainingModality::Rowing);
    }
    if hints.contains("elliptical") {
        return Some(CrossTrainingModality::Elliptical);
    }
    if hints.contains("walk") || hints.contains("hike") {
        return Some(CrossTrainingModality::Walking);
    }
    if hints.contains("strength") || hints.contains("weight") || hints.contains("gym") {
        return Some(CrossTrainingModality::Strength);
    }
    if hints.contains("yoga") || hints.contains("mobility") || hints.contains("stretch") {
        return Some(CrossTrainingModality::MobilityYoga);
    }
    None
}

pub fn intervals_sport_type(session: &PlanSession) -> &'static str {
    let hints = [
        session.modality.as_deref(),
        session.title.as_deref(),
        session.purpose.as_deref(),
        session.notes.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(|s| s.to_ascii_lowercase())
    .collect::<Vec<_>>()
    .join(" ");

    match session.session_type {
        RunTypology::TrailRun => "TrailRun",
        RunTypology::RunWalkReentry
        | RunTypology::EasyAerobic
        | RunTypology::LongRun
        | RunTypology::HillWork
        | RunTypology::TempoVt2
        | RunTypology::SpeedIntervals => {
            if hints.contains("trail") {
                "TrailRun"
            } else {
                "Run"
            }
        }
        RunTypology::Strength => "WeightTraining",
        RunTypology::MobilityRecovery => {
            if hints.contains("walk") {
                "Walk"
            } else {
                "Yoga"
            }
        }
        RunTypology::CrossTrainAerobic => match resolved_cross_training_modality(session) {
            Some(CrossTrainingModality::CyclingIndoor) => "VirtualRide",
            Some(CrossTrainingModality::CyclingOutdoor) => "Ride",
            Some(CrossTrainingModality::Swimming) => "Swim",
            Some(CrossTrainingModality::Rowing) => "Rowing",
            Some(CrossTrainingModality::Elliptical) => "Elliptical",
            Some(CrossTrainingModality::Walking) => "Walk",
            Some(CrossTrainingModality::Strength) => "WeightTraining",
            Some(CrossTrainingModality::MobilityYoga) => "Yoga",
            None => "Workout",
        },
    }
}

pub fn resolved_intervals_hr_cap(
    session: &PlanSession,
    config: &AthleteConfig,
    runner_config: Option<&RunnerConfig>,
) -> i32 {
    if session.session_type == RunTypology::CrossTrainAerobic {
        let xt_modality = resolved_cross_training_modality(session);
        let offset = xt_modality.and_then(|m| {
            config
                .availability
                .cross_training_profile
                .iter()
                .find(|s| s.modality == m)
                .and_then(|s| s.hr_offset_bpm)
                .or_else(|| m.default_hr_offset_bpm())
        });
        let base = config
            .medical
            .easy_hr_ceiling_bpm
            .or(config.specs.vt1_ceiling_bpm)
            .or_else(|| runner_config.and_then(|r| r.vt1_bpm));
        if session.hr_cap_bpm <= 0 {
            return (base.unwrap_or(142) + offset.unwrap_or(0)).max(95);
        }
        if let (Some(off), Some(b)) = (offset, base) {
            if off != 0 && session.hr_cap_bpm == b {
                return (session.hr_cap_bpm + off).max(95);
            }
        }
        return session.hr_cap_bpm;
    }
    resolved_hr_cap(session, Some(config), runner_config)
}

pub fn sessions_in_next_7_days(sessions: &[PlanSession], today: NaiveDate) -> Vec<&PlanSession> {
    let end = today + Duration::days(7);
    let today_str = today.format("%Y-%m-%d").to_string();
    let end_str = end.format("%Y-%m-%d").to_string();

    let mut filtered: Vec<&PlanSession> = sessions
        .iter()
        .filter(|s| {
            let d: String = s.date.chars().take(10).collect();
            d >= today_str && d <= end_str
        })
        .collect();
    filtered.sort_by(|a, b| a.date.cmp(&b.date).then_with(|| a.id.cmp(&b.id)));
    filtered
}

pub fn resolve_effective_max_hr(
    sport_type: &str,
    sport_settings: &[IntervalsSportSetting],
    config: &AthleteConfig,
    runner_config: Option<&RunnerConfig>,
) -> i32 {
    let normalized = sport_type.trim().to_ascii_lowercase();
    if let Some(max_hr) = sport_settings.iter().find_map(|setting| {
        let mh = setting.max_hr.filter(|&v| v > 0)?;
        if setting
            .types
            .iter()
            .any(|t| t.eq_ignore_ascii_case(&normalized))
        {
            Some(mh)
        } else {
            None
        }
    }) {
        return max_hr;
    }

    let aliases: &[&str] = match normalized.as_str() {
        "trailrun" => &["run"],
        "virtualride" => &["ride"],
        _ => &[],
    };
    if !aliases.is_empty() {
        if let Some(max_hr) = sport_settings.iter().find_map(|setting| {
            let mh = setting.max_hr.filter(|&v| v > 0)?;
            if setting
                .types
                .iter()
                .any(|t| aliases.iter().any(|a| t.eq_ignore_ascii_case(a)))
            {
                Some(mh)
            } else {
                None
            }
        }) {
            return max_hr;
        }
    }

    if let Some(cfg_max) = config.specs.max_hr.filter(|&v| v > 0) {
        return cfg_max;
    }
    if let Some(run_max) = runner_config.and_then(|r| r.max_hr_bpm).filter(|&v| v > 0) {
        return run_max;
    }
    180
}

pub fn format_intervals_hr_percent_range(low_bpm: i32, high_bpm: i32, max_hr: i32) -> String {
    let safe_max = max_hr.max(100) as f64;
    let low_pct = (((low_bpm as f64) / safe_max) * 100.0).round() as i32;
    let high_pct = (((high_bpm as f64) / safe_max) * 100.0).round() as i32;
    let clamped_low = low_pct.clamp(40, 100);
    let clamped_high = high_pct.clamp(clamped_low, 100);
    format!("{clamped_low}-{clamped_high}% HR")
}

pub fn build_intervals_events_next_7_days(
    plan: &PlanFile,
    config: &AthleteConfig,
    today: NaiveDate,
) -> Vec<IntervalsWorkoutEvent> {
    build_intervals_events_next_7_days_full(plan, config, None, &[], today)
}

pub fn build_intervals_events_next_7_days_with_runner(
    plan: &PlanFile,
    config: &AthleteConfig,
    runner_config: Option<&RunnerConfig>,
    today: NaiveDate,
) -> Vec<IntervalsWorkoutEvent> {
    build_intervals_events_next_7_days_full(plan, config, runner_config, &[], today)
}

pub fn build_intervals_events_next_7_days_full(
    plan: &PlanFile,
    config: &AthleteConfig,
    runner_config: Option<&RunnerConfig>,
    sport_settings: &[IntervalsSportSetting],
    today: NaiveDate,
) -> Vec<IntervalsWorkoutEvent> {
    sessions_in_next_7_days(&plan.sessions, today)
        .into_iter()
        .map(|s| {
            build_intervals_workout_event_full(
                s,
                config,
                runner_config,
                sport_settings,
                plan.envelope.walk_hr_cap_bpm,
            )
        })
        .collect()
}

pub fn build_intervals_workout_event(
    session: &PlanSession,
    config: &AthleteConfig,
) -> IntervalsWorkoutEvent {
    build_intervals_workout_event_full(session, config, None, &[], None)
}

pub fn build_intervals_workout_event_with_runner(
    session: &PlanSession,
    config: &AthleteConfig,
    runner_config: Option<&RunnerConfig>,
) -> IntervalsWorkoutEvent {
    build_intervals_workout_event_full(session, config, runner_config, &[], None)
}

pub fn build_intervals_workout_event_full(
    session: &PlanSession,
    config: &AthleteConfig,
    runner_config: Option<&RunnerConfig>,
    sport_settings: &[IntervalsSportSetting],
    walk_hr_cap_bpm: Option<i32>,
) -> IntervalsWorkoutEvent {
    let workout = build_structured_workout(session, Some(config), runner_config);
    let sport_type = intervals_sport_type(session);
    let is_swim = sport_type == "Swim";
    let effective_max_hr =
        resolve_effective_max_hr(sport_type, sport_settings, config, runner_config);

    let combined_text = [
        session.title.as_deref(),
        session.purpose.as_deref(),
        session.notes.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" ");

    let explicit_pace = parse_pace_target_seconds_per_km(&combined_text);
    let is_pace_targeted = workout.sport == FitWorkoutSport::Running
        && (matches!(
            session.session_type,
            RunTypology::SpeedIntervals | RunTypology::TempoVt2
        ) || explicit_pace.is_some()
            || workout.steps.iter().any(|s| {
                s.intensity == FitWorkoutIntensity::Active
                    && s.target_type == FitWorkoutTargetType::Speed
            }));

    let is_open_strength_or_mobility = matches!(
        session.session_type,
        RunTypology::Strength | RunTypology::MobilityRecovery
    ) && session.hr_cap_bpm <= 0;

    let hr_cap = resolved_intervals_hr_cap(session, config, runner_config);
    let easy_cap = resolved_easy_hr_cap(Some(config), runner_config, hr_cap);
    let walk_cap = resolved_walk_hr_cap(session, hr_cap, walk_hr_cap_bpm);

    let format_run_hr_target = |high_bpm: i32| -> String {
        let clamped_high = high_bpm.clamp(95, 220);
        let clamped_low = (clamped_high - 15).max(90);
        format_intervals_hr_percent_range(clamped_low, clamped_high, effective_max_hr)
    };

    let format_walk_hr_target = |high_bpm: i32| -> String {
        let clamped_high = high_bpm.clamp(90, 220);
        let clamped_low = (clamped_high - 20).max(85);
        format_intervals_hr_percent_range(clamped_low, clamped_high, effective_max_hr)
    };

    let format_pace_target = |pair: Option<(i32, i32)>| -> String {
        if let Some((fast, slow)) = pair {
            return format!(
                "{}:{:02}-{}:{:02}/km Pace",
                fast / 60,
                fast % 60,
                slow / 60,
                slow % 60
            );
        }
        if let Some(vt2) = runner_config.and_then(|r| r.vt2_pace_sec_per_km) {
            if (120..=900).contains(&vt2) {
                let fast = (vt2 - 5).max(120);
                let slow = (vt2 + 5).min(900);
                return format!(
                    "{}:{:02}-{}:{:02}/km Pace",
                    fast / 60,
                    fast % 60,
                    slow / 60,
                    slow % 60
                );
            }
        }
        if session.session_type == RunTypology::TempoVt2 {
            "Z4 Pace".to_string()
        } else {
            "Z5 Pace".to_string()
        }
    };

    let main_hr_target = format_run_hr_target(hr_cap);
    let easy_hr_target = format_run_hr_target(easy_cap);
    let walk_hr_target = format_walk_hr_target(walk_cap);

    let mut sections: Vec<String> = Vec::new();

    if !is_swim && !is_pace_targeted {
        if let Some(walk_run) = resolve_walk_run_spec(session) {
            if walk_run.warmup_minutes > 0 {
                let wu_dur = format_intervals_time_seconds(walk_run.warmup_minutes * 60, false);
                sections.push(format!("Warmup\n- {wu_dur} {walk_hr_target} intensity=warmup"));
            }
            let run_dur = format_walk_run_duration(walk_run.run_seconds);
            let walk_dur = format_walk_run_duration(walk_run.walk_seconds);
            sections.push(
                [
                    format!("Main Set {}x", walk_run.reps),
                    format!("- Run {run_dur} {main_hr_target}"),
                    format!("- Walk {walk_dur} {walk_hr_target} intensity=recovery"),
                ]
                .join("\n"),
            );
            if walk_run.cooldown_minutes > 0 {
                let cd_dur = format_intervals_time_seconds(walk_run.cooldown_minutes * 60, false);
                sections.push(format!(
                    "Cooldown\n- {cd_dur} {walk_hr_target} intensity=cooldown"
                ));
            }

            let date_prefix: String = session.date.chars().take(10).collect();
            return IntervalsWorkoutEvent {
                category: "WORKOUT".to_string(),
                start_date_local: format!("{date_prefix}T00:00:00"),
                sport_type: sport_type.to_string(),
                name: session.resolved_title(),
                description: sections.join("\n\n"),
                external_id: intervals_external_id(session),
            };
        }
    }

    let blocks = resolve_interval_blocks(session);
    if !blocks.is_empty() {
        let total_min = resolved_planned_duration_minutes(session);
        let warmup_ms: u32 = if total_min >= 40 { 600_000 } else { 300_000 };
        let cooldown_ms: u32 = if total_min >= 40 { 600_000 } else { 300_000 };
        let warmup_dur =
            format_intervals_duration(FitWorkoutDurationType::Time, warmup_ms, is_swim);
        let cooldown_dur =
            format_intervals_duration(FitWorkoutDurationType::Time, cooldown_ms, is_swim);

        if is_pace_targeted || is_swim {
            sections.push(format!("Warmup\n- {warmup_dur} intensity=warmup"));
        } else {
            sections.push(format!(
                "Warmup\n- {warmup_dur} {easy_hr_target} intensity=warmup"
            ));
        }

        let block_count = blocks.len();
        for (idx, block) in blocks.iter().enumerate() {
            let header = if block_count > 1 {
                format!("Main Set {} {}x", idx + 1, block.reps)
            } else {
                format!("Main Set {}x", block.reps)
            };
            let work_dur = format_intervals_duration(
                if block.is_distance {
                    FitWorkoutDurationType::Distance
                } else {
                    FitWorkoutDurationType::Time
                },
                block.duration_value,
                is_swim,
            );
            let rest_dur = format_intervals_duration(
                if block.recovery_is_distance {
                    FitWorkoutDurationType::Distance
                } else {
                    FitWorkoutDurationType::Time
                },
                block.recovery_value,
                is_swim,
            );
            let work_line = if is_swim || is_open_strength_or_mobility {
                format!("- {work_dur}")
            } else if is_pace_targeted {
                let target = format_pace_target(block.local_pace.or(explicit_pace));
                format!("- {work_dur} {target}")
            } else {
                format!("- {work_dur} {main_hr_target}")
            };
            let rest_line = format!("- {rest_dur} intensity=rest");
            sections.push([header, work_line, rest_line].join("\n"));
            if let Some(set_rest_ms) = block.post_block_rest_ms {
                if idx + 1 < block_count {
                    let set_rest_dur = format_intervals_duration(
                        FitWorkoutDurationType::Time,
                        set_rest_ms,
                        is_swim,
                    );
                    sections.push(format!("Rest\n- {set_rest_dur} intensity=rest"));
                }
            }
        }

        if is_pace_targeted || is_swim {
            sections.push(format!("Cooldown\n- {cooldown_dur} intensity=cooldown"));
        } else {
            sections.push(format!(
                "Cooldown\n- {cooldown_dur} {easy_hr_target} intensity=cooldown"
            ));
        }
    } else if workout.steps.len() >= 3 {
        for step in &workout.steps {
            let dur = format_intervals_duration(step.duration_type, step.duration_value, is_swim);
            match step.intensity {
                FitWorkoutIntensity::Warmup => {
                    if is_pace_targeted || is_swim {
                        sections.push(format!("Warmup\n- {dur} intensity=warmup"));
                    } else {
                        sections.push(format!("Warmup\n- {dur} {easy_hr_target} intensity=warmup"));
                    }
                }
                FitWorkoutIntensity::Cooldown => {
                    if is_pace_targeted || is_swim {
                        sections.push(format!("Cooldown\n- {dur} intensity=cooldown"));
                    } else {
                        sections.push(format!(
                            "Cooldown\n- {dur} {easy_hr_target} intensity=cooldown"
                        ));
                    }
                }
                _ => {
                    if is_swim || is_open_strength_or_mobility {
                        sections.push(format!("Main Set\n- {dur}"));
                    } else if is_pace_targeted {
                        sections.push(format!(
                            "Main Set\n- {dur} {}",
                            format_pace_target(explicit_pace)
                        ));
                    } else {
                        sections.push(format!("Main Set\n- {dur} {main_hr_target}"));
                    }
                }
            }
        }
    } else {
        let (dur_type, dur_val) = workout
            .steps
            .first()
            .map(|s| (s.duration_type, s.duration_value))
            .unwrap_or((FitWorkoutDurationType::Open, 0));
        let dur = format_intervals_duration(dur_type, dur_val, is_swim);
        if is_swim || is_open_strength_or_mobility {
            sections.push(format!("Main Set\n- {dur}"));
        } else if is_pace_targeted {
            sections.push(format!(
                "Main Set\n- {dur} {}",
                format_pace_target(explicit_pace)
            ));
        } else {
            sections.push(format!("Main Set\n- {dur} {main_hr_target}"));
        }
    }

    let date_prefix: String = session.date.chars().take(10).collect();
    IntervalsWorkoutEvent {
        category: "WORKOUT".to_string(),
        start_date_local: format!("{date_prefix}T00:00:00"),
        sport_type: sport_type.to_string(),
        name: session.resolved_title(),
        description: sections.join("\n\n"),
        external_id: intervals_external_id(session),
    }
}

struct WalkRunSpec {
    reps: u32,
    run_seconds: u32,
    walk_seconds: u32,
    warmup_minutes: u32,
    cooldown_minutes: u32,
}

fn resolved_walk_hr_cap(
    session: &PlanSession,
    run_hr_cap: i32,
    explicit_walk_hr_cap_bpm: Option<i32>,
) -> i32 {
    if let Some(cap) = explicit_walk_hr_cap_bpm.filter(|&v| v > 0) {
        return cap;
    }
    let candidates = [
        session.notes.as_deref(),
        session.purpose.as_deref(),
        session.title.as_deref(),
    ]
    .into_iter()
    .flatten()
    .chain(session.alternatives.iter().map(String::as_str));

    for text in candidates {
        let lower = text.to_ascii_lowercase();
        if let Some(walk_pos) = lower.find("walk") {
            let tail = &lower[walk_pos..];
            let segment_end = tail
                .find(['.', '\n', ';'])
                .unwrap_or(tail.len());
            let slice = &tail[..segment_end];
            if let Some(bpm_pos) = slice.find("bpm") {
                let before_bpm = slice[..bpm_pos].trim_end();
                let digits_rev: String = before_bpm
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if !digits_rev.is_empty() {
                    let digits: String = digits_rev.chars().rev().collect();
                    if let Ok(bpm) = digits.parse::<i32>() {
                        if (85..=170).contains(&bpm) {
                            return bpm;
                        }
                    }
                }
            }
        }
    }
    (run_hr_cap - 13).max(95)
}

fn resolve_walk_run_spec(session: &PlanSession) -> Option<WalkRunSpec> {
    for candidate in [
        session.notes.as_deref(),
        session.purpose.as_deref(),
        session.title.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .filter(|s| !s.is_empty())
    {
        if let Some(parsed) = parse_explicit_walk_run_pattern(candidate, session) {
            return Some(parsed);
        }
    }

    if session.session_type != RunTypology::RunWalkReentry {
        return None;
    }
    let total_min = resolved_planned_duration_minutes(session).max(6) as u32;
    let has_wu_cd = total_min >= 16;
    let wu = if has_wu_cd { 5 } else { 0 };
    let cd = if has_wu_cd { 5 } else { 0 };
    let main_min = total_min.saturating_sub(wu + cd).max(6);
    let reps = ((main_min as f64) / 3.0).round().max(2.0) as u32;
    Some(WalkRunSpec {
        reps,
        run_seconds: 120,
        walk_seconds: 60,
        warmup_minutes: wu,
        cooldown_minutes: cd,
    })
}

fn parse_explicit_walk_run_pattern(text: &str, session: &PlanSession) -> Option<WalkRunSpec> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let len = bytes.len();

    let skip_ws = |mut pos: usize| -> usize {
        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        pos
    };

    let parse_word_at = |pos: usize, words: &[&str]| -> Option<usize> {
        for &w in words {
            if lower[pos..].starts_with(w) {
                let end = pos + w.len();
                if end == len || !bytes[end].is_ascii_alphanumeric() {
                    return Some(end);
                }
            }
        }
        None
    };

    let parse_time_at = |pos: usize| -> Option<(u32, usize)> {
        let mut p = pos;
        if p >= len || !bytes[p].is_ascii_digit() {
            return None;
        }
        let num_start = p;
        let mut saw_dot = false;
        while p < len && (bytes[p].is_ascii_digit() || (!saw_dot && bytes[p] == b'.')) {
            if bytes[p] == b'.' {
                saw_dot = true;
            }
            p += 1;
        }
        let val = lower[num_start..p].parse::<f64>().ok()?;
        if val <= 0.0 || !val.is_finite() {
            return None;
        }
        p = skip_ws(p);
        if p >= len {
            return None;
        }
        // Check prime '\'' or UTF-8 right single quote ’ (E2 80 99)
        let is_minute_unit = if bytes[p] == b'\'' {
            p += 1;
            true
        } else if p + 2 < len && bytes[p] == 0xE2 && bytes[p + 1] == 0x80 && bytes[p + 2] == 0x99 {
            p += 3;
            true
        } else {
            let u_start = p;
            while p < len && bytes[p].is_ascii_alphabetic() {
                p += 1;
            }
            if u_start == p || (p < len && bytes[p].is_ascii_alphabetic()) {
                return None;
            }
            let unit = &lower[u_start..p];
            if matches!(unit, "min" | "mins" | "minute" | "minutes" | "m") {
                true
            } else if matches!(unit, "sec" | "secs" | "second" | "seconds" | "s") {
                return Some(((val.round() as u32).max(5), p));
            } else {
                return None;
            }
        };

        if !is_minute_unit {
            return None;
        }
        let mut total_secs = (val * 60.0).round() as u32;
        let save_p = p;
        let p2 = skip_ws(p);
        if p2 < len && bytes[p2].is_ascii_digit() {
            let s_start = p2;
            let mut sp = p2;
            while sp < len && bytes[sp].is_ascii_digit() {
                sp += 1;
            }
            if let Ok(extra_secs) = lower[s_start..sp].parse::<u32>() {
                let sp2 = skip_ws(sp);
                if sp2 < len && bytes[sp2] == b'"' {
                    total_secs += extra_secs;
                    p = sp2 + 1;
                } else if sp2 + 2 < len
                    && bytes[sp2] == 0xE2
                    && bytes[sp2 + 1] == 0x80
                    && bytes[sp2 + 2] == 0x9D
                {
                    total_secs += extra_secs;
                    p = sp2 + 3;
                } else {
                    let su_start = sp2;
                    let mut su_end = su_start;
                    while su_end < len && bytes[su_end].is_ascii_alphabetic() {
                        su_end += 1;
                    }
                    let su = &lower[su_start..su_end];
                    if matches!(su, "sec" | "secs" | "second" | "seconds" | "s")
                        && (su_end == len || !bytes[su_end].is_ascii_alphanumeric())
                    {
                        total_secs += extra_secs;
                        p = su_end;
                    } else {
                        p = save_p;
                    }
                }
            }
        }
        Some((total_secs.max(5), p))
    };

    let parse_clause_at = |pos: usize, tags: &[&str]| -> Option<(u32, usize)> {
        let p = skip_ws(pos);
        if let Some(after_tag) = parse_word_at(p, tags) {
            let p2 = skip_ws(after_tag);
            if let Some((secs, after_time)) = parse_time_at(p2) {
                return Some((secs, after_time));
            }
        }
        if let Some((secs, after_time)) = parse_time_at(p) {
            let p2 = skip_ws(after_time);
            if let Some(after_tag) = parse_word_at(p2, tags) {
                return Some((secs, after_tag));
            }
        }
        None
    };

    let skip_sep = |pos: usize| -> Option<usize> {
        let p = skip_ws(pos);
        if p >= len {
            return None;
        }
        if matches!(bytes[p], b'/' | b'+' | b',' | b'-' | b'&') {
            return Some(skip_ws(p + 1));
        }
        if lower[p..].starts_with("w/") {
            return Some(skip_ws(p + 2));
        }
        if let Some(after_w) = parse_word_at(p, &["with", "and"]) {
            return Some(skip_ws(after_w));
        }
        None
    };

    // Pattern A: explicit reps e.g. "6x (2m run / 1m walk)", "4x 3m run + 1m30s walk"
    let mut i = 0;
    while i < len {
        if !bytes[i].is_ascii_digit() || (i > 0 && bytes[i - 1].is_ascii_alphanumeric()) {
            i += 1;
            continue;
        }
        let r_start = i;
        while i < len && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let Ok(reps) = lower[r_start..i].parse::<u32>() else {
            continue;
        };
        if !(2..=50).contains(&reps) {
            continue;
        }
        let mut j = skip_ws(i);
        if j < len && bytes[j] == b'x' {
            j += 1;
        } else if j + 1 < len && bytes[j] == 0xC3 && bytes[j + 1] == 0x97 {
            j += 2;
        } else {
            continue;
        }
        j = skip_ws(j);
        if j < len && bytes[j] == b'(' {
            j = skip_ws(j + 1);
        }
        if let Some((run_secs, after_run)) = parse_clause_at(j, &["run", "jog"]) {
            if let Some(after_sep) = skip_sep(after_run) {
                if let Some((walk_secs, _after_walk)) =
                    parse_clause_at(after_sep, &["walk", "rest", "rec", "recovery"])
                {
                    let total_min = resolved_planned_duration_minutes(session).max(1) as f64;
                    let main_min = ((reps * (run_secs + walk_secs)) as f64) / 60.0;
                    let has_wu_cd =
                        session.target.duration_min.is_empty() || (total_min - main_min >= 6.0);
                    return Some(WalkRunSpec {
                        reps,
                        run_seconds: run_secs,
                        walk_seconds: walk_secs,
                        warmup_minutes: if has_wu_cd { 5 } else { 0 },
                        cooldown_minutes: if has_wu_cd { 5 } else { 0 },
                    });
                }
            }
        }
    }

    // Pattern B: implicit reps e.g. "run 3' / walk 1'"
    let mut k = 0;
    while k < len {
        if k > 0 && bytes[k - 1].is_ascii_alphanumeric() {
            k += 1;
            continue;
        }
        if let Some((run_secs, after_run)) = parse_clause_at(k, &["run", "jog"]) {
            if let Some(after_sep) = skip_sep(after_run) {
                if let Some((walk_secs, _)) = parse_clause_at(after_sep, &["walk"]) {
                    let total_min = resolved_planned_duration_minutes(session).max(6) as u32;
                    let has_wu_cd = session.target.duration_min.is_empty() || total_min >= 16;
                    let wu = if has_wu_cd { 5 } else { 0 };
                    let cd = if has_wu_cd { 5 } else { 0 };
                    let main_sec = (total_min.saturating_sub(wu + cd) * 60).max(run_secs + walk_secs);
                    let reps = ((main_sec as f64) / ((run_secs + walk_secs) as f64))
                        .round()
                        .clamp(2.0, 30.0) as u32;
                    return Some(WalkRunSpec {
                        reps,
                        run_seconds: run_secs,
                        walk_seconds: walk_secs,
                        warmup_minutes: wu,
                        cooldown_minutes: cd,
                    });
                }
            }
        }
        k += 1;
    }

    None
}

struct IntervalsBlockSpec {
    reps: u32,
    is_distance: bool,
    duration_value: u32,
    recovery_is_distance: bool,
    recovery_value: u32,
    local_pace: Option<(i32, i32)>,
    post_block_rest_ms: Option<u32>,
}

fn resolve_interval_blocks(session: &PlanSession) -> Vec<IntervalsBlockSpec> {
    let mut best: Vec<IntervalsBlockSpec> = Vec::new();
    for candidate in [
        session.notes.as_deref(),
        session.purpose.as_deref(),
        session.title.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .filter(|s| !s.is_empty())
    {
        let parsed = parse_all_interval_blocks(candidate);
        if parsed.len() > best.len() {
            best = parsed;
        }
    }
    best
}

fn parse_all_interval_blocks(text: &str) -> Vec<IntervalsBlockSpec> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut raw_matches: Vec<(usize, usize, u32, bool, u32, f64)> = Vec::new();
    let mut i = 0;

    while i < len {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let match_start = i;
        while i < len && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let Ok(reps) = text[match_start..i].parse::<u32>() else {
            continue;
        };
        if !(2..=50).contains(&reps) {
            continue;
        }
        let mut j = i;
        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < len && (bytes[j] == b'x' || bytes[j] == b'X') {
            j += 1;
        } else if j + 1 < len && bytes[j] == 0xC3 && bytes[j + 1] == 0x97 {
            j += 2;
        } else {
            continue;
        }
        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let val_start = j;
        let mut saw_dot = false;
        while j < len && (bytes[j].is_ascii_digit() || (!saw_dot && bytes[j] == b'.')) {
            if bytes[j] == b'.' {
                saw_dot = true;
            }
            j += 1;
        }
        if val_start == j {
            continue;
        }
        let Ok(raw_val) = text[val_start..j].parse::<f64>() else {
            continue;
        };
        if raw_val <= 0.0 || !raw_val.is_finite() {
            continue;
        }
        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let unit_start = j;
        while j < len && bytes[j].is_ascii_alphabetic() {
            j += 1;
        }
        if unit_start == j || (j < len && bytes[j].is_ascii_alphanumeric()) {
            continue;
        }
        let unit = text[unit_start..j].to_ascii_lowercase();
        let (is_distance, duration_value, work_sec_est) = match unit.as_str() {
            "km" => (true, (raw_val * 100_000.0).round() as u32, raw_val * 300.0),
            "m" if raw_val > 30.0 => (
                true,
                (raw_val * 100.0).round() as u32,
                (raw_val / 1000.0) * 300.0,
            ),
            "m" | "min" | "mins" | "minute" | "minutes" => {
                (false, (raw_val * 60_000.0).round() as u32, raw_val * 60.0)
            }
            "sec" | "secs" | "s" => (false, (raw_val * 1_000.0).round() as u32, raw_val),
            _ => continue,
        };

        raw_matches.push((match_start, j, reps, is_distance, duration_value, work_sec_est));
        i = j;
    }

    let mut specs = Vec::new();
    for (idx, &(match_start, match_end, reps, is_distance, duration_value, work_sec_est)) in
        raw_matches.iter().enumerate()
    {
        let segment_end = raw_matches.get(idx + 1).map(|m| m.0).unwrap_or(len);
        let trailing = &text[match_end..segment_end];
        let (raw_rec_is_dist, raw_rec_val) =
            parse_recovery_duration(trailing, work_sec_est, is_distance, duration_value);
        let (rec_is_dist, rec_val) = if raw_rec_is_dist && raw_rec_val <= 3_000 {
            let mins = (raw_rec_val as f64) / 100.0;
            (false, (mins * 60_000.0).round() as u32)
        } else {
            (raw_rec_is_dist, raw_rec_val)
        };
        let local_pace = parse_pace_target_seconds_per_km(trailing);

        let prefix_start = text[..match_start]
            .char_indices()
            .rev()
            .nth(23)
            .map(|(p, _)| p)
            .unwrap_or(0);
        let set_count = parse_leading_set_multiplier(&text[prefix_start..match_start]);
        let set_rest_ms = if set_count > 1 { Some(180_000) } else { None };

        for set_idx in 0..set_count {
            specs.push(IntervalsBlockSpec {
                reps,
                is_distance,
                duration_value,
                recovery_is_distance: rec_is_dist,
                recovery_value: rec_val,
                local_pace,
                post_block_rest_ms: if set_idx + 1 < set_count {
                    set_rest_ms
                } else {
                    None
                },
            });
        }
    }
    specs
}

fn parse_leading_set_multiplier(prefix: &str) -> usize {
    let trimmed = prefix.trim_end();
    let lower = trimmed.to_ascii_lowercase();
    let tail_stripped = if let Some(s) = lower.strip_suffix("sets of") {
        s.trim_end()
    } else if let Some(s) = lower.strip_suffix("set of") {
        s.trim_end()
    } else if let Some(s) = lower.strip_suffix("sets") {
        s.trim_end()
    } else if let Some(s) = lower.strip_suffix("set") {
        s.trim_end()
    } else if let Some(s) = lower.strip_suffix("x(") {
        s.trim_end()
    } else if let Some(s) = lower.strip_suffix("x (") {
        s.trim_end()
    } else {
        return 1;
    };

    let digits_rev: String = tail_stripped
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits_rev.is_empty() {
        return 1;
    }
    let digits: String = digits_rev.chars().rev().collect();
    let Ok(n) = digits.parse::<usize>() else {
        return 1;
    };
    if (2..=10).contains(&n) {
        n
    } else {
        1
    }
}

fn parse_pace_target_seconds_per_km(text: &str) -> Option<(i32, i32)> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let len = bytes.len();

    let parse_mmss_at = |pos: usize| -> Option<(i32, usize)> {
        let mut idx = pos;
        if idx >= len || !bytes[idx].is_ascii_digit() {
            return None;
        }
        let m_start = idx;
        while idx < len && bytes[idx].is_ascii_digit() && idx - m_start < 2 {
            idx += 1;
        }
        if idx >= len || bytes[idx] != b':' {
            return None;
        }
        let mins = lower[m_start..idx].parse::<i32>().ok()?;
        idx += 1;
        if idx + 2 > len || !bytes[idx].is_ascii_digit() || !bytes[idx + 1].is_ascii_digit() {
            return None;
        }
        let secs = lower[idx..idx + 2].parse::<i32>().ok()?;
        if secs >= 60 {
            return None;
        }
        idx += 2;
        if idx < len && bytes[idx].is_ascii_digit() {
            return None;
        }
        Some((mins * 60 + secs, idx))
    };

    let mut i = 0;
    while i < len {
        if let Some((sec_a, after_a)) = parse_mmss_at(i) {
            let mut j = after_a;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let has_dash = if j < len && bytes[j] == b'-' {
                j += 1;
                true
            } else if j + 2 < len && bytes[j] == 0xE2 && bytes[j + 1] == 0x80 && bytes[j + 2] == 0x93
            {
                j += 3;
                true
            } else {
                false
            };

            if has_dash {
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if let Some((sec_b, after_b)) = parse_mmss_at(j) {
                    let mut k = after_b;
                    while k < len && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if k < len && bytes[k] == b'/' {
                        k += 1;
                        while k < len && bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if lower[k..].starts_with("km") {
                            let fast = sec_a.min(sec_b);
                            let slow = sec_a.max(sec_b);
                            if (120..=900).contains(&fast) && (120..=900).contains(&slow) {
                                return Some((fast, slow));
                            }
                        }
                    }
                }
            } else if j < len && bytes[j] == b'/' {
                let mut k = j + 1;
                while k < len && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if lower[k..].starts_with("km") && (120..=900).contains(&sec_a) {
                    return Some(((sec_a - 10).max(120), (sec_a + 10).min(900)));
                }
            }
        }
        i += 1;
    }

    None
}

fn format_walk_run_duration(secs_input: u32) -> String {
    let secs = secs_input.max(1);
    if secs < 60 {
        format!("{secs}s")
    } else if secs % 60 == 0 {
        format!("{}m", secs / 60)
    } else {
        format!("{}m{}s", secs / 60, secs % 60)
    }
}

fn format_intervals_time_seconds(secs_input: u32, is_swim: bool) -> String {
    let secs = secs_input.max(1);
    if is_swim {
        if secs < 60 {
            return format!("{secs}s");
        }
        if secs % 60 == 0 {
            return format!("{}m0s", secs / 60);
        }
        return format!("{}m{}s", secs / 60, secs % 60);
    }
    if secs < 60 || (secs < 180 && secs % 60 != 0) {
        format!("{secs}s")
    } else if secs % 60 == 0 {
        format!("{}m", secs / 60)
    } else {
        format!("{}m{}s", secs / 60, secs % 60)
    }
}

fn format_intervals_duration(
    dur_type: FitWorkoutDurationType,
    dur_val: u32,
    is_swim: bool,
) -> String {
    match dur_type {
        FitWorkoutDurationType::Distance => {
            let meters = ((dur_val as f64) / 100.0).round().max(1.0) as u32;
            if meters >= 2000 && meters % 1000 == 0 {
                format!("{}km", meters / 1000)
            } else if meters >= 2000 && meters % 100 == 0 {
                format!("{:.1}km", (meters as f64) / 1000.0)
            } else {
                format!("{meters}mtr")
            }
        }
        FitWorkoutDurationType::Time => {
            let secs = ((dur_val as f64) / 1000.0).round().max(1.0) as u32;
            format_intervals_time_seconds(secs, is_swim)
        }
        FitWorkoutDurationType::Open | FitWorkoutDurationType::RepeatUntilStepsCmplt => {
            "Press lap".to_string()
        }
    }
}

fn map_intervals_http_error(status: reqwest::StatusCode, body: &str) -> String {
    match status.as_u16() {
        401 => "HTTP 401 Unauthorized — check your Intervals.icu API key.".to_string(),
        403 => "HTTP 403 Forbidden — check Intervals.icu API permissions and Garmin Connect upload toggle.".to_string(),
        429 => "HTTP 429 Rate limited by Intervals.icu — please retry in a moment.".to_string(),
        code => {
            let snippet: String = body.trim().chars().take(200).collect();
            if snippet.is_empty() {
                format!("Intervals.icu returned HTTP {code}.")
            } else {
                format!("Intervals.icu returned HTTP {code} ({snippet}).")
            }
        }
    }
}

pub fn parse_intervals_athlete_json(text: &str) -> Result<IntervalsAthleteInfo, String> {
    #[derive(Deserialize)]
    struct RawSportSetting {
        #[serde(default)]
        types: Vec<String>,
        max_hr: Option<serde_json::Value>,
        lthr: Option<serde_json::Value>,
    }

    #[derive(Deserialize)]
    struct RawAthlete {
        id: Option<String>,
        name: Option<String>,
        firstname: Option<String>,
        lastname: Option<String>,
        #[serde(rename = "sportSettings", default)]
        sport_settings: Vec<RawSportSetting>,
    }

    let parse_opt_int = |v: Option<serde_json::Value>| -> Option<i32> {
        let val = v?;
        if let Some(i) = val.as_i64() {
            return Some(i as i32);
        }
        if let Some(f) = val.as_f64() {
            return Some(f.round() as i32);
        }
        None
    };

    let parsed: RawAthlete = serde_json::from_str(text)
        .map_err(|e| format!("Unexpected response from Intervals.icu: {e}"))?;
    let id = parsed
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("0")
        .to_string();
    let full_name = [parsed.firstname.as_deref(), parsed.lastname.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let name = parsed
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| if full_name.is_empty() { None } else { Some(full_name) })
        .unwrap_or_else(|| id.clone());

    let sport_settings = parsed
        .sport_settings
        .into_iter()
        .map(|s| IntervalsSportSetting {
            types: s.types,
            max_hr: parse_opt_int(s.max_hr),
            lthr: parse_opt_int(s.lthr),
        })
        .collect();

    Ok(IntervalsAthleteInfo {
        id,
        name,
        sport_settings,
    })
}

pub async fn get_or_fetch_intervals_sport_settings(
    api_key: &str,
) -> Result<Vec<IntervalsSportSetting>, String> {
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        return Err("Intervals.icu API key not configured. Add it in Settings.".to_string());
    }
    if let Some(cached) = cached_intervals_sport_settings(trimmed) {
        return Ok(cached);
    }
    let info = test_intervals_connection(trimmed).await?;
    Ok(info.sport_settings)
}

pub async fn test_intervals_connection(api_key: &str) -> Result<IntervalsAthleteInfo, String> {
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        return Err("Intervals.icu API key not configured. Add it in Settings.".to_string());
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| format!("Failed to initialize HTTP client: {e}"))?;

    let resp = client
        .get(format!("{INTERVALS_ICU_BASE_URL}/athlete/0"))
        .header("Authorization", intervals_basic_auth_header(trimmed))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("Offline or network unreachable: {e}"))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(map_intervals_http_error(status, &text));
    }

    let info = parse_intervals_athlete_json(&text)?;
    cache_intervals_sport_settings(trimmed, info.sport_settings.clone());
    Ok(info)
}

pub async fn push_intervals_workouts(
    events: &[IntervalsWorkoutEvent],
    api_key: &str,
) -> Result<IntervalsPushResult, String> {
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        return Err("Intervals.icu API key not configured. Add it in Settings.".to_string());
    }
    if events.is_empty() {
        return Err("No planned workouts found in the selected window.".to_string());
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| format!("Failed to initialize HTTP client: {e}"))?;

    let resp = client
        .post(format!("{INTERVALS_ICU_BASE_URL}/athlete/0/events/bulk?upsert=true"))
        .header("Authorization", intervals_basic_auth_header(trimmed))
        .header("Accept", "application/json")
        .json(events)
        .send()
        .await
        .map_err(|e| format!("Offline or network unreachable: {e}"))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(map_intervals_http_error(status, &text));
    }

    Ok(IntervalsPushResult {
        pushed_count: events.len(),
        external_ids: events.iter().map(|e| e.external_id.clone()).collect(),
    })
}
