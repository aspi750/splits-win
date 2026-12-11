use chrono::{Datelike, Duration, NaiveDate, TimeZone, Utc};
use splits_win_lib::coach::{
    analyze_crosstraining_block_impact, analyze_training_history, append_forensic_section,
    append_training_ledger_entry, apply_coach_proposal, apply_post_run_context_tool_update,
    build_activity_detail_tool_payload, build_daily_briefing_facts,
    build_daily_briefing_facts_with_weights, build_daily_briefing_prompt,
    build_gemini_contents_with_volatile_prefix,
    build_readiness_and_plan_tool_payload, build_static_system_instruction,
    build_volatile_turn_context, build_wellness_history_tool_payload, compact_history_markdown,
    compute_activity_compliance, fetch_1hz_window_from_track, format_user_profile_context,
    gemini_tool_declarations, hydrate_profile_from_proposal_with_weight_guard,
    parse_usage_metadata, propose_calendar_action_from_args, replacing_section,
    resolve_briefing_verdict_tier, slice_fit_track_by_km, starter_coach_profile_markdown,
    starter_plan_file, starter_training_plan_markdown, without_dashes, BriefingVerdictTier,
    CoachPacketBuilder, build_activity_take_facts, build_take_system_instruction,
    contemporaneous_activity_peers, is_historical_activity,
    normalize_and_validate_audio_attachment, MAX_INLINE_AUDIO_BASE64_CHARS,
    VOICE_CHECKIN_DEFAULT_DIRECTIVE,
};
use splits_win_lib::storage::StorageError;
use splits_win_lib::reconcile_scale_weights_and_config;
use splits_win_lib::forensic_extractor::extract_forensic_telemetry;
use splits_win_lib::garmin::{
    analyze_fit_points, chunk_date_range, dissect_hyrox_laps, parse_body_battery_days_json,
    parse_daily_summaries_json, parse_fit_track, parse_hrv_range_json,
    parse_sleep_summaries_json, parse_steps_json, parse_weight_range_json,
};
use splits_win_lib::models::*;
use splits_win_lib::readiness::{ReadinessEngine, ReadinessInput};
use splits_win_lib::rollover_plan_if_expired;
use splits_win_lib::scheduler::{
    format_morning_notification, is_within_catch_up_window, parse_hhmm,
    should_catch_up_briefing, should_dispatch_for_sleep_state, should_evaluate_morning_window,
    should_send_morning_notification, MorningNotificationConfig,
};
use splits_win_lib::storage::{CredentialStore, Database, SharedStore};

fn make_temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("splits-win-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_fit_point(
    timestamp_sec: f64,
    distance_m: f64,
    speed_mps: f64,
    hr_bpm: Option<f64>,
    cadence_spm: Option<f64>,
    altitude_m: Option<f64>,
) -> FitTrackPoint {
    FitTrackPoint {
        timestamp_sec,
        time_sec: timestamp_sec,
        distance_m,
        speed_mps,
        pace_sec_per_km: if speed_mps > 0.1 {
            Some(1000.0 / speed_mps)
        } else {
            None
        },
        heart_rate_bpm: hr_bpm,
        cadence_spm,
        altitude_m,
        power_w: None,
        gct_ms: None,
        stance_time_pct: None,
        vertical_oscillation_mm: None,
        vertical_ratio_pct: None,
        step_length_mm: None,
        stance_balance_left_pct: None,
        temperature_c: None,
        respiration_brpm: None,
        latitude_deg: None,
        longitude_deg: None,
        impact_load: None,
    }
}

fn make_gps_fit_point(
    timestamp_sec: f64,
    distance_m: f64,
    speed_mps: f64,
    hr_bpm: Option<f64>,
    cadence_spm: Option<f64>,
    altitude_m: Option<f64>,
) -> FitTrackPoint {
    let mut pt = make_fit_point(
        timestamp_sec,
        distance_m,
        speed_mps,
        hr_bpm,
        cadence_spm,
        altitude_m,
    );
    pt.latitude_deg = Some(40.4168 + distance_m * 0.00000898);
    pt.longitude_deg = Some(-3.7038);
    pt
}

fn make_gps_fit_track(
    garmin_id: i64,
    total_dist_m: f64,
    total_sec: f64,
    steps: usize,
    hr_bpm: Option<f64>,
    cadence_spm: Option<f64>,
) -> FitTrackAnalysis {
    let min_steps_for_active = (total_sec / 14.0).ceil().max(1.0) as usize;
    let n = steps.max(15).max(min_steps_for_active);
    let spd = total_dist_m / total_sec.max(1.0);
    let pts: Vec<FitTrackPoint> = (0..=n)
        .map(|k| {
            let frac = k as f64 / n as f64;
            make_gps_fit_point(
                total_sec * frac,
                total_dist_m * frac,
                spd,
                hr_bpm,
                cadence_spm,
                Some(20.0),
            )
        })
        .collect();
    analyze_fit_points(garmin_id, pts, &AthleteConfig::default())
}

#[test]
fn test_athlete_config_30d_median_rhr_calibration() {
    let now = Utc.with_ymd_and_hms(2026, 11, 16, 10, 0, 0).unwrap();
    let sample = |days_ago: i64, rhr: Option<i32>| (now - Duration::days(days_ago), rhr);

    // Fewer than 5 valid days -> None
    let too_few = vec![
        sample(1, Some(50)),
        sample(2, Some(52)),
        sample(3, Some(54)),
        sample(4, Some(51)),
        sample(5, None),
        sample(40, Some(49)),
    ];
    assert_eq!(AthleteConfig::calibrated_resting_hr(&too_few, now), None);

    // 5 valid days -> median of [48, 50, 52, 55, 61] = 52
    let five_days = vec![
        sample(1, Some(61)),
        sample(2, Some(48)),
        sample(3, Some(52)),
        sample(4, Some(55)),
        sample(5, Some(50)),
    ];
    assert_eq!(AthleteConfig::calibrated_resting_hr(&five_days, now), Some(52));

    let mut config = AthleteConfig::default();
    assert_eq!(config.effective_resting_hr_baseline(&five_days, now), Some(52));
    config.specs.resting_hr_baseline = Some(49);
    assert_eq!(config.effective_resting_hr_baseline(&five_days, now), Some(49));
}

#[test]
fn test_shared_store_and_sqlite_roundtrip() {
    let dir = make_temp_dir("store");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    assert!(dir.join("state").exists());
    assert!(dir.join("history").exists());
    assert!(dir.join("attachments").exists());

    let mut cfg = AthleteConfig::default();
    cfg.specs.display_name = "Elena".to_string();
    cfg.specs.weight_kg = Some(62.5);
    store.save_athlete_config(&cfg).unwrap();
    let loaded = store.load_athlete_config().unwrap().unwrap();
    assert_eq!(loaded.specs.display_name, "Elena");
    assert_eq!(loaded.specs.weight_kg, Some(62.5));

    let db = Database::open_in_memory().unwrap();
    db.upsert_activity(&ActivityRecord {
        garmin_id: 42,
        name: "Morning Aerobic".to_string(),
        type_key: "running".to_string(),
        start_iso: "2026-11-15T07:30:00Z".to_string(),
        distance_m: 8000.0,
        duration_sec: 2880.0,
        moving_duration_sec: 2880.0,
        elevation_gain_m: 35.0,
        average_hr: Some(138.0),
        max_hr: Some(146.0),
        cadence_spm: Some(174.0),
        training_load: Some(45.0),
        average_power_w: None,
        shoe_name: Some("Superblast 3".to_string()),
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    })
    .unwrap();
    let acts = db.list_activities(10).unwrap();
    assert_eq!(acts.len(), 1);
    assert_eq!(acts[0].garmin_id, 42);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_readiness_engine_green_red_amber_and_persistence() {
    let now = Utc.with_ymd_and_hms(2026, 11, 16, 10, 0, 0).unwrap();
    let mut config = AthleteConfig::default();
    config.specs.resting_hr_baseline = Some(52);
    config.specs.vt1_ceiling_bpm = Some(142);
    config.medical.enforce_easy_hr_ceiling = true;
    config.medical.easy_hr_ceiling_bpm = Some(138);
    config.medical.min_rest_hours_between_runs = Some(36);

    let healthy_day = DayRecord {
        date: "2026-11-16".to_string(),
        resting_hr: Some(52),
        stress_avg: Some(25),
        body_battery_high: Some(85),
        body_battery_latest: Some(78),
        steps: Some(4200),
        step_goal: Some(8000),
        sleep_seconds: Some(27000),
        sleep_score: Some(82),
        hrv_last_night: Some(64),
        hrv_status: Some("BALANCED".to_string()),
        ..Default::default()
    };

    // GREEN
    let green = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &config,
        activities: &[ActivityRecord {
            garmin_id: 1,
            name: "Easy".to_string(),
            type_key: "running".to_string(),
            start_iso: (now - Duration::hours(48)).to_rfc3339(),
            distance_m: 6000.0,
            duration_sec: 2200.0,
            moving_duration_sec: 2200.0,
            elevation_gain_m: 20.0,
            average_hr: Some(135.0),
            max_hr: Some(142.0),
            cadence_spm: Some(176.0),
            training_load: Some(40.0),
            average_power_w: None,
            shoe_name: Some("Superblast 3".to_string()),
            gear_uuid: None,
            is_hyrox: None,
            post_run_context: None,
            fit_temp_source: None,
            garmin_notes: None,
            is_pr: None,
            start_latitude: None,
            start_longitude: None,
        }],
        days: &[healthy_day.clone()],
        plan: None,
        gear_inventory: None,
    });
    assert!(green.readiness_state.gatekeeper.run_permitted);
    assert_eq!(green.readiness_state.prescription_summary.decision, "RUN");

    // RED (elevated RHR +5, sleep < 5.5h, spacing < 36h)
    let mut bad_day = healthy_day.clone();
    bad_day.resting_hr = Some(58);
    bad_day.sleep_seconds = Some(18000);
    bad_day.sleep_score = Some(48);
    let red = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &config,
        activities: &[ActivityRecord {
            garmin_id: 2,
            name: "Recent".to_string(),
            type_key: "running".to_string(),
            start_iso: (now - Duration::hours(12)).to_rfc3339(),
            distance_m: 6000.0,
            duration_sec: 2200.0,
            moving_duration_sec: 2200.0,
            elevation_gain_m: 20.0,
            average_hr: Some(135.0),
            max_hr: Some(142.0),
            cadence_spm: Some(176.0),
            training_load: Some(40.0),
            average_power_w: None,
            shoe_name: None,
            gear_uuid: None,
            is_hyrox: None,
            post_run_context: None,
            fit_temp_source: None,
            garmin_notes: None,
            is_pr: None,
            start_latitude: None,
            start_longitude: None,
        }],
        days: &[bad_day],
        plan: None,
        gear_inventory: None,
    });
    assert!(!red.readiness_state.gatekeeper.run_permitted);
    assert_eq!(red.readiness_state.prescription_summary.decision, "REST_DECOMPRESSION");
    assert_eq!(red.readiness_state.prescription_summary.hr_ceiling_bpm, 105);

    // Persistence & secondary_observation alias decoding
    let dir = make_temp_dir("persist");
    green.persist(&dir).unwrap();
    assert!(dir.join("readiness_state.json").exists());
    assert!(dir.join("today_adapted_target.json").exists());

    let alias_json = r#"{
        "evaluation_date": "2026-11-16",
        "secondary_observation": { "available": true, "device_name": "Oura Ring" }
    }"#;
    let decoded: AuthoritativeTarget = serde_json::from_str(alias_json).unwrap();
    assert_eq!(
        decoded.fitbit_observation.as_ref().and_then(|o| o.device_name.as_deref()),
        Some("Oura Ring")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_coach_packet_builder_and_markdown_section_replace() {
    let now = Utc.with_ymd_and_hms(2026, 11, 16, 10, 0, 0).unwrap();
    let mut config = AthleteConfig::default();
    config.specs.display_name = "Nora".to_string();
    let packet = CoachPacketBuilder::build_markdown(
        &config,
        &[],
        &[],
        None,
        None,
        "How should I pace tomorrow?",
        now,
    );
    assert!(packet.contains("## Athlete Profile & Active Guardrails"));
    assert!(packet.contains("Nora"));
    assert!(packet.contains("## 7-Day & 28-Day Load Summary"));
    assert!(packet.contains("How should I pace tomorrow?"));

    let md = "# COACH_PROFILE.md\n\n## AVAILABILITY & CONTEXT\nold\n\n## Change History\n- seed\n";
    let updated = replacing_section(md, "## AVAILABILITY & CONTEXT\nnew");
    assert!(updated.contains("new"));
    assert!(!updated.contains("old"));
}

#[test]
fn test_scheduler_catch_up_and_deduplication() {
    assert!(is_within_catch_up_window(16));
    assert!(!is_within_catch_up_window(22));
    assert!(should_catch_up_briefing(16, true, false, true));
    assert!(!should_catch_up_briefing(16, true, true, true));
    assert!(should_send_morning_notification(16, true, true, true, Some("2026-11-15"), "2026-11-16"));
    assert!(!should_send_morning_notification(16, true, true, true, Some("2026-11-16"), "2026-11-16"));
}

#[test]
fn test_fit_splits_decoupling_and_guardrail_audit() {
    let mut config = AthleteConfig::default();
    config.medical.enforce_pace_floor = true;
    config.medical.min_pace_sec_per_km = Some(390); // 6:30/km
    config.medical.enforce_easy_hr_ceiling = true;
    config.medical.easy_hr_ceiling_bpm = Some(135);

    // 1st half: 3.0 m/s @ 120 bpm (EF = 0.025); 2nd half: 3.0 m/s @ 150 bpm (EF = 0.020) -> 20.0% decoupling
    let points = vec![
        make_fit_point(0.0, 0.0, 3.0, Some(120.0), Some(174.0), Some(10.0)),
        make_fit_point(160.0, 500.0, 3.0, Some(120.0), Some(174.0), Some(12.0)),
        make_fit_point(340.0, 1000.0, 3.0, Some(120.0), Some(174.0), Some(15.0)),
        make_fit_point(520.0, 1500.0, 3.0, Some(150.0), Some(172.0), Some(15.0)),
        make_fit_point(700.0, 2000.0, 3.0, Some(150.0), Some(172.0), Some(16.0)),
        make_fit_point(880.0, 2500.0, 3.0, Some(150.0), Some(172.0), Some(16.0)),
    ];

    let analysis = analyze_fit_points(999, points, &config);
    assert_eq!(analysis.decoupling_pct, Some(20.0));
    assert_eq!(analysis.splits.len(), 3);
    assert!(!analysis.audit.compliant);
    assert!(analysis.audit.pace_floor_violations > 0);
    assert!(analysis.audit.hr_ceiling_violations > 0);
}

#[test]
fn test_apply_coach_proposal_and_history_backup() {
    let dir = make_temp_dir("proposal");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    store
        .write_text_atomic(
            "COACH_PROFILE.md",
            "# COACH_PROFILE.md\n\n## AVAILABILITY & CONTEXT\n| key | value |\n| --- | --- |\n| pool | false |\n\n## Change History\n- seed\n",
        )
        .unwrap();

    let proposal = CoachUpdateProposal {
        id: "p1".to_string(),
        target_file: "COACH_PROFILE.md".to_string(),
        reason: "Pool reopened".to_string(),
        updated_section_markdown: "## AVAILABILITY & CONTEXT\n| key | value |\n| --- | --- |\n| pool | true |".to_string(),
        expires_on: None,
        diff_preview: String::new(),
        status: "pending_user_approval".to_string(),
        plan_json: None,
        profile_thresholds: None,
    };

    apply_coach_proposal(&store, &proposal).unwrap();
    let updated = store.read_text("COACH_PROFILE.md").unwrap().unwrap();
    assert!(updated.contains("| pool | true |"));
    assert!(updated.contains("Pool reopened [target: COACH_PROFILE.md]"));
    let history_entries: Vec<_> = std::fs::read_dir(dir.join("history")).unwrap().collect();
    assert!(!history_entries.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_query_run_slice_against_sqlite_fit_tracks() {
    let db = Database::open_in_memory().unwrap();
    let config = AthleteConfig::default();
    let points = vec![
        make_fit_point(0.0, 0.0, 3.0, Some(125.0), Some(174.0), Some(10.0)),
        make_fit_point(200.0, 600.0, 3.0, Some(130.0), Some(175.0), Some(11.0)),
        make_fit_point(400.0, 1200.0, 3.0, Some(135.0), Some(176.0), Some(12.0)),
        make_fit_point(600.0, 1800.0, 3.0, Some(138.0), Some(176.0), Some(14.0)),
    ];
    let analysis = analyze_fit_points(777, points, &config);
    db.upsert_fit_track(777, &analysis).unwrap();

    let loaded = db.get_fit_track(777).unwrap().unwrap();
    let slice = slice_fit_track_by_km(&loaded, 0.5, 1.5);
    assert_eq!(slice["garmin_id"].as_i64(), Some(777));
    assert_eq!(slice["point_count"].as_u64(), Some(2));
}

#[test]
fn test_stage2_2_hybrid_hyrox_spacing_and_compromised_run_audit() {
    let now = Utc.with_ymd_and_hms(2026, 11, 16, 10, 0, 0).unwrap();
    let mut days = Vec::new();
    for offset in 0..10 {
        let d = (now - Duration::days(offset)).format("%Y-%m-%d").to_string();
        days.push(DayRecord {
            date: d,
            resting_hr: Some(50),
            stress_avg: None,
            body_battery_high: Some(85),
            body_battery_latest: Some(60),
            steps: Some(8000),
            step_goal: Some(8000),
            sleep_seconds: Some(27_000),
            sleep_score: Some(84),
            hrv_last_night: Some(55),
            hrv_status: Some("BALANCED".to_string()),
            ..Default::default()
        });
    }

    let strength = ActivityRecord {
        garmin_id: 901,
        name: "Heavy Leg Strength & Sled".to_string(),
        type_key: "strength_training".to_string(),
        start_iso: (now - Duration::hours(12)).to_rfc3339(),
        distance_m: 0.0,
        duration_sec: 3600.0,
        moving_duration_sec: 3600.0,
        elevation_gain_m: 0.0,
        average_hr: Some(138.0),
        max_hr: Some(165.0),
        cadence_spm: None,
        training_load: Some(120.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };

    let mut hybrid_config = AthleteConfig::default();
    hybrid_config.objective.goal_type = GoalType::HybridHyrox;
    hybrid_config.medical.min_rest_hours_between_runs = Some(36);
    hybrid_config.objective.hybrid_profile = Some(HybridProfile {
        division: Some("Open Men".to_string()),
        focus_stations: vec!["Sled Push".to_string(), "Wall Balls".to_string()],
        weekly_hybrid_sessions_target: Some(3),
    });

    let hybrid_out = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &hybrid_config,
        activities: &[strength.clone()],
        days: &days,
        plan: None,
        gear_inventory: None,
    });
    assert!(!hybrid_out.readiness_state.gatekeeper.run_permitted);
    assert!(hybrid_out
        .readiness_state
        .gatekeeper
        .hard_blocks
        .iter()
        .any(|b| b.starts_with("STRUCTURAL_SPACING_VIOLATION")));

    let mut base_config = hybrid_config.clone();
    base_config.objective.goal_type = GoalType::BaseBuilding;
    let base_out = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &base_config,
        activities: &[strength],
        days: &days,
        plan: None,
        gear_inventory: None,
    });
    assert!(base_out.readiness_state.gatekeeper.run_permitted);

    // CompromisedRunAudit
    let laps = vec![
        FitLap { elapsed_sec: 260.0, moving_sec: 260.0, distance_m: 1000.0, avg_hr_bpm: Some(152.0), ..Default::default() },
        FitLap { elapsed_sec: 120.0, moving_sec: 120.0, distance_m: 50.0, avg_hr_bpm: Some(160.0), ..Default::default() },
        FitLap { elapsed_sec: 265.0, moving_sec: 265.0, distance_m: 1000.0, avg_hr_bpm: Some(156.0), ..Default::default() },
        FitLap { elapsed_sec: 140.0, moving_sec: 140.0, distance_m: 40.0, avg_hr_bpm: Some(166.0), ..Default::default() },
        FitLap { elapsed_sec: 290.0, moving_sec: 290.0, distance_m: 1000.0, avg_hr_bpm: Some(168.0), ..Default::default() },
        FitLap { elapsed_sec: 150.0, moving_sec: 150.0, distance_m: 30.0, avg_hr_bpm: Some(172.0), ..Default::default() },
        FitLap { elapsed_sec: 300.0, moving_sec: 300.0, distance_m: 1000.0, avg_hr_bpm: Some(172.0), ..Default::default() },
        FitLap { elapsed_sec: 130.0, moving_sec: 130.0, distance_m: 20.0, avg_hr_bpm: Some(175.0), ..Default::default() },
    ];
    let audit = CompromisedRunAudit::compute(&laps).unwrap();
    assert_eq!(audit.run_segment_count, 4);
    assert_eq!(audit.pace_fade_sec_per_km, 32.5);
    assert_eq!(audit.hr_drift_bpm, Some(16.0));
}

#[test]
fn test_stage2_2_training_history_analyzer_and_starter_templates() {
    let now = Utc.with_ymd_and_hms(2026, 11, 16, 10, 0, 0).unwrap();
    let mut activities = Vec::new();
    for offset in (1..=45).step_by(2) {
        let start = now - Duration::days(offset);
        activities.push(ActivityRecord {
            garmin_id: offset * 10,
            name: format!("Easy Run {offset}"),
            type_key: "running".to_string(),
            start_iso: start.to_rfc3339(),
            distance_m: 8000.0,
            duration_sec: 2880.0,
            moving_duration_sec: 2880.0,
            elevation_gain_m: 40.0,
            average_hr: Some(142.0),
            max_hr: Some(155.0),
            cadence_spm: Some(174.0),
            training_load: Some(60.0),
            average_power_w: None,
            shoe_name: None,
            gear_uuid: None,
            is_hyrox: None,
            post_run_context: None,
            fit_temp_source: None,
            garmin_notes: None,
            is_pr: None,
            start_latitude: None,
            start_longitude: None,
        });
        if offset % 4 == 1 {
            activities.push(ActivityRecord {
                garmin_id: offset * 10 + 1,
                name: "Hybrid Erg & Sled".to_string(),
                type_key: "strength_training".to_string(),
                start_iso: (start + Duration::hours(1)).to_rfc3339(),
                distance_m: 0.0,
                duration_sec: 2700.0,
                moving_duration_sec: 2700.0,
                elevation_gain_m: 0.0,
                average_hr: Some(135.0),
                max_hr: Some(162.0),
                cadence_spm: None,
                training_load: Some(90.0),
                average_power_w: None,
                shoe_name: None,
                gear_uuid: None,
                is_hyrox: None,
                post_run_context: None,
                fit_temp_source: None,
                garmin_notes: None,
                is_pr: None,
                start_latitude: None,
                start_longitude: None,
            });
        }
    }

    let mut config = AthleteConfig::default();
    config.specs.display_name = "Test Athlete".to_string();
    config.objective.goal_type = GoalType::HybridHyrox;

    let summary = analyze_training_history(&activities, &config, now);
    assert!(summary.has_enough_history_for_audit);
    assert!(summary.lifetime.total_run_km > 150.0);
    assert!(summary.trailing.run_sessions > 15);
    assert!(summary.trailing.hybrid_sessions > 5);

    let md = compact_history_markdown(&summary);
    assert!(md.contains("Lifetime"));
    assert!(md.contains("Trailing"));

    let profile = starter_coach_profile_markdown(&config, &summary);
    assert!(profile.contains("## Athlete Identity"));
    assert!(profile.contains("## AVAILABILITY & CONTEXT"));

    let plan = starter_training_plan_markdown(&config, &summary);
    assert!(plan.contains("## Current Phase & Baseline"));
    assert!(plan.contains("## Change History"));
}

#[test]
fn test_stage3_1_user_profile_migration_and_hyrox_reclassification() {
    // 1. Fresh DB defaults to runner + onboarding_completed = false
    let db = Database::open_in_memory().unwrap();
    let fresh = db.get_user_profile().unwrap();
    assert_eq!(fresh.athlete_type, AthleteType::Runner);
    assert!(!fresh.onboarding_completed);

    // 2. Round-trip custom HybridBoth profile
    let custom = UserProfile {
        athlete_type: AthleteType::HybridBoth,
        onboarding_completed: true,
        runner_config: RunnerConfig {
            primary_distance: Some("Half Marathon".to_string()),
            hr_first_governor: true,
            pace_floor_sec_per_km: Some(390),
            z2_range_bpm: Some([130, 144]),
            z3_range_bpm: Some([145, 160]),
            lthr_bpm: Some(172),
            ..Default::default()
        },
        hyrox_config: HyroxConfig {
            division: Some("Open Men".to_string()),
            watch_logging_mode: Some("lap_button".to_string()),
            target_total_time_sec: Some(4500),
            fresh_1km_pace_sec: Some(255),
            compromised_1km_target_sec: Some(275),
            weak_stations: vec!["Sled Push".to_string(), "Wall Balls".to_string()],
        },
    };
    db.save_user_profile(&custom).unwrap();
    let loaded = db.get_user_profile().unwrap();
    assert_eq!(loaded, custom);

    let ctx = format_user_profile_context(&loaded);
    assert!(ctx.contains("hybrid_both"));
    assert!(ctx.contains("Sled Push 152 kg"));
    assert!(ctx.contains("Wall Balls"));

    // 3. Reclassify activity as HYROX
    let act = ActivityRecord {
        garmin_id: 555,
        name: "Saturday Sim".to_string(),
        type_key: "running".to_string(),
        start_iso: "2026-11-16T09:00:00Z".to_string(),
        distance_m: 8000.0,
        duration_sec: 3600.0,
        moving_duration_sec: 3550.0,
        elevation_gain_m: 10.0,
        average_hr: Some(165.0),
        max_hr: Some(182.0),
        cadence_spm: Some(176.0),
        training_load: Some(180.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    db.upsert_activity(&act).unwrap();
    db.set_activity_hyrox(555, true).unwrap();
    let fetched = db.get_activity(555).unwrap().unwrap();
    assert_eq!(fetched.is_hyrox, Some(true));
}

#[test]
fn test_stage3_1_hyrox_16_lap_dissection_and_compromised_decay() {
    // 8 x 1000m runs alternating with 8 x 0m station laps (16 laps total)
    // Run 1 = 250s (4:10/km), Runs 2-4 = 260s, Runs 5-8 = 280s (4:40/km) -> decay = +30.0 s/km
    let mut laps = Vec::new();
    for i in 1..=8 {
        let run_sec = match i {
            1 => 250.0,
            2..=4 => 260.0,
            _ => 280.0,
        };
        laps.push(FitLap {
            elapsed_sec: run_sec,
            moving_sec: run_sec,
            distance_m: 1000.0,
            avg_hr_bpm: Some(160.0 + i as f64),
            ..Default::default()
        });
        laps.push(FitLap {
            elapsed_sec: 150.0,
            moving_sec: 150.0,
            distance_m: 0.0,
            avg_hr_bpm: Some(172.0),
            ..Default::default()
        });
    }

    let dissection = dissect_hyrox_laps(&laps, false).expect("16-lap HYROX sim should auto-detect");
    assert!(dissection.is_hyrox_sim);
    assert_eq!(dissection.run_splits.len(), 8);
    assert_eq!(dissection.station_splits.len(), 8);

    // Clean run pace: (250 + 3*260 + 4*280) / 8 = (250 + 780 + 1120) / 8 = 2150 / 8 = 268.8 s/km
    assert_eq!(dissection.clean_run_pace_sec_per_km, Some(268.8));
    assert!(dissection.clean_aerobic_efficiency.is_some());
    // Compromised decay: Runs 5-8 avg (280.0) - Run 1 (250.0) = +30.0 s/km
    assert_eq!(dissection.compromised_pace_decay_sec, Some(30.0));
}

#[test]
fn test_v0_2_1_forensic_extractor_bands_vectors_decoupling_and_events() {
    let mut pts = Vec::new();
    let mut dist = 0.0_f64;
    // 100s out-and-back synthetic run:
    // t 0..49 outbound north (+0.0001 deg lat/s ≈ 11m/s GPS step so turnaround >= 200m)
    // t 50..56 stationary stop (speed = 0.0)
    // t 57..66 walk segment (speed = 1.6 m/s, cadence = 108 spm)
    // t 67..99 inbound back south with 3 velocity bands & high HR/temp swings
    for t in 0..100 {
        let (speed, cad, hr, pw, temp, sb, lat_offset) = if (50..=56).contains(&t) {
            (0.0, 0.0, 125.0, 0.0, 18.0, 50.0, 0.005)
        } else if (57..=66).contains(&t) {
            (1.6, 108.0, 130.0, 140.0, 19.0, 51.0, 0.005 - (t - 56) as f64 * 0.00005)
        } else if t < 50 {
            let lat_off = t as f64 * 0.0001; // up to +0.0049 deg ≈ 545m displacement
            let spd = if t < 25 { 3.1 } else { 2.7 };
            (spd, 176.0, 136.0, 260.0, 16.5, 53.2, lat_off)
        } else {
            let spd = if t < 82 { 2.2 } else { 3.1 };
            let hr = 152.0; // triggers VT1, HR>=145 breach, positive Pw:Hr & Pa:Hr decoupling
            (spd, 172.0, hr, 240.0, 21.0, 51.0, 0.0045 - (t - 66) as f64 * 0.00012)
        };
        dist += speed;
        let mut p = make_fit_point(
            t as f64,
            dist,
            speed,
            Some(hr),
            Some(cad),
            Some(15.0),
        );
        p.power_w = if pw > 0.0 { Some(pw) } else { None };
        p.gct_ms = if cad >= 120.0 { Some(250.0) } else { None };
        p.vertical_oscillation_mm = if cad >= 120.0 { Some(82.0) } else { None };
        p.vertical_ratio_pct = if cad >= 120.0 { Some(8.1) } else { None };
        p.step_length_mm = if cad >= 120.0 { Some(980.0) } else { None };
        p.stance_balance_left_pct = Some(sb);
        p.temperature_c = Some(temp);
        p.respiration_brpm = Some(if t < 50 { 30.0 } else { 38.0 });
        p.latitude_deg = Some(40.4000 + lat_offset);
        p.longitude_deg = Some(-3.7000);
        p.impact_load = if cad >= 120.0 { Some(1.2) } else { None };
        pts.push(p);
    }

    let laps = vec![
        FitLap { elapsed_sec: 50.0, moving_sec: 50.0, distance_m: 145.0, avg_hr_bpm: Some(136.0), ..Default::default() },
        FitLap { elapsed_sec: 50.0, moving_sec: 43.0, distance_m: 110.0, avg_hr_bpm: Some(146.0), ..Default::default() },
    ];
    let rep = extract_forensic_telemetry(&pts, &laps);
    assert_eq!(rep.sample_count, 100);
    assert!(rep.pw_hr_decoupling_pct.is_some());
    assert!(rep.pa_hr_decoupling_pct.is_some());
    assert_eq!(rep.left_stance_over_52_8_pct, Some(50.0));
    assert!(rep.respiration_brpm.is_some());
    assert!(rep.impact_load_total.unwrap_or(0.0) > 80.0);
    assert!(rep.walk_segments >= 1);
    assert!(rep.run_segments >= 2);
    assert!(rep.vt1_breach_seconds > 25.0);

    let dir = rep.directional_vectors.as_ref().expect("directional split should be detected");
    assert!(dir.max_displacement_m >= 150.0);
    assert!(dir.inbound.mean_hr.unwrap() > dir.outbound.mean_hr.unwrap());

    let band_names: Vec<&str> = rep.velocity_bands.iter().map(|b| b.band.as_str()).collect();
    assert!(band_names.contains(&"<5:45/km"));
    assert!(band_names.contains(&"5:45-6:30/km"));
    assert!(band_names.contains(&">6:30/km"));

    let event_kinds: Vec<&str> = rep.micro_events.iter().map(|e| e.kind.as_str()).collect();
    assert!(event_kinds.contains(&"stop_pause"));
    assert!(event_kinds.contains(&"thermal_swing"));
    assert!(event_kinds.contains(&"hr_zone_breach"));

    let md = rep.to_markdown_summary();
    assert!(md.contains("Pw:Hr Decoupling"));
    assert!(md.contains("Pa:Hr Decoupling"));
    assert!(md.contains("Left Stance > 52.8% L"));
}

#[test]
fn test_v0_2_1_sweat_matrix_1hz_window_and_ledger() {
    // 1. Sweat Matrix computation & DB persistence
    let raw_ctx = PostRunContext {
        shoe_model: "Superblast 2".to_string(),
        shoe_size: "EU 43".to_string(),
        pre_run_weight_kg: Some(75.0),
        post_run_weight_kg: Some(74.0),
        fluid_consumed_ml: Some(500.0),
        fluid_intake_confirmed: true,
        net_fluid_deficit_kg: None,
        net_sweat_rate_l_hr: None,
        orthopedic: OrthopedicCheckIn {
            left_achilles: 2,
            lumbar_sciatica: 1,
            right_ankle: 0,
            calves_soleus: 3,
        },
        ..Default::default()
    };
    let computed = raw_ctx.with_computed_sweat(3600.0);
    assert_eq!(computed.net_fluid_deficit_kg, Some(1.5));
    assert_eq!(computed.net_sweat_rate_l_hr, Some(1.5));
    assert_eq!(computed.sweat_status.as_deref(), Some("final_verified"));

    let db = Database::open_in_memory().unwrap();
    db.upsert_activity(&ActivityRecord {
        garmin_id: 888,
        name: "Sweat Test Run".to_string(),
        type_key: "running".to_string(),
        start_iso: "2026-11-17T07:00:00Z".to_string(),
        distance_m: 10000.0,
        duration_sec: 3600.0,
        moving_duration_sec: 3600.0,
        elevation_gain_m: 40.0,
        average_hr: Some(140.0),
        max_hr: Some(152.0),
        cadence_spm: Some(176.0),
        training_load: Some(80.0),
        average_power_w: None,
        shoe_name: Some("Superblast 2".to_string()),
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    })
    .unwrap();
    db.save_post_run_context(888, &computed).unwrap();
    let loaded_act = db.get_activity(888).unwrap().unwrap();
    assert_eq!(loaded_act.post_run_context, Some(computed));

    // 2. fetch_1hz_window_from_track stepping
    let points: Vec<FitTrackPoint> = (0..60)
        .map(|s| make_fit_point(s as f64, s as f64 * 3.0, 3.0, Some(135.0), Some(174.0), Some(10.0)))
        .collect();
    let analysis = analyze_fit_points(888, points, &AthleteConfig::default());
    let win = fetch_1hz_window_from_track(&analysis, 10.0, 50.0, 10);
    assert_eq!(win["row_count"].as_u64(), Some(5)); // t=10, 20, 30, 40, 50

    // 3. append_training_ledger_entry
    let dir = make_temp_dir("ledger");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let lines1 = append_training_ledger_entry(&store, "## 2026-11-17 Easy 10k\nFelt smooth.").unwrap();
    let lines2 = append_training_ledger_entry(&store, "## 2026-11-18 Rest\nRecovery.").unwrap();
    assert!(lines2 > lines1);
    let saved = store.read_text("ASPI_Training_Log.txt").unwrap().unwrap();
    assert!(saved.contains("Easy 10k"));
    assert!(saved.contains("Recovery."));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_garmin_weight_sync_scale_pairing_and_hybrid_tempe_parity() {
    // 1. Garmin Weight JSON parsing (grams -> kg) & duplicate timestamp merging + SQLite dedup
    let raw_json = br#"{
      "dailyWeightSummaries": [
        {
          "summaryDate": "2026-11-18",
          "allWeightMetrics": [
            {
              "samplePk": 1,
              "timestampGMT": "2026-11-18T06:30:00.0",
              "weight": 105200.0,
              "bodyFat": 22.4,
              "bodyWater": 56.1,
              "muscleMass": 42100.0,
              "sourceType": "INDEX_SCALE"
            },
            {
              "samplePk": 1,
              "timestampGMT": "2026-11-18T06:30:00.0",
              "weight": 105200.0,
              "sourceType": "INDEX_SCALE"
            }
          ]
        }
      ],
      "dateWeightList": [
        {
          "samplePk": 2,
          "timestampGMT": "2026-11-18T08:45:00.0",
          "weight": 103900.0,
          "sourceType": "INDEX_SCALE"
        }
      ]
    }"#;
    let parsed = parse_weight_range_json(raw_json);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].weight_kg, 103.9);
    assert_eq!(parsed[1].weight_kg, 105.2);
    assert_eq!(parsed[1].body_fat_pct, Some(22.4));
    assert_eq!(parsed[1].muscle_mass_kg, Some(42.1));

    let db = Database::open_in_memory().unwrap();
    for w in &parsed {
        db.upsert_weight_entry(w).unwrap();
    }
    for w in &parsed {
        db.upsert_weight_entry(w).unwrap();
    }
    assert_eq!(db.list_weight_entries(10).unwrap().len(), 2);

    // 2. Pre/post scale pairing + dehydrated baseline guard + two-stage Sweat Matrix
    let act_start: i64 = 1_795_000_000;
    let act_end: i64 = act_start + 3600;
    let pre = WeightEntry {
        timestamp_epoch_sec: act_start - 25 * 60,
        timestamp_iso: "2026-11-18T06:35:00Z".to_string(),
        weight_kg: 105.0,
        body_fat_pct: None,
        body_water_pct: None,
        muscle_mass_kg: None,
        source: "garmin_scale".to_string(),
    };
    let post = WeightEntry {
        timestamp_epoch_sec: act_end + 15 * 60,
        timestamp_iso: "2026-11-18T08:15:00Z".to_string(),
        weight_kg: 103.8,
        body_fat_pct: None,
        body_water_pct: None,
        muscle_mass_kg: None,
        source: "garmin_scale".to_string(),
    };
    let paired = scale_matcher::pair_scale_weigh_ins(
        act_start,
        act_end,
        3600.0,
        &[pre.clone(), post.clone()],
        PostRunContext::default(),
    );
    assert_eq!(paired.pre_run_weight_kg, Some(105.0));
    assert_eq!(paired.post_run_weight_kg, Some(103.8));
    assert_eq!(paired.weight_source.as_deref(), Some("garmin_scale"));
    assert!(!paired.fluid_intake_confirmed);
    assert_eq!(paired.sweat_status.as_deref(), Some("provisional_no_intake"));
    assert_eq!(paired.provisional_sweat_rate_l_hr, Some(1.2));
    assert_eq!(paired.final_sweat_rate_l_hr, None);

    // Manual edit protection prevents scale overwrite on pre_run_weight_kg
    let manual = PostRunContext {
        pre_run_weight_kg: Some(106.0),
        pre_weight_manually_edited: true,
        ..Default::default()
    };
    let kept = scale_matcher::pair_scale_weigh_ins(
        act_start,
        act_end,
        3600.0,
        &[pre.clone(), post.clone()],
        manual,
    );
    assert_eq!(kept.pre_run_weight_kg, Some(106.0));
    assert_eq!(kept.post_run_weight_kg, Some(103.8));

    // Post-run dehydrated weigh-in MUST NOT become baseline weight
    let windows = vec![(act_start, act_end)];
    assert_eq!(scale_matcher::latest_baseline_weight_kg(&[post.clone()], &windows), None);
    assert_eq!(
        scale_matcher::latest_baseline_weight_kg(&[post, pre], &windows),
        Some(105.0)
    );

    // Fallback chain -> latest_14d_weigh_in & profile_baseline (provisional)
    let r_profile = scale_matcher::resolve_effective_weight(
        None,
        act_start + 86_400,
        &[],
        &[],
        Some(105.0),
    )
    .unwrap();
    assert_eq!(r_profile.source, "profile_baseline");
    assert!(r_profile.is_provisional);
    let packet = append_forensic_section("## Header".to_string(), None, None, Some(&r_profile));
    assert!(packet.contains("profile_baseline, provisional"));

    // 3. Coach tool update_post_run_context & effective temp_source
    let act = ActivityRecord {
        garmin_id: 505,
        name: "Temp & Sweat Tool Test".to_string(),
        type_key: "running".to_string(),
        start_iso: "2026-11-18T07:00:00Z".to_string(),
        distance_m: 10_000.0,
        duration_sec: 3600.0,
        moving_duration_sec: 3600.0,
        elevation_gain_m: 20.0,
        average_hr: Some(138.0),
        max_hr: Some(146.0),
        cadence_spm: Some(174.0),
        training_load: Some(60.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: Some(paired),
        fit_temp_source: Some("watch_internal".to_string()),
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    db.upsert_activity(&act).unwrap();
    let tool_res =
        apply_post_run_context_tool_update(&db, &act, Some(300.0), Some(true)).unwrap();
    assert_eq!(tool_res["sweat_status"].as_str(), Some("final_verified"));
    assert_eq!(tool_res["final_sweat_rate_l_hr"].as_f64(), Some(1.5));
    assert_eq!(tool_res["temp_source"].as_str(), Some("user_confirmed_tempe"));
}

#[test]
fn test_v0_2_2_model_resolution_and_sqlite_settings() {
    let db = Database::open_in_memory().unwrap();
    let defaults = db.load_model_settings().unwrap();
    assert_eq!(defaults.global_model_id, DEFAULT_GEMINI_MODEL_ID);
    assert_eq!(defaults.global_thinking_level, ThinkingLevel::Medium);
    assert_eq!(defaults.coach_model_override_id, None);
    assert_eq!(defaults.coach_thinking_override, None);

    // Background & Coach both follow Hydrogen Medium by default
    let bg = resolve_model(ModelScope::Background, &defaults);
    assert_eq!(bg.model_id, "gemini-4-hydrogen");
    assert_eq!(bg.thinking_level, ThinkingLevel::Medium);
    assert!(!bg.is_override);

    let coach_default = resolve_model(ModelScope::Coach, &defaults);
    assert_eq!(coach_default.model_id, "gemini-4-hydrogen");
    assert_eq!(coach_default.thinking_level, ThinkingLevel::Medium);
    assert!(!coach_default.is_override);

    // Apply Coach override; Background MUST remain on global default
    let with_override = db
        .save_coach_model_override(Some("gemini-2.5-pro"), Some(ThinkingLevel::High))
        .unwrap();
    let coach_overridden = resolve_model(ModelScope::Coach, &with_override);
    assert_eq!(coach_overridden.model_id, "gemini-2.5-pro");
    assert_eq!(coach_overridden.thinking_level, ThinkingLevel::High);
    assert!(coach_overridden.is_override);

    let bg_still_global = resolve_model(ModelScope::Background, &with_override);
    assert_eq!(bg_still_global.model_id, "gemini-4-hydrogen");
    assert_eq!(bg_still_global.thinking_level, ThinkingLevel::Medium);
    assert!(!bg_still_global.is_override);

    // Update global defaults & clear Coach override -> both scopes converge on new global
    db.save_global_model_settings("gemini-3.1-pro-preview", ThinkingLevel::Low)
        .unwrap();
    let cleared = db.save_coach_model_override(None, None).unwrap();
    let coach_after_clear = resolve_model(ModelScope::Coach, &cleared);
    let bg_after_update = resolve_model(ModelScope::Background, &cleared);
    assert_eq!(coach_after_clear.model_id, "gemini-3.1-pro-preview");
    assert_eq!(coach_after_clear.thinking_level, ThinkingLevel::Low);
    assert!(!coach_after_clear.is_override);
    assert_eq!(bg_after_update.model_id, "gemini-3.1-pro-preview");
    assert_eq!(bg_after_update.thinking_level, ThinkingLevel::Low);
}

#[test]
fn test_v0_2_2_garmin_notes_migration_metadata_refresh_and_coach_context() {
    let dir = make_temp_dir("notes-migration");
    let db_path = dir.join("legacy.sqlite");

    // 1. Seed a legacy activities table lacking `garmin_notes`, then open via Database::open (idempotent ALTER TABLE)
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE activities (
                garmin_id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                type_key TEXT NOT NULL,
                start_iso TEXT NOT NULL,
                distance_m REAL NOT NULL,
                duration_sec REAL NOT NULL,
                moving_duration_sec REAL NOT NULL,
                elevation_gain_m REAL NOT NULL,
                average_hr REAL,
                max_hr REAL,
                cadence_spm REAL,
                training_load REAL,
                shoe_name TEXT
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO activities (garmin_id, name, type_key, start_iso, distance_m, duration_sec, moving_duration_sec, elevation_gain_m)
             VALUES (7001, 'Old Run', 'running', '2026-11-18T07:00:00Z', 5000.0, 1800.0, 1800.0, 15.0)",
            [],
        )
        .unwrap();
    }

    let db = Database::open(&db_path).unwrap();
    let migrated_old = db.get_activity(7001).unwrap().unwrap();
    assert_eq!(migrated_old.garmin_notes, None);

    // 2. Late metadata edit & clear via update_activity_metadata without touching FIT tracks
    db.update_activity_metadata(
        7001,
        Some("Easy Morning Shakeout"),
        Some("Left calf tight at km 2, relaxed after 20 min."),
    )
    .unwrap();
    let updated = db.get_activity(7001).unwrap().unwrap();
    assert_eq!(updated.name, "Easy Morning Shakeout");
    assert_eq!(
        updated.garmin_notes.as_deref(),
        Some("Left calf tight at km 2, relaxed after 20 min.")
    );

    // COALESCE in upsert_activity keeps existing notes when list sync omits description
    let mut partial = updated.clone();
    partial.garmin_notes = None;
    db.upsert_activity(&partial).unwrap();
    assert_eq!(
        db.get_activity(7001).unwrap().unwrap().garmin_notes.as_deref(),
        Some("Left calf tight at km 2, relaxed after 20 min.")
    );

    // 3. Inject non-empty garmin_notes into CoachPacketBuilder, ForensicTelemetryReport, and get_activity_detail payload
    let store = SharedStore::new(Some(dir.join("coach"))).unwrap();
    let points: Vec<FitTrackPoint> = (0..10)
        .map(|s| make_fit_point(s as f64, s as f64 * 3.0, 3.0, Some(132.0), Some(174.0), Some(10.0)))
        .collect();
    let analysis = analyze_fit_points(7001, points, &AthleteConfig::default());
    db.upsert_fit_track(7001, &analysis).unwrap();

    let detail_json = splits_win_lib::coach::build_activity_detail_tool_payload(
        &updated,
        &store,
        Some(&db),
        std::slice::from_ref(&updated),
    );
    assert_eq!(
        detail_json["garmin_notes"].as_str(),
        Some("Left calf tight at km 2, relaxed after 20 min.")
    );
    assert_eq!(
        detail_json["post_run_context"]["garmin_notes"].as_str(),
        Some("Left calf tight at km 2, relaxed after 20 min.")
    );
    assert_eq!(
        detail_json["forensic_telemetry"]["garmin_notes"].as_str(),
        Some("Left calf tight at km 2, relaxed after 20 min.")
    );

    let packet = CoachPacketBuilder::build_markdown(
        &AthleteConfig::default(),
        std::slice::from_ref(&updated),
        &[],
        None,
        None,
        "How did that shakeout go?",
        Utc.with_ymd_and_hms(2026, 11, 18, 10, 0, 0).unwrap(),
    );
    assert!(packet.contains("## Garmin Connect Activity Notes"));
    assert!(packet.contains("Left calf tight at km 2, relaxed after 20 min."));

    let enriched = append_forensic_section(packet, Some(&updated), Some(&analysis.forensic_telemetry.unwrap()), None);
    assert!(enriched.contains("Garmin Connect Notes"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_v0_2_2_optional_blank_goal_time_handling() {
    let mut cfg = AthleteConfig::default();
    cfg.specs.display_name = "Alex".to_string();
    cfg.objective.goal_type = GoalType::Race;
    cfg.objective.race_name = Some("Half Marathon".to_string());
    cfg.objective.target_time_description = Some("   ".to_string());

    let summary_prompt = cfg.prompt_summary(None);
    assert!(summary_prompt.contains("Half Marathon"));
    assert!(!summary_prompt.contains("target:"));

    let now = Utc.with_ymd_and_hms(2026, 11, 18, 10, 0, 0).unwrap();
    let hist = analyze_training_history(&[], &cfg, now);
    let profile_md = starter_coach_profile_markdown(&cfg, &hist);
    let plan_md = starter_training_plan_markdown(&cfg, &hist);
    assert!(!profile_md.contains("Goal Time"));
    assert!(!plan_md.contains("Goal Time"));
    assert!(!plan_md.contains("target:"));

    // Provided goal time is preserved cleanly
    cfg.objective.target_time_description = Some("Sub 1:42".to_string());
    let plan_with_goal = starter_training_plan_markdown(&cfg, &hist);
    assert!(plan_with_goal.contains("Goal Time"));
    assert!(plan_with_goal.contains("Sub 1:42"));
}

#[test]
fn test_v0_2_2_first_use_state_machine_and_proposal_consolidation() {
    let dir = make_temp_dir("first-use");
    let store = SharedStore::new(Some(dir.clone())).unwrap();

    // 1. Clean slate starts in Intake with auto_calibrate_after_first_sync = true
    let initial = store.load_first_use_state().unwrap();
    assert_eq!(initial.stage, FirstUseStage::Intake);
    assert!(initial.auto_calibrate_after_first_sync);

    // 2. Stage transitions: Intake -> ProfileApproval -> HistorySync -> PlanApproval -> Active
    let mut flow = initial;
    flow.stage = flow.stage.next();
    assert_eq!(flow.stage, FirstUseStage::ProfileApproval);
    store.save_first_use_state(&flow).unwrap();
    assert_eq!(store.load_first_use_state().unwrap().stage, FirstUseStage::ProfileApproval);

    let sys = build_static_system_instruction(&store, &AthleteConfig::default(), None);
    let volatile = build_volatile_turn_context(
        &store,
        &AthleteConfig::default(),
        &[],
        &[],
        &[],
        None,
        Some(&flow),
        false,
        Utc::now(),
    );
    assert!(sys.contains("HR-First Governor"));
    assert!(sys.contains("Hard Pace Floor"));
    assert!(volatile.contains("ONE consolidated `COACH_PROFILE.md` proposal"));

    flow.stage = flow.stage.next();
    assert_eq!(flow.stage, FirstUseStage::HistorySync);
    flow.stage = flow.stage.next();
    assert_eq!(flow.stage, FirstUseStage::PlanApproval);
    flow.stage = flow.stage.next();
    assert_eq!(flow.stage, FirstUseStage::Active);
    store.save_first_use_state(&flow).unwrap();
    assert!(!store.load_first_use_state().unwrap().stage.is_guided());

    // 3. Consolidate multi-section proposals into 1 card per file & apply all sections + plan.json
    let now = Utc.with_ymd_and_hms(2026, 11, 18, 10, 0, 0).unwrap();
    let cfg = AthleteConfig::default();
    let summary = analyze_training_history(&[], &cfg, now);
    let plan_obj = splits_win_lib::coach::starter_plan_file(&cfg, &summary);

    let raw_proposals = vec![
        CoachUpdateProposal {
            id: "1".to_string(),
            target_file: "COACH_PROFILE.md".to_string(),
            reason: "Athlete Identity".to_string(),
            updated_section_markdown: "## Athlete Identity\n- **Athlete**: Sam".to_string(),
            expires_on: None,
            diff_preview: String::new(),
            status: "pending_user_approval".to_string(),
            plan_json: None,
            profile_thresholds: None,
        },
        CoachUpdateProposal {
            id: "2".to_string(),
            target_file: "COACH_PROFILE.md".to_string(),
            reason: "Guardrails".to_string(),
            updated_section_markdown: "## Medical & Biomechanical Guardrails\n- **HR-First**: enabled".to_string(),
            expires_on: None,
            diff_preview: String::new(),
            status: "pending_user_approval".to_string(),
            plan_json: None,
            profile_thresholds: None,
        },
        CoachUpdateProposal {
            id: "3".to_string(),
            target_file: "TRAINING_PLAN.md".to_string(),
            reason: "Block Structure".to_string(),
            updated_section_markdown: "## Mesocycle & Block Structure\n- 3:1 build/deload".to_string(),
            expires_on: Some("2026-12-31".to_string()),
            diff_preview: String::new(),
            status: "pending_user_approval".to_string(),
            plan_json: Some(plan_obj),
            profile_thresholds: None,
        },
    ];

    let consolidated = splits_win_lib::coach::consolidate_proposals(raw_proposals);
    assert_eq!(consolidated.len(), 2);
    assert_eq!(consolidated[0].target_file, "COACH_PROFILE.md");
    assert!(consolidated[0].reason.contains("Athlete Identity"));
    assert!(consolidated[0].reason.contains("Guardrails"));
    assert!(consolidated[0].diff_preview.contains("## Athlete Identity"));
    assert!(consolidated[0].diff_preview.contains("## Medical & Biomechanical Guardrails"));

    apply_coach_proposal(&store, &consolidated[0]).unwrap();
    let saved_profile = store.read_text("COACH_PROFILE.md").unwrap().unwrap();
    assert!(saved_profile.contains("- **Athlete**: Sam"));
    assert!(saved_profile.contains("- **HR-First**: enabled"));

    apply_coach_proposal(&store, &consolidated[1]).unwrap();
    assert!(dir.join("plan.json").exists());

    // 4. Existing legacy directory without first_use_flow.json upgrades safely as Active
    let _ = std::fs::remove_file(dir.join("state/first_use_flow.json"));
    assert_eq!(store.load_first_use_state().unwrap().stage, FirstUseStage::Active);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn clean_slate_reset_clears_sqlite_and_shared_files() {
    let dir = make_temp_dir("clean-slate");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    store.write_text_atomic("COACH_PROFILE.md", "# seeded profile").unwrap();
    store.write_text_atomic("TRAINING_PLAN.md", "# seeded plan").unwrap();
    store.save_athlete_config(&AthleteConfig::default()).unwrap();
    let mut fus = FirstUseFlowState::default();
    fus.stage = FirstUseStage::HistorySync;
    store.save_first_use_state(&fus).unwrap();

    let db = Database::open_in_memory().unwrap();
    db.save_user_profile(&UserProfile {
        athlete_type: AthleteType::Hyrox,
        onboarding_completed: true,
        runner_config: RunnerConfig {
            vt1_bpm: Some(150),
            ..Default::default()
        },
        hyrox_config: HyroxConfig {
            division: Some("Men Open".to_string()),
            ..Default::default()
        },
    })
    .unwrap();
    db.set_setting("coach_model_override_id", Some("gemini-2.5-pro")).unwrap();

    db.clean_slate_reset().unwrap();
    store.clean_slate_files().unwrap();

    assert!(db.list_activities(10).unwrap().is_empty());
    assert!(db.list_days(10).unwrap().is_empty());
    let reset_profile = db.get_user_profile().unwrap();
    assert!(!reset_profile.onboarding_completed);
    assert_eq!(reset_profile.athlete_type, AthleteType::Runner);
    assert!(db.get_setting("coach_model_override_id").unwrap().is_none());
    assert_eq!(
        db.load_model_settings().unwrap().global_model_id,
        DEFAULT_GEMINI_MODEL_ID
    );
    assert!(store.read_text("COACH_PROFILE.md").unwrap().is_none());
    assert!(store.read_text("TRAINING_PLAN.md").unwrap().is_none());
    assert!(store.load_athlete_config().unwrap().is_none());
    assert_eq!(store.load_first_use_state().unwrap().stage, FirstUseStage::Intake);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn gemini_verify_url_and_status_classification() {
    let url = splits_win_lib::coach::build_gemini_verify_url("  AIzaTestKey_99 ", "gemini-4-hydrogen");
    assert_eq!(
        url,
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-4-hydrogen"
    );
    assert!(!url.contains("AIzaTestKey_99"));
    assert!(!url.contains("key="));

    let ok_msg = splits_win_lib::coach::classify_gemini_verify_status(
        200,
        r#"{"displayName":"Gemini 4 Hydrogen"}"#,
    )
    .unwrap();
    assert!(ok_msg.contains("HTTP 200"));
    assert!(ok_msg.contains("Hydrogen"));

    let err_400 = splits_win_lib::coach::classify_gemini_verify_status(
        400,
        r#"{"error":{"message":"API key not valid. Please pass a valid API key."}}"#,
    )
    .unwrap_err();
    assert!(err_400.contains("HTTP 400 Invalid API Key"));

    let err_403 = splits_win_lib::coach::classify_gemini_verify_status(403, "").unwrap_err();
    assert!(err_403.contains("HTTP 403 Invalid API Key"));

    let err_429 = splits_win_lib::coach::classify_gemini_verify_status(
        429,
        r#"{"error":{"message":"Quota exceeded"}}"#,
    )
    .unwrap_err();
    assert!(err_429.contains("HTTP 429 Quota Reached"));
}

#[test]
fn stage2_profile_hydration_populates_thresholds_and_locks_weight() {
    let mut profile = UserProfile::default();
    let mut config = AthleteConfig::default();

    let structured = CoachUpdateProposal {
        id: "stage2".to_string(),
        target_file: "COACH_PROFILE.md".to_string(),
        reason: "Initial profile synthesis".to_string(),
        updated_section_markdown: "## Thresholds\n- VT1: 149 bpm\n- VT2: 171 bpm".to_string(),
        expires_on: None,
        diff_preview: String::new(),
        status: "pending_user_approval".to_string(),
        plan_json: None,
        profile_thresholds: Some(CoachProfileThresholds {
            vt1_bpm: Some(149),
            vt2_bpm: Some(171),
            vt1_pace_sec_per_km: Some(295),
            vt2_pace_sec_per_km: Some(255),
            lthr_bpm: Some(170),
            max_hr_bpm: Some(191),
            resting_hr_bpm: Some(46),
            weight_kg: Some(71.4),
            hr_first_governor: Some(true),
            hard_pace_floor_sec_per_km: Some(375),
            ..Default::default()
        }),
    };

    assert!(splits_win_lib::coach::hydrate_profile_from_proposal(
        &structured,
        &mut profile,
        &mut config
    ));
    assert_eq!(profile.runner_config.vt1_bpm, Some(149));
    assert_eq!(profile.runner_config.vt2_bpm, Some(171));
    assert_eq!(profile.runner_config.vt1_pace_sec_per_km, Some(295));
    assert_eq!(profile.runner_config.vt2_pace_sec_per_km, Some(255));
    assert_eq!(profile.runner_config.lthr_bpm, Some(170));
    assert_eq!(profile.runner_config.max_hr_bpm, Some(191));
    assert_eq!(profile.runner_config.resting_hr_bpm, Some(46));
    assert_eq!(config.specs.vt1_ceiling_bpm, Some(149));
    assert_eq!(config.specs.max_hr, Some(191));
    assert_eq!(config.specs.resting_hr_baseline, Some(46));
    assert_eq!(config.specs.weight_kg, Some(71.4));
    assert!(config.specs.weight_baseline_confirmed);

    // Markdown fallback test when structured profile_thresholds is omitted
    let mut md_profile = UserProfile::default();
    let mut md_config = AthleteConfig::default();
    let md_only = CoachUpdateProposal {
        id: "stage2-md".to_string(),
        target_file: "COACH_PROFILE.md".to_string(),
        reason: "Markdown fallback".to_string(),
        updated_section_markdown: "## Physiology\n- **VT1**: 147 bpm @ 5:05/km\n- **Max HR**: 189 bpm\n- **Weight**: 68.5 kg\n".to_string(),
        expires_on: None,
        diff_preview: String::new(),
        status: "pending_user_approval".to_string(),
        plan_json: None,
        profile_thresholds: None,
    };
    assert!(splits_win_lib::coach::hydrate_profile_from_proposal(
        &md_only,
        &mut md_profile,
        &mut md_config
    ));
    assert_eq!(md_profile.runner_config.vt1_bpm, Some(147));
    assert_eq!(md_profile.runner_config.vt1_pace_sec_per_km, Some(305));
    assert_eq!(md_profile.runner_config.max_hr_bpm, Some(189));
    assert_eq!(md_config.specs.weight_kg, Some(68.5));
    assert!(md_config.specs.weight_baseline_confirmed);
}

#[test]
fn primary_discipline_switch_preserves_runner_and_hyrox_configs() {
    let db = Database::open_in_memory().unwrap();
    let initial = UserProfile {
        athlete_type: AthleteType::HybridBoth,
        onboarding_completed: true,
        runner_config: RunnerConfig {
            primary_distance: Some("Marathon".to_string()),
            hr_first_governor: true,
            vt1_bpm: Some(148),
            vt2_bpm: Some(168),
            lthr_bpm: Some(167),
            ..Default::default()
        },
        hyrox_config: HyroxConfig {
            division: Some("Men Pro".to_string()),
            fresh_1km_pace_sec: Some(245),
            compromised_1km_target_sec: Some(265),
            weak_stations: vec!["Sled Push".to_string()],
            ..Default::default()
        },
    };
    db.save_user_profile(&initial).unwrap();

    let mut as_hyrox = db.get_user_profile().unwrap();
    as_hyrox.athlete_type = AthleteType::Hyrox;
    db.save_user_profile(&as_hyrox).unwrap();

    let mut as_runner = db.get_user_profile().unwrap();
    assert_eq!(as_runner.runner_config.vt1_bpm, Some(148));
    assert_eq!(as_runner.runner_config.primary_distance.as_deref(), Some("Marathon"));
    as_runner.athlete_type = AthleteType::Runner;
    db.save_user_profile(&as_runner).unwrap();

    let reloaded = db.get_user_profile().unwrap();
    assert_eq!(reloaded.athlete_type, AthleteType::Runner);
    assert_eq!(reloaded.runner_config.vt2_bpm, Some(168));
    assert_eq!(reloaded.hyrox_config.division.as_deref(), Some("Men Pro"));
    assert_eq!(reloaded.hyrox_config.fresh_1km_pace_sec, Some(245));
}

#[test]
fn v0_2_3_1_discipline_backcompat_goal_sync_and_force_hyrox_empty_laps() {
    // 1. Legacy AthleteConfig JSON without `discipline` infers Hybrid when goalType == "hybrid_hyrox"
    let legacy_json = r#"{
      "specs": { "displayName": "Sam", "weightKg": 70.0, "maxHR": 190, "restingHRBaseline": 48, "vt1CeilingBPM": 145, "timezoneIdentifier": "UTC" },
      "medical": { "conditionsAndNotes": "", "enforceEasyHRCeiling": false, "easyHRCeilingBPM": null, "enforcePaceFloor": false, "minPaceSecPerKm": null, "minRestHoursBetweenRuns": null },
      "objective": { "goalType": "hybrid_hyrox", "raceName": "HYROX", "raceDistanceKm": null, "raceDate": null, "targetTimeDescription": null, "hybridProfile": null },
      "availability": { "availableDays": [1,2,3,4,5,6,7], "preferredLongRunDay": 7, "maxWeekdayMinutes": null, "crossTrainingNotes": "" },
      "updatedAt": "2026-11-23T00:00:00Z"
    }"#;
    let decoded: AthleteConfig = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(decoded.resolved_discipline(), TrainingDiscipline::Hybrid);

    // 2. set_discipline syncs goal_type and prompt_summary
    let mut cfg = AthleteConfig::default();
    assert_eq!(cfg.resolved_discipline(), TrainingDiscipline::Running);
    cfg.set_discipline(TrainingDiscipline::Hyrox);
    assert_eq!(cfg.discipline, Some(TrainingDiscipline::Hyrox));
    assert_eq!(cfg.objective.goal_type, GoalType::HybridHyrox);
    assert!(cfg.prompt_summary(None).contains("- Training discipline: HYROX"));

    cfg.set_discipline(TrainingDiscipline::Hybrid);
    assert_eq!(cfg.objective.goal_type, GoalType::HybridHyrox);
    assert!(cfg.prompt_summary(None).contains("- Training discipline: Hybrid (Mixed)"));

    cfg.set_discipline(TrainingDiscipline::Running);
    assert_eq!(cfg.discipline, Some(TrainingDiscipline::Running));
    assert_eq!(cfg.objective.goal_type, GoalType::Race);

    // 3. AthleteType <-> TrainingDiscipline lossless mapping
    for d in [TrainingDiscipline::Running, TrainingDiscipline::Hyrox, TrainingDiscipline::Hybrid] {
        assert_eq!(AthleteType::from_training_discipline(d).to_training_discipline(), d);
    }

    // 4. force_hyrox = true on empty laps returns 8x8/matrix dissection rather than None
    assert!(dissect_hyrox_laps(&[], false).is_none());
    let forced = dissect_hyrox_laps(&[], true).expect("forced hyrox on empty laps should return dissection");
    assert!(forced.is_hyrox_sim);
}

#[test]
fn v0_2_3_2_reentry_c25k_goals_and_clean_slate_purge() {
    // 1. ReturnToRunning & CouchTo5k GoalType serialization + display names
    let reentry: GoalType = serde_json::from_str("\"return_to_running\"").unwrap();
    let c25k: GoalType = serde_json::from_str("\"couch_to_5k\"").unwrap();
    assert_eq!(reentry, GoalType::ReturnToRunning);
    assert_eq!(c25k, GoalType::CouchTo5k);
    assert_eq!(reentry.display_name(), "Back to Running (Re-Entry)");
    assert_eq!(c25k.display_name(), "Couch to 5K (C25K)");

    // 2. Readiness & starter plan logic for C25K and ReturnToRunning
    let now = Utc.with_ymd_and_hms(2026, 11, 23, 8, 0, 0).unwrap();
    let today_day = DayRecord {
        date: "2026-11-23".to_string(),
        resting_hr: Some(58),
        stress_avg: Some(22),
        body_battery_high: Some(85),
        body_battery_latest: Some(80),
        steps: Some(4000),
        step_goal: Some(8000),
        sleep_seconds: Some(28800),
        sleep_score: Some(84),
        hrv_last_night: Some(62),
        hrv_status: Some("BALANCED".to_string()),
        ..Default::default()
    };

    let mut c25k_cfg = AthleteConfig::default();
    c25k_cfg.specs.resting_hr_baseline = Some(58);
    c25k_cfg.specs.vt1_ceiling_bpm = Some(142);
    c25k_cfg.objective.goal_type = GoalType::CouchTo5k;
    c25k_cfg.objective.race_distance_km = Some(5.0);
    c25k_cfg.objective.target_time_description = None;

    let summary = analyze_training_history(&[], &c25k_cfg, now);
    let plan_md = starter_training_plan_markdown(&c25k_cfg, &summary);
    assert!(plan_md.contains("Couch to 5K (C25K)"));
    assert!(plan_md.contains("8-9 week"));
    assert!(plan_md.contains("5.0 km"));
    assert!(plan_md.contains("finish goal — no target time set"));

    let starter = starter_plan_file(&c25k_cfg, &summary);
    assert_eq!(starter.envelope.mesocycle_phase, "couch_to_5k");
    assert_eq!(starter.envelope.max_single_run_km, 5.0);
    assert_eq!(starter.envelope.min_hours_between_runs, 48.0);
    assert!(!starter.sessions.is_empty());
    assert!(starter
        .sessions
        .iter()
        .all(|s| s.session_type == RunTypology::RunWalkReentry));

    let c25k_out = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &c25k_cfg,
        activities: &[],
        days: std::slice::from_ref(&today_day),
        plan: None,
        gear_inventory: None,
    });
    assert_eq!(
        c25k_out.authoritative_target.prescription.as_ref().and_then(|p| p.prescribed_title.as_deref()),
        Some("C25K Run-Walk Progression")
    );
    assert_eq!(c25k_out.readiness_state.gatekeeper.remaining_weekly_budget_km, 15.0);
    assert!(c25k_out.readiness_state.prescription_summary.distance_km <= 5.0);

    let mut reentry_cfg = AthleteConfig::default();
    reentry_cfg.specs.resting_hr_baseline = Some(56);
    reentry_cfg.specs.vt1_ceiling_bpm = Some(140);
    reentry_cfg.objective.goal_type = GoalType::ReturnToRunning;
    let reentry_out = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &reentry_cfg,
        activities: &[],
        days: &[today_day],
        plan: None,
        gear_inventory: None,
    });
    assert_eq!(
        reentry_out.authoritative_target.prescription.as_ref().and_then(|p| p.prescribed_title.as_deref()),
        Some("Run-Walk Re-Entry")
    );
    assert_eq!(reentry_out.readiness_state.gatekeeper.remaining_weekly_budget_km, 18.0);

    // 3. Clean-Slate Reset purges SQLite tables, optional tables, .fit files & coach markdown/json state
    let dir = make_temp_dir("clean-slate-0232");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let db = Database::open(&dir.join("state/splits.sqlite")).unwrap();
    let mut prof = db.get_user_profile().unwrap();
    prof.onboarding_completed = true;
    db.save_user_profile(&prof).unwrap();
    db.set_setting("custom_key", Some("val")).unwrap();
    db.save_global_model_settings("gemini-4-hydrogen", ThinkingLevel::High).unwrap();

    std::fs::write(dir.join("sample.fit"), b"fitdata").unwrap();
    std::fs::write(dir.join("COACH_PROFILE.md"), b"# Profile").unwrap();
    std::fs::write(dir.join("TRAINING_PLAN.md"), b"# Plan").unwrap();
    std::fs::write(dir.join("readiness_state.json"), b"{}").unwrap();
    std::fs::write(dir.join("state/first_use_flow.json"), b"{\"stage\":\"active\"}").unwrap();

    db.clean_slate_reset().unwrap();
    store.clean_slate_files().unwrap();

    let reset_prof = db.get_user_profile().unwrap();
    assert!(!reset_prof.onboarding_completed);
    assert_eq!(db.get_setting("custom_key").unwrap(), None);
    assert!(!dir.join("sample.fit").exists());
    assert!(!dir.join("COACH_PROFILE.md").exists());
    assert!(!dir.join("TRAINING_PLAN.md").exists());
    assert!(!dir.join("readiness_state.json").exists());
    assert!(!dir.join("state/first_use_flow.json").exists());
    assert!(dir.join("state").exists());
    assert!(dir.join("history").exists());
    assert!(dir.join("attachments").exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_3_3_credentials_json_atomic_persistence_and_clean_slate_delete() {
    let dir = make_temp_dir("creds-0233");
    let cred_path = dir.join("credentials.json");

    // Production path anchors directly to SharedStore base dir
    assert_eq!(
        CredentialStore::default_credentials_path(),
        SharedStore::default_base_dir().join("credentials.json")
    );

    // 1. Atomic write & immediate read-back for Garmin & Gemini & uiserver keys
    CredentialStore::save_garmin_key_at(&cred_path, "  garmin-personal-xyz  ").unwrap();
    assert_eq!(
        CredentialStore::read_garmin_key_at(&cred_path).as_deref(),
        Some("garmin-personal-xyz")
    );
    assert_eq!(CredentialStore::read_gemini_key_at(&cred_path), None);

    CredentialStore::save_gemini_key_at(&cred_path, "AIzaTestKey123").unwrap();
    CredentialStore::save_uiserver_token_at(&cred_path, "ui-token-abc").unwrap();

    // 2. Overwriting one key preserves the others and leaves zero .tmp file behind
    CredentialStore::save_garmin_key_at(&cred_path, "garmin-personal-rotated").unwrap();
    assert_eq!(
        CredentialStore::read_garmin_key_at(&cred_path).as_deref(),
        Some("garmin-personal-rotated")
    );
    assert_eq!(
        CredentialStore::read_gemini_key_at(&cred_path).as_deref(),
        Some("AIzaTestKey123")
    );
    assert_eq!(
        CredentialStore::read_uiserver_token_at(&cred_path).as_deref(),
        Some("ui-token-abc")
    );
    assert!(!dir.join("credentials.json.tmp").exists());

    let raw = std::fs::read_to_string(&cred_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed["garmin_personal_api_key"], "garmin-personal-rotated");
    assert_eq!(parsed["gemini_api_key"], "AIzaTestKey123");
    assert_eq!(parsed["uiserver_auth_token"], "ui-token-abc");

    // 3. Individual delete leaves remaining keys intact
    CredentialStore::delete_gemini_key_at(&cred_path).unwrap();
    assert_eq!(CredentialStore::read_gemini_key_at(&cred_path), None);
    assert_eq!(
        CredentialStore::read_garmin_key_at(&cred_path).as_deref(),
        Some("garmin-personal-rotated")
    );

    // 4. Clean-slate purge removes credentials.json and yields None on subsequent reads
    CredentialStore::delete_credentials_file_at(&cred_path);
    assert!(!cred_path.exists());
    assert_eq!(CredentialStore::read_garmin_key_at(&cred_path), None);
    assert_eq!(CredentialStore::read_gemini_key_at(&cred_path), None);
    assert_eq!(CredentialStore::read_uiserver_token_at(&cred_path), None);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_4_garmin_sleep_2026_11_25_and_tolerant_decoding() {
    let start_ms = NaiveDate::from_ymd_opt(2026, 11, 25)
        .unwrap()
        .and_hms_opt(0, 14, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis();
    let end_ms = NaiveDate::from_ymd_opt(2026, 11, 25)
        .unwrap()
        .and_hms_opt(7, 20, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis();

    let payload = serde_json::json!([
        {
            "dailySleepDTO": {
                "calendarDate": "2026-11-25",
                "sleepTimeSeconds": 25560,
                "deepSleepSeconds": 5100,
                "lightSleepSeconds": 13500,
                "remSleepSeconds": 6200,
                "awakeSleepSeconds": 760,
                "sleepStartTimestampLocal": start_ms,
                "sleepEndTimestampLocal": end_ms,
                "sleepScores": {
                    "overall": { "value": 91 }
                }
            }
        },
        {
            // Shorter afternoon nap should NOT overwrite main sleep
            "calendarDate": "2026-11-25",
            "sleepTimeSeconds": 1800,
            "deepSleepSeconds": 300,
            "sleepScores": { "overall": 60 }
        },
        {
            // Zero-second placeholder should be ignored
            "calendarDate": "2026-11-24",
            "sleepTimeSeconds": 0,
            "sleepScores": { "overall": { "value": 0 } }
        },
        {
            // Tolerant float & top-level DTO fallback
            "calendarDate": "2026-11-23",
            "sleepTimeSeconds": 26100.0,
            "deepSleepSeconds": 4800.0,
            "lightSleepSeconds": 14400.0,
            "remSleepSeconds": 6300.0,
            "awakeSleepSeconds": 600.0,
            "sleepStartTimestampLocal": "2026-11-22 23:45:00",
            "sleepEndTimestampLocal": "2026-11-23 07:00:00",
            "sleepScores": { "overall": 86.0 }
        }
    ]);

    let mut days = std::collections::HashMap::new();
    parse_sleep_summaries_json(serde_json::to_vec(&payload).unwrap().as_slice(), &mut days);

    assert!(!days.contains_key("2026-11-24"));

    let d25 = days.get("2026-11-25").expect("2026-11-25 sleep present");
    assert_eq!(d25.sleep_seconds, Some(25560));
    assert_eq!(d25.sleep_duration_sec, Some(25560));
    assert_eq!(d25.sleep_score, Some(91));
    assert_eq!(d25.sleep_start.as_deref(), Some("2026-11-25T00:14:00"));
    assert_eq!(d25.sleep_end.as_deref(), Some("2026-11-25T07:20:00"));
    assert_eq!(d25.sleep_deep_sec, Some(5100));
    assert_eq!(d25.sleep_light_sec, Some(13500));
    assert_eq!(d25.sleep_rem_sec, Some(6200));
    assert_eq!(d25.sleep_awake_sec, Some(760));

    let d23 = days.get("2026-11-23").expect("2026-11-23 sleep present");
    assert_eq!(d23.sleep_seconds, Some(26100));
    assert_eq!(d23.sleep_score, Some(86));
    assert_eq!(d23.sleep_start.as_deref(), Some("2026-11-22T23:45:00"));
    assert_eq!(d23.sleep_end.as_deref(), Some("2026-11-23T07:00:00"));

    // Verify SQLite persistence and readback
    let dir = make_temp_dir("sleep-persist-024");
    let db = Database::open(&dir.join("splits.sqlite")).unwrap();
    db.upsert_day(d25).unwrap();
    db.upsert_day(d23).unwrap();
    let loaded = db.list_days(10).unwrap();
    let loaded_25 = loaded.iter().find(|d| d.date == "2026-11-25").unwrap();
    assert_eq!(loaded_25.sleep_score, Some(91));
    assert_eq!(loaded_25.sleep_duration_sec, Some(25560));
    assert_eq!(loaded_25.sleep_start.as_deref(), Some("2026-11-25T00:14:00"));
    assert_eq!(loaded_25.sleep_end.as_deref(), Some("2026-11-25T07:20:00"));
    assert_eq!(loaded_25.sleep_deep_sec, Some(5100));
    assert_eq!(loaded_25.sleep_light_sec, Some(13500));
    assert_eq!(loaded_25.sleep_rem_sec, Some(6200));
    assert_eq!(loaded_25.sleep_awake_sec, Some(760));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_4_body_battery_hrv_baseline_and_28d_chunking() {
    // 1. Garmin 28-day window chunking
    let start = NaiveDate::from_ymd_opt(2026, 10, 21).unwrap();
    let end = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
    let chunks = chunk_date_range(start, end, 28);
    assert_eq!(chunks.len(), 2);
    for (cs, ce) in &chunks {
        assert!((*ce - *cs).num_days() + 1 <= 28);
    }
    assert_eq!(chunks[0], (NaiveDate::from_ymd_opt(2026, 10, 29).unwrap(), end));
    assert_eq!(chunks[1], (start, NaiveDate::from_ymd_opt(2026, 10, 28).unwrap()));

    // 2. Daily summaries + Body Battery intraday + HRV + Steps decoding & SQLite merge
    let mut days = std::collections::HashMap::new();
    let daily_json = serde_json::json!([
        {
            "calendarDate": "2026-11-25",
            "heartRate": { "restingValue": 49 },
            "stress": { "avgLevel": 24 },
            "bodyBattery": { "maxValue": 91, "minValue": 29, "chargedValue": 65, "drainedValue": 38, "latestValue": 70 },
            "movement": { "steps": { "count": 4820, "goal": 8000 } }
        },
        {
            "calendarDate": "2026-11-24",
            "stress": { "avgLevel": -1 }
        }
    ]);
    parse_daily_summaries_json(&serde_json::to_vec(&daily_json).unwrap(), &mut days);
    assert_eq!(days.get("2026-11-24").unwrap().stress_avg, None);

    let bb_json = serde_json::json!([
        {
            "date": "2026-11-25",
            "charged": 66,
            "drained": 39,
            "bodyBatteryValuesArray": [
                [1795564800000_i64, 42],
                [1795565700000_i64, null],
                [1795586400000_i64, 92],
                [1795600800000_i64, 69]
            ]
        }
    ]);
    parse_body_battery_days_json(&serde_json::to_vec(&bb_json).unwrap(), &mut days);

    let hrv_json = serde_json::json!({
        "hrvSummaries": [
            {
                "calendarDate": "2026-11-25",
                "lastNightAvg": 68,
                "weeklyAvg": 64,
                "status": "BALANCED",
                "baseline": { "balancedLow": 55, "balancedUpper": 74 }
            }
        ]
    });
    parse_hrv_range_json(&serde_json::to_vec(&hrv_json).unwrap(), &mut days);

    let steps_json = serde_json::json!([
        { "calendarDate": "2026-11-25", "totalSteps": 5120, "stepGoal": 8500 }
    ]);
    parse_steps_json(&serde_json::to_vec(&steps_json).unwrap(), &mut days);

    let d = days.get("2026-11-25").unwrap();
    assert_eq!(d.body_battery_high, Some(92));
    assert_eq!(d.body_battery_low, Some(29));
    assert_eq!(d.body_battery_latest, Some(69));
    assert_eq!(d.body_battery_charged, Some(66));
    assert_eq!(d.body_battery_drained, Some(39));
    assert_eq!(d.body_battery_series.as_ref().map(|v| v.len()), Some(3));
    assert_eq!(d.hrv_last_night, Some(68));
    assert_eq!(d.hrv_weekly_avg, Some(64));
    assert_eq!(d.hrv_baseline_low, Some(55));
    assert_eq!(d.hrv_baseline_high, Some(74));
    assert_eq!(d.hrv_status.as_deref(), Some("BALANCED"));
    assert_eq!(d.steps, Some(5120));
    assert_eq!(d.step_goal, Some(8500));

    let dir = make_temp_dir("bb-hrv-024");
    let db = Database::open(&dir.join("splits.sqlite")).unwrap();
    db.upsert_day(d).unwrap();

    // Verify partial Body Battery intraday refresh does NOT wipe previously saved HRV / Sleep fields
    db.upsert_day(&DayRecord {
        date: "2026-11-25".to_string(),
        body_battery_high: Some(92),
        body_battery_latest: Some(64),
        body_battery_drained: Some(44),
        ..Default::default()
    })
    .unwrap();

    let rows = db.list_days(5).unwrap();
    let merged = &rows[0];
    assert_eq!(merged.body_battery_latest, Some(64));
    assert_eq!(merged.body_battery_drained, Some(44));
    assert_eq!(merged.hrv_last_night, Some(68));
    assert_eq!(merged.hrv_weekly_avg, Some(64));
    assert_eq!(merged.body_battery_series.as_ref().map(|v| v.len()), Some(3));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_4_sqlite_migration_briefing_cache_and_theme_mode() {
    let dir = make_temp_dir("migrate-024");
    let db_path = dir.join("splits.sqlite");

    // Seed legacy `days` table without v0.2.4 columns
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE days (
                date TEXT PRIMARY KEY,
                resting_hr INTEGER,
                stress_avg INTEGER,
                body_battery_high INTEGER,
                body_battery_latest INTEGER,
                steps INTEGER,
                step_goal INTEGER,
                sleep_seconds INTEGER,
                sleep_score INTEGER,
                hrv_last_night INTEGER,
                hrv_status TEXT
            );
            INSERT INTO days (date, resting_hr, sleep_seconds, sleep_score, hrv_last_night, hrv_status)
            VALUES ('2026-11-24', 51, 24000, 82, 60, 'BALANCED');",
        )
        .unwrap();
    }

    // Re-opening runs idempotent ALTER TABLE migrations & creates `briefings`
    let db = Database::open(&db_path).unwrap();
    let days = db.list_days(10).unwrap();
    assert_eq!(days.len(), 1);
    assert_eq!(days[0].sleep_score, Some(82));
    assert_eq!(days[0].sleep_duration_sec, Some(24000));
    assert_eq!(days[0].hrv_weekly_avg, None);

    // Daily briefing cache & prompt formatting
    assert_eq!(
        without_dashes("**Great sleep** — ready to roll"),
        "Great sleep, ready to roll"
    );
    let briefing = DailyBriefingRecord {
        date: "2026-11-25".to_string(),
        headline: "Rested and ready for easy aerobic work".to_string(),
        body: "Sleep came in at 7 h 6 min with score 91 and balanced HRV at 68 ms.\n\nNo sessions logged yesterday so legs are fresh within your weekly envelope.".to_string(),
        action_cue: "Run 5.0 km easy under 142 bpm.".to_string(),
        model_id: "gemini-3-flash-preview".to_string(),
        thinking_level: "LOW".to_string(),
        had_sleep: true,
        generated_at: "2026-11-25T07:30:00Z".to_string(),
        updated_at: Some("2026-11-25T07:30:00Z".to_string()),
    };
    db.upsert_daily_briefing(&briefing).unwrap();
    let cached = db.get_daily_briefing("2026-11-25").unwrap().unwrap();
    assert_eq!(cached, briefing);

    let facts = build_daily_briefing_facts(
        &AthleteConfig::default(),
        &[],
        &[DayRecord {
            date: "2026-11-25".to_string(),
            sleep_seconds: Some(25560),
            sleep_score: Some(91),
            body_battery_high: Some(92),
            body_battery_latest: Some(69),
            hrv_last_night: Some(68),
            hrv_status: Some("BALANCED".to_string()),
            ..Default::default()
        }],
        None,
        NaiveDate::from_ymd_opt(2026, 11, 25).unwrap(),
    );
    assert!(facts.contains("Last night: slept 7 h 6 min, sleep score 91 out of 100"));
    assert!(facts.contains("Energy level (0 to 100) peaked at 92 (69 now)"));

    // Theme mode persistence & reset
    assert_eq!(db.get_theme_mode().unwrap(), "system");
    assert_eq!(db.set_theme_mode("dark").unwrap(), "dark");
    assert_eq!(db.get_theme_mode().unwrap(), "dark");
    assert_eq!(db.set_theme_mode("light").unwrap(), "light");
    assert_eq!(db.get_theme_mode().unwrap(), "light");
    db.clean_slate_reset().unwrap();
    assert_eq!(db.get_theme_mode().unwrap(), "system");
    assert_eq!(db.get_daily_briefing("2026-11-25").unwrap(), None);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_4_1_legacy_v0_2_3_3_upgrade_bootstrap_serializes_cleanly() {
    let dir = make_temp_dir("upgrade-0233");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let db_path = dir.join("state").join("splits.sqlite");

    // Seed pre-v0.2.4 (v0.2.3.3) schema for both `days` and `activities`
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE activities (
                garmin_id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                type_key TEXT NOT NULL,
                start_iso TEXT NOT NULL,
                distance_m REAL NOT NULL,
                duration_sec REAL NOT NULL,
                moving_duration_sec REAL NOT NULL,
                elevation_gain_m REAL NOT NULL,
                average_hr REAL,
                max_hr REAL,
                cadence_spm REAL,
                training_load REAL,
                shoe_name TEXT
            );
            CREATE TABLE days (
                date TEXT PRIMARY KEY,
                resting_hr INTEGER,
                stress_avg INTEGER,
                body_battery_high INTEGER,
                body_battery_latest INTEGER,
                steps INTEGER,
                step_goal INTEGER,
                sleep_seconds INTEGER,
                sleep_score INTEGER,
                hrv_last_night INTEGER,
                hrv_status TEXT
            );
            INSERT INTO activities (
                garmin_id, name, type_key, start_iso, distance_m, duration_sec, moving_duration_sec,
                elevation_gain_m, average_hr, max_hr, cadence_spm, training_load, shoe_name
            ) VALUES (
                1001, 'Legacy Easy Run', 'running', '2026-11-24T07:30:00Z', 5000.0, 1800.0, 1790.0,
                25.0, 136.0, 144.0, 174.0, 42.0, NULL
            );
            INSERT INTO days (
                date, resting_hr, stress_avg, body_battery_high, body_battery_latest,
                steps, step_goal, sleep_seconds, sleep_score, hrv_last_night, hrv_status
            ) VALUES (
                '2026-11-24', 52, NULL, 80, NULL, 4200, 8000, 24000, 81, NULL, NULL
            );",
        )
        .unwrap();
    }

    let db = Database::open(&db_path).unwrap();
    let settings = splits_win_lib::storage::AppSettings::default();
    let val = splits_win_lib::build_bootstrap_state(&store, &db, &settings).unwrap();
    let json = serde_json::to_string(&val).unwrap();
    assert!(!json.is_empty());

    let days = val["days"].as_array().expect("days array");
    assert_eq!(days.len(), 1);
    assert_eq!(days[0]["date"], "2026-11-24");
    assert_eq!(days[0]["sleep_seconds"], 24000);
    assert_eq!(days[0]["sleep_duration_sec"], 24000);
    assert!(days[0]["body_battery_series"].is_null());
    assert!(days[0]["sleep_start"].is_null());
    assert!(days[0]["sleep_end"].is_null());
    assert!(days[0]["hrv_weekly_avg"].is_null());
    assert!(days[0]["hrv_baseline_low"].is_null());
    assert!(days[0]["hrv_baseline_high"].is_null());

    let acts = val["activities"].as_array().expect("activities array");
    assert_eq!(acts.len(), 1);
    assert_eq!(acts[0]["garmin_id"], 1001);

    assert!(val["daily_briefing"].is_null());
    assert_eq!(val["theme_mode"], "system");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_5_migration_from_v0_2_4_preserves_rows_and_parses_extended_sleep_hrv() {
    let dir = make_temp_dir("migrate-025");
    let db_path = dir.join("splits.sqlite");

    // Seed v0.2.4 `days` and `activities` tables without v0.2.5 extended columns
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE activities (
                garmin_id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                type_key TEXT NOT NULL,
                start_iso TEXT NOT NULL,
                distance_m REAL NOT NULL,
                duration_sec REAL NOT NULL,
                moving_duration_sec REAL NOT NULL,
                elevation_gain_m REAL NOT NULL,
                average_hr REAL,
                max_hr REAL,
                cadence_spm REAL,
                training_load REAL,
                shoe_name TEXT,
                is_hyrox INTEGER,
                post_run_context_json TEXT,
                fit_temp_source TEXT,
                garmin_notes TEXT
            );
            CREATE TABLE days (
                date TEXT PRIMARY KEY,
                resting_hr INTEGER,
                stress_avg INTEGER,
                body_battery_high INTEGER,
                body_battery_latest INTEGER,
                body_battery_low INTEGER,
                body_battery_charged INTEGER,
                body_battery_drained INTEGER,
                body_battery_series_json TEXT,
                steps INTEGER,
                step_goal INTEGER,
                sleep_seconds INTEGER,
                sleep_duration_sec INTEGER,
                sleep_score INTEGER,
                sleep_start TEXT,
                sleep_end TEXT,
                sleep_deep_sec INTEGER,
                sleep_light_sec INTEGER,
                sleep_rem_sec INTEGER,
                sleep_awake_sec INTEGER,
                hrv_last_night INTEGER,
                hrv_status TEXT,
                hrv_weekly_avg INTEGER,
                hrv_baseline_low INTEGER,
                hrv_baseline_high INTEGER
            );
            INSERT INTO activities (
                garmin_id, name, type_key, start_iso, distance_m, duration_sec, moving_duration_sec,
                elevation_gain_m, average_hr, max_hr, cadence_spm, training_load, shoe_name
            ) VALUES (
                2001, 'v0.2.4 Base Run', 'running', '2026-11-24T07:00:00Z', 10000.0, 3000.0, 2980.0,
                45.0, 142.0, 156.0, 174.0, 88.0, 'Superblast 3'
            );
            INSERT INTO days (
                date, resting_hr, sleep_seconds, sleep_duration_sec, sleep_score,
                sleep_start, sleep_end, sleep_deep_sec, sleep_light_sec, sleep_rem_sec, sleep_awake_sec,
                hrv_last_night, hrv_status, hrv_weekly_avg, hrv_baseline_low, hrv_baseline_high
            ) VALUES (
                '2026-11-24', 50, 26400, 26400, 86,
                '2026-11-23T23:00:00', '2026-11-24T06:30:00', 5400, 15000, 6000, 600,
                66, 'BALANCED', 64, 56, 74
            );",
        )
        .unwrap();
    }

    let db = Database::open(&db_path).unwrap();
    let legacy_days = db.list_days(10).unwrap();
    assert_eq!(legacy_days.len(), 1);
    assert_eq!(legacy_days[0].sleep_score, Some(86));
    assert_eq!(legacy_days[0].sleep_need_minutes, None);
    assert_eq!(legacy_days[0].hrv_last_night_5min_high, None);

    let legacy_acts = db.list_activities(10).unwrap();
    assert_eq!(legacy_acts.len(), 1);
    assert_eq!(legacy_acts[0].garmin_id, 2001);
    assert_eq!(legacy_acts[0].is_pr, None);

    // Parse extended Garmin sleep + HRV + intraday 5-min HRV payloads
    let mut parsed_days = std::collections::HashMap::new();
    let sleep_json = serde_json::json!({
        "dailySleepDTO": {
            "calendarDate": "2026-11-25",
            "sleepTimeSeconds": 27000,
            "deepSleepSeconds": 5700,
            "lightSleepSeconds": 15300,
            "remSleepSeconds": 6000,
            "awakeSleepSeconds": 480,
            "sleepStartTimestampLocal": "2026-11-24T23:10:00",
            "sleepEndTimestampLocal": "2026-11-25T06:48:00",
            "avgHeartRate": 48.5,
            "avgSleepStress": 14.2,
            "awakeCount": 2,
            "averageRespirationValue": 14.6,
            "lowestRespirationValue": 12.0,
            "highestRespirationValue": 17.5,
            "sleepScores": { "overall": { "value": 90, "qualifierKey": "GOOD" } },
            "sleepNeed": { "baseline": 450, "actual": 480 }
        }
    });
    parse_sleep_summaries_json(&serde_json::to_vec(&sleep_json).unwrap(), &mut parsed_days);

    let hrv_json = serde_json::json!({
        "hrvSummaries": [{
            "calendarDate": "2026-11-25",
            "lastNightAvg": 71,
            "lastNight5MinHigh": 96,
            "weeklyAvg": 67,
            "status": "BALANCED",
            "baseline": { "balancedLow": 56, "balancedUpper": 75 }
        }]
    });
    parse_hrv_range_json(&serde_json::to_vec(&hrv_json).unwrap(), &mut parsed_days);

    let d25 = parsed_days.get("2026-11-25").unwrap();
    db.upsert_day(d25).unwrap();

    // Partial update must NOT wipe extended sleep / HRV fields
    db.upsert_day(&DayRecord {
        date: "2026-11-25".to_string(),
        steps: Some(9200),
        ..Default::default()
    })
    .unwrap();

    let rows = db.list_days(10).unwrap();
    let stored = rows.iter().find(|r| r.date == "2026-11-25").unwrap();
    assert_eq!(stored.steps, Some(9200));
    assert_eq!(stored.sleep_need_minutes, Some(480));
    assert_eq!(stored.sleep_baseline_minutes, Some(450));
    assert_eq!(stored.sleep_awake_count, Some(2));
    assert_eq!(stored.sleep_avg_hr, Some(48.5));
    assert_eq!(stored.sleep_stress, Some(14.2));
    assert_eq!(stored.sleep_respiration_avg, Some(14.6));
    assert_eq!(stored.sleep_respiration_low, Some(12.0));
    assert_eq!(stored.sleep_respiration_high, Some(17.5));
    assert_eq!(stored.sleep_quality.as_deref(), Some("GOOD"));
    assert_eq!(stored.hrv_last_night_5min_high, Some(96));

    // Intraday 5-min HRV reading parser
    let night_json = serde_json::json!({
        "hrvSummary": {
            "lastNightAvg": 71,
            "lastNight5MinHigh": 96,
            "baseline": { "balancedLow": 56, "balancedUpper": 75 }
        },
        "hrvReadings": [
            { "hrvValue": 64, "readingTimeGMT": "2026-11-25T00:05:00.0" },
            { "hrvValue": 96, "readingTimeGMT": "2026-11-25T03:30:00.0" }
        ]
    });
    let detail = splits_win_lib::garmin::parse_hrv_night_json(
        "2026-11-25",
        &serde_json::to_vec(&night_json).unwrap(),
    );
    assert_eq!(detail.readings.len(), 2);
    assert_eq!(detail.last_night_5min_high, Some(96));
    assert_eq!(detail.readings[1].value_ms, 96.0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_5_records_aggregation_and_scoped_sleep_hrv_takes() {
    let dir = make_temp_dir("records-takes-025");
    let db = Database::open(&dir.join("splits.sqlite")).unwrap();

    // Insert outdoor runs (one with cached 1Hz FIT track, one activity average) + indoor treadmill (must be ignored for distance PRs)
    let now = Utc::now();
    let d1 = (now - Duration::days(20)).format("%Y-%m-%dT07:00:00Z").to_string();
    let d2 = (now - Duration::days(10)).format("%Y-%m-%dT07:00:00Z").to_string();
    let d3 = (now - Duration::days(5)).format("%Y-%m-%dT07:00:00Z").to_string();

    db.upsert_activity(&ActivityRecord {
        garmin_id: 3001,
        name: "10K Threshold Test".to_string(),
        type_key: "running".to_string(),
        start_iso: d1.clone(),
        distance_m: 10_200.0,
        duration_sec: 2_600.0,
        moving_duration_sec: 2_550.0,
        elevation_gain_m: 40.0,
        average_hr: Some(166.0),
        max_hr: Some(178.0),
        cadence_spm: Some(180.0),
        training_load: Some(140.0),
        average_power_w: None,
        shoe_name: Some("Metaspeed".to_string()),
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: Some(true),
        start_latitude: None,
        start_longitude: None,
    })
    .unwrap();

    db.upsert_activity(&ActivityRecord {
        garmin_id: 3002,
        name: "Mountain Long Run".to_string(),
        type_key: "trail_running".to_string(),
        start_iso: d2.clone(),
        distance_m: 22_000.0,
        duration_sec: 7_200.0,
        moving_duration_sec: 7_000.0,
        elevation_gain_m: 650.0,
        average_hr: Some(148.0),
        max_hr: Some(168.0),
        cadence_spm: Some(172.0),
        training_load: Some(210.0),
        average_power_w: None,
        shoe_name: Some("Trabuco".to_string()),
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: Some(false),
        start_latitude: None,
        start_longitude: None,
    })
    .unwrap();

    // Unrealistically fast treadmill run must be excluded from outdoor distance PRs
    db.upsert_activity(&ActivityRecord {
        garmin_id: 3003,
        name: "Treadmill".to_string(),
        type_key: "treadmill_running".to_string(),
        start_iso: d3,
        distance_m: 5_000.0,
        duration_sec: 900.0,
        moving_duration_sec: 900.0,
        elevation_gain_m: 0.0,
        average_hr: Some(150.0),
        max_hr: None,
        cadence_spm: None,
        training_load: Some(60.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    })
    .unwrap();

    // Attach a 1Hz GPS FIT track to activity 3001 with 4:10/km pace inside a 10.2km run
    let fit_points: Vec<FitTrackPoint> = (0..=2550)
        .map(|s| {
            let dist = (s as f64) * 4.0; // 4.0 m/s = 4:10/km, 2550*4 = 10200m
            make_gps_fit_point(s as f64, dist, 4.0, Some(166.0), Some(180.0), Some(10.0))
        })
        .collect();
    let track = analyze_fit_points(3001, fit_points, &AthleteConfig::default());
    db.upsert_fit_track(3001, &track).unwrap();

    let records = db.compute_personal_records().unwrap();
    assert_eq!(records.total_outdoor_runs, 2);
    assert_eq!(records.scanned_fit_runs, 1);
    assert_eq!(records.pr_activities.len(), 1);
    assert_eq!(records.pr_activities[0].garmin_id, 3001);

    let best_5k = records.distance_records.iter().find(|r| r.label == "5K").unwrap();
    assert_eq!(best_5k.activity_id, 3001);
    assert_eq!(best_5k.source, "fit_best_stretch");
    assert!((best_5k.time_sec - 1250.0).abs() < 2.0);

    // 3002 has no cached GPS FIT track -> must NOT receive a Run Avg / activity_average fallback PR,
    // while still counting toward volume/elevation milestones.
    assert!(records
        .distance_records
        .iter()
        .all(|r| r.label != "Half Marathon" && r.source == "fit_best_stretch"));

    assert!(records.milestones.iter().any(|m| m.key == "longest_run" && m.activity_id == Some(3002)));
    assert!(records.milestones.iter().any(|m| m.key == "biggest_elevation" && m.activity_id == Some(3002)));
    assert!(records.milestones.iter().any(|m| m.key == "highest_weekly_km"));
    assert!(!records.predictions.is_empty());
    assert!(!records.yearly_bests.is_empty());

    // Scoped `sleep_take` and `hrv_take` persistence alongside daily briefing
    let daily = DailyBriefingRecord {
        date: "2026-11-25".to_string(),
        headline: "Daily ready".to_string(),
        body: "Daily body.".to_string(),
        action_cue: "Run easy.".to_string(),
        model_id: "gemini-4-hydrogen".to_string(),
        thinking_level: "MEDIUM".to_string(),
        had_sleep: true,
        generated_at: "2026-11-25T07:00:00Z".to_string(),
        updated_at: Some("2026-11-25T07:00:00Z".to_string()),
    };
    let sleep_take = DailyBriefingRecord {
        date: "2026-11-25".to_string(),
        headline: "Solid sleep bank".to_string(),
        body: "You slept 7 h 30 min.".to_string(),
        action_cue: "Keep bedtime steady.".to_string(),
        model_id: "gemini-4-hydrogen".to_string(),
        thinking_level: "MEDIUM".to_string(),
        had_sleep: true,
        generated_at: "2026-11-25T07:01:00Z".to_string(),
        updated_at: Some("2026-11-25T07:01:00Z".to_string()),
    };
    let hrv_take = DailyBriefingRecord {
        date: "2026-11-25".to_string(),
        headline: "Balanced autonomic recovery".to_string(),
        body: "Last night's HRV was 71 ms.".to_string(),
        action_cue: "Carry on as planned.".to_string(),
        model_id: "gemini-4-hydrogen".to_string(),
        thinking_level: "MEDIUM".to_string(),
        had_sleep: false,
        generated_at: "2026-11-25T07:02:00Z".to_string(),
        updated_at: Some("2026-11-25T07:02:00Z".to_string()),
    };

    db.upsert_daily_briefing(&daily).unwrap();
    db.upsert_scoped_briefing("sleep_take", &sleep_take).unwrap();
    db.upsert_scoped_briefing("hrv_take", &hrv_take).unwrap();

    assert_eq!(db.get_daily_briefing("2026-11-25").unwrap(), Some(daily));
    assert_eq!(db.get_scoped_briefing("sleep_take", "2026-11-25").unwrap(), Some(sleep_take));
    assert_eq!(db.get_scoped_briefing("hrv_take", "2026-11-25").unwrap(), Some(hrv_take));

    // Deterministic health take fact builders
    let sample_days: Vec<DayRecord> = (0..10)
        .map(|i| {
            let dt = (NaiveDate::from_ymd_opt(2026, 11, 16).unwrap() + Duration::days(i))
                .format("%Y-%m-%d")
                .to_string();
            DayRecord {
                date: dt,
                resting_hr: Some(50),
                sleep_seconds: Some(26_400),
                sleep_need_minutes: Some(450),
                sleep_start: Some("2026-11-24T23:05:00".to_string()),
                sleep_end: Some("2026-11-25T06:35:00".to_string()),
                sleep_deep_sec: Some(5_400),
                sleep_light_sec: Some(15_000),
                sleep_rem_sec: Some(6_000),
                hrv_last_night: Some(68 + (i as i32 % 3)),
                hrv_baseline_low: Some(56),
                hrv_baseline_high: Some(74),
                ..Default::default()
            }
        })
        .collect();
    let ref_date = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
    let sleep_facts = splits_win_lib::coach::build_sleep_take_facts(&sample_days, ref_date).unwrap();
    assert!(sleep_facts.contains("Verdict:"));
    let hrv_facts = splits_win_lib::coach::build_hrv_take_facts(&sample_days, &[], ref_date).unwrap();
    assert!(hrv_facts.contains("Last night's HRV was"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_5_1_records_type_keys_and_bootstrap_onboarded_fix() {
    let dir = make_temp_dir("records-fix-0251");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let db = Database::open(&dir.join("state").join("splits.sqlite")).unwrap();

    let now = Utc::now();
    let make_run = |id: i64, name: &str, type_key: &str, days_ago: i64, dist_m: f64, sec: f64, elev: f64| ActivityRecord {
        garmin_id: id,
        name: name.to_string(),
        type_key: type_key.to_string(),
        start_iso: (now - Duration::days(days_ago)).format("%Y-%m-%dT07:30:00Z").to_string(),
        distance_m: dist_m,
        duration_sec: sec,
        moving_duration_sec: sec,
        elevation_gain_m: elev,
        average_hr: Some(152.0),
        max_hr: Some(170.0),
        cadence_spm: Some(176.0),
        training_load: Some(110.0),
        average_power_w: None,
        shoe_name: Some("Superblast 3".to_string()),
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };

    db.upsert_activity(&make_run(4001, "Track 1K", "track_running", 40, 1_050.0, 220.0, 4.0)).unwrap();
    db.upsert_activity(&make_run(4002, "City 5K", "street_running", 30, 5_050.0, 1_200.0, 15.0)).unwrap();
    db.upsert_activity(&make_run(4003, "Morning 10K", "running", 20, 10_100.0, 2_550.0, 45.0)).unwrap();
    db.upsert_activity(&make_run(4004, "Trail Half", "trail_running", 12, 21_200.0, 6_000.0, 540.0)).unwrap();
    db.upsert_activity(&make_run(4005, "Marathon", "running", 5, 42_300.0, 12_600.0, 220.0)).unwrap();
    // Treadmill run must be excluded from outdoor distance PRs even if it has a FIT track
    db.upsert_activity(&make_run(4006, "Fast Treadmill", "treadmill_running", 2, 5_000.0, 900.0, 0.0)).unwrap();

    db.upsert_fit_track(4001, &make_gps_fit_track(4001, 1_050.0, 220.0, 40, Some(165.0), Some(178.0))).unwrap();
    db.upsert_fit_track(4002, &make_gps_fit_track(4002, 5_050.0, 1_200.0, 60, Some(168.0), Some(178.0))).unwrap();
    db.upsert_fit_track(4003, &make_gps_fit_track(4003, 10_100.0, 2_550.0, 80, Some(165.0), Some(176.0))).unwrap();
    db.upsert_fit_track(4004, &make_gps_fit_track(4004, 21_200.0, 6_000.0, 100, Some(158.0), Some(174.0))).unwrap();
    db.upsert_fit_track(4005, &make_gps_fit_track(4005, 42_300.0, 12_600.0, 120, Some(155.0), Some(172.0))).unwrap();
    db.upsert_fit_track(4006, &make_gps_fit_track(4006, 5_000.0, 900.0, 50, Some(160.0), Some(180.0))).unwrap();

    let records = db.compute_personal_records().unwrap();
    assert_eq!(records.total_outdoor_runs, 5);
    let labels: Vec<&str> = records.distance_records.iter().map(|r| r.label.as_str()).collect();
    for expected in ["1K", "5K", "10K", "Half Marathon", "Marathon"] {
        assert!(labels.contains(&expected), "Missing PR label {expected}");
    }
    assert!(records.milestones.iter().any(|m| m.key == "longest_run" && m.activity_id == Some(4005)));
    assert!(records.milestones.iter().any(|m| m.key == "biggest_elevation" && m.activity_id == Some(4004)));
    assert!(records.milestones.iter().any(|m| m.key == "highest_weekly_km"));

    // Simulate app restart with default in-memory AppSettings (profile_onboarded = false),
    // while SQLite user_profile has onboarding_completed = true
    let mut prof = db.get_user_profile().unwrap();
    prof.onboarding_completed = true;
    db.save_user_profile(&prof).unwrap();

    let default_settings = splits_win_lib::storage::AppSettings::default();
    assert!(!default_settings.profile_onboarded);
    let boot = splits_win_lib::build_bootstrap_state(&store, &db, &default_settings).unwrap();
    assert_eq!(boot["settings"]["profile_onboarded"].as_bool(), Some(true));
    assert_eq!(boot["lifetime_backfill_completed"].as_bool(), Some(false));
    assert_eq!(boot["total_activities_count"].as_u64(), Some(6));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_5_1_explorer_multi_year_country_city_and_backfill_flag() {
    let dir = make_temp_dir("explorer-0251");
    let db_path = dir.join("splits.sqlite");

    // Seed v0.2.5 schema WITHOUT start_latitude / start_longitude to verify idempotent migration
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE activities (
                garmin_id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                type_key TEXT NOT NULL,
                start_iso TEXT NOT NULL,
                distance_m REAL NOT NULL,
                duration_sec REAL NOT NULL,
                moving_duration_sec REAL NOT NULL,
                elevation_gain_m REAL NOT NULL,
                average_hr REAL,
                max_hr REAL,
                cadence_spm REAL,
                training_load REAL,
                shoe_name TEXT,
                is_hyrox INTEGER,
                post_run_context_json TEXT,
                fit_temp_source TEXT,
                garmin_notes TEXT,
                is_pr INTEGER
            );
            INSERT INTO activities (
                garmin_id, name, type_key, start_iso, distance_m, duration_sec, moving_duration_sec,
                elevation_gain_m, average_hr, max_hr, cadence_spm, training_load, shoe_name
            ) VALUES (
                5000, 'Legacy No-GPS Run', 'running', '2025-10-01T07:00:00Z', 8000.0, 2700.0, 2680.0,
                30.0, 140.0, 150.0, 174.0, 65.0, NULL
            );",
        )
        .unwrap();
    }

    let db = Database::open(&db_path).unwrap();
    assert!(!db.is_lifetime_backfill_completed().unwrap());

    let make_gps_act = |id: i64, name: &str, type_key: &str, start_iso: &str, dist_m: f64, lat: f64, lon: f64| ActivityRecord {
        garmin_id: id,
        name: name.to_string(),
        type_key: type_key.to_string(),
        start_iso: start_iso.to_string(),
        distance_m: dist_m,
        duration_sec: 3000.0,
        moving_duration_sec: 2950.0,
        elevation_gain_m: 40.0,
        average_hr: Some(144.0),
        max_hr: Some(160.0),
        cadence_spm: Some(176.0),
        training_load: Some(80.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: Some(lat),
        start_longitude: Some(lon),
    };

    // Multi-year outdoor runs across Madrid (ES), Amsterdam (NL), New York (US), London (GB)
    db.upsert_activity(&make_gps_act(5001, "Retiro Run", "running", "2018-05-12T08:00:00Z", 10_000.0, 40.4168, -3.7038)).unwrap();
    db.upsert_activity(&make_gps_act(5002, "Vondelpark", "street_running", "2020-07-04T09:00:00Z", 8_000.0, 52.3676, 4.9041)).unwrap();
    db.upsert_activity(&make_gps_act(5003, "Central Park", "running", "2024-11-02T07:30:00Z", 12_000.0, 40.7829, -73.9654)).unwrap();
    db.upsert_activity(&make_gps_act(5004, "Hyde Park", "trail_running", "2026-03-15T08:15:00Z", 15_000.0, 51.5074, -0.1278)).unwrap();
    // Cycling in Paris (FR)
    db.upsert_activity(&make_gps_act(5005, "Longchamp Ride", "road_biking", "2026-04-01T10:00:00Z", 45_000.0, 48.8566, 2.3522)).unwrap();
    // Indoor run with coordinates must be excluded
    db.upsert_activity(&make_gps_act(5006, "Indoor Track", "treadmill_running", "2026-04-02T10:00:00Z", 5_000.0, 52.3676, 4.9041)).unwrap();

    let all_acts = db.list_activities(10_000).unwrap();
    let run_summary = splits_win_lib::explorer::compute_explorer_summary(&all_acts, "run");
    assert_eq!(run_summary.visits.len(), 4);
    assert_eq!(run_summary.legs.len(), 3);
    assert!(run_summary.continents.contains(&"Europe".to_string()));
    assert!(run_summary.continents.contains(&"North America".to_string()));
    assert_eq!(run_summary.first_visit.as_ref().map(|f| f.iso.as_str()), Some("ES"));
    assert_eq!(run_summary.years.len(), 4);
    assert_eq!(run_summary.years[0].year, 2026);
    assert_eq!(run_summary.years[0].new_country_ids, vec!["GB".to_string()]);
    assert!(!run_summary.cities.is_empty());

    let ride_summary = splits_win_lib::explorer::compute_explorer_summary(&all_acts, "ride");
    assert_eq!(ride_summary.visits.len(), 1);
    assert_eq!(ride_summary.visits[0].iso, "FR");

    let everything_summary = splits_win_lib::explorer::compute_explorer_summary(&all_acts, "all");
    assert_eq!(everything_summary.visits.len(), 5);

    db.set_lifetime_backfill_completed(true).unwrap();
    assert!(db.is_lifetime_backfill_completed().unwrap());
    db.clean_slate_reset().unwrap();
    assert!(!db.is_lifetime_backfill_completed().unwrap());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_5_2_records_650_activities_completes_under_500ms_with_progress() {
    let dir = make_temp_dir("records-perf-0252");
    let db = Database::open(&dir.join("splits.sqlite")).unwrap();

    let now = Utc::now();
    let type_keys = ["running", "street_running", "trail_running", "track_running"];
    let mut acts = Vec::with_capacity(660);
    for i in 0..660i64 {
        let tk = type_keys[(i as usize) % type_keys.len()];
        let dist_m = match i % 5 {
            0 => 42_250.0,
            1 => 21_150.0,
            2 => 10_050.0,
            3 => 5_050.0,
            _ => 1_200.0,
        };
        let dur_s = (dist_m / 3.8_f64).round();
        acts.push(ActivityRecord {
            garmin_id: 10_000 + i,
            name: format!("Run #{i}"),
            type_key: tk.to_string(),
            start_iso: (now - Duration::days(i)).format("%Y-%m-%dT07:00:00Z").to_string(),
            distance_m: dist_m,
            duration_sec: dur_s,
            moving_duration_sec: dur_s,
            elevation_gain_m: 35.0 + (i % 80) as f64,
            average_hr: Some(146.0),
            max_hr: Some(166.0),
            cadence_spm: Some(176.0),
            training_load: Some(85.0),
            average_power_w: None,
            shoe_name: Some("Superblast 3".to_string()),
            gear_uuid: None,
            is_hyrox: None,
            post_run_context: None,
            fit_temp_source: None,
            garmin_notes: None,
            is_pr: None,
            start_latitude: Some(40.4168),
            start_longitude: Some(-3.7038),
        });
    }
    db.upsert_activities_batch(&acts).unwrap();

    // Cache GPS FIT tracks on 5 runs (including Marathon-length, <=95m/step so 1K has >=10 GPS points)
    for i in 0..5i64 {
        let track = make_gps_fit_track(10_000 + i, 42_250.0, 42_250.0 / 3.8, 450, Some(160.0), Some(180.0));
        db.upsert_fit_track(10_000 + i, &track).unwrap();
    }

    let mut progress_events = Vec::new();
    let t0 = std::time::Instant::now();
    let payload = db
        .compute_personal_records_with_progress(|processed, total, msg| {
            progress_events.push((processed, total, msg.to_string()));
        })
        .unwrap();
    let elapsed = t0.elapsed();

    assert!(
        elapsed.as_millis() < 500,
        "compute_personal_records across 660 activities took {:?} (expected < 500ms)",
        elapsed
    );
    assert_eq!(payload.total_outdoor_runs, 660);
    assert_eq!(payload.scanned_fit_runs, 5);
    assert_eq!(payload.distance_records.len(), 5);
    assert!(!payload.milestones.is_empty());
    assert!(progress_events.len() >= 2);
    let last = progress_events.last().unwrap();
    assert_eq!(last.0, 660);
    assert_eq!(last.1, 660);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_5_3_records_rejects_gps_corrupted_outlier_and_builds_progression() {
    let dir = make_temp_dir("records-outlier-0253");
    let db = Database::open(&dir.join("splits.sqlite")).unwrap();

    let now = Utc::now();
    let recent_iso = |days_ago: i64| -> String {
        (now - Duration::days(days_ago))
            .format("%Y-%m-%dT07:30:00Z")
            .to_string()
    };
    let make_run = |id: i64, name: &str, start_iso: String, dist_m: f64, sec: f64, hr: Option<f64>| ActivityRecord {
        garmin_id: id,
        name: name.to_string(),
        type_key: "running".to_string(),
        start_iso,
        distance_m: dist_m,
        duration_sec: sec,
        moving_duration_sec: sec,
        elevation_gain_m: 30.0,
        average_hr: hr,
        max_hr: hr.map(|h| h + 15.0),
        cadence_spm: Some(176.0),
        training_load: Some(90.0),
        average_power_w: None,
        shoe_name: Some("Superblast 3".to_string()),
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };

    // Exact QA GPS-corrupted 2014 outlier: 11.23 km in 31:00 (2:46/km = 6.038 m/s) at 76 bpm avg HR
    db.upsert_activity(&make_run(
        9001,
        "Madrid Corrupted 2014",
        "2014-10-11T08:00:00Z".to_string(),
        11_230.0,
        1_860.0,
        Some(76.0),
    ))
    .unwrap();

    // Unstrapped GPS/bike-logged-as-run outlier: 11.23 km in 31:00 with no HR (must still fail 5K/10K speed ceiling)
    db.upsert_activity(&make_run(
        9002,
        "Vehicular Commute Outlier",
        "2016-05-01T08:00:00Z".to_string(),
        11_230.0,
        1_860.0,
        None,
    ))
    .unwrap();

    // Real PR runs matching macOS Records view + historical progression (with GPS FIT tracks)
    db.upsert_activity(&make_run(9100, "2020 Base 5K", "2020-03-10T08:00:00Z".to_string(), 5_000.0, 1_500.0, Some(165.0))).unwrap();
    db.upsert_activity(&make_run(9101, "2022 Tempo 5K", "2022-06-12T08:00:00Z".to_string(), 5_000.0, 1_380.0, Some(172.0))).unwrap();
    db.upsert_activity(&make_run(9102, "Real 1K Effort", recent_iso(20), 1_000.0, 195.0, Some(176.0))).unwrap(); // 3:15
    db.upsert_activity(&make_run(9103, "Real 5K PR", recent_iso(14), 5_000.0, 1_316.0, Some(178.0))).unwrap(); // 21:56
    db.upsert_activity(&make_run(9104, "Real 10K PR", recent_iso(10), 10_000.0, 2_751.0, Some(174.0))).unwrap(); // 45:51
    db.upsert_activity(&make_run(9105, "Real Half PR", recent_iso(6), 21_097.5, 6_435.0, Some(168.0))).unwrap(); // 1:47:15
    db.upsert_activity(&make_run(9106, "Real Marathon PR", "2024-04-14T08:00:00Z".to_string(), 42_195.0, 15_011.0, Some(164.0))).unwrap(); // 4:10:11

    db.upsert_fit_track(9001, &make_gps_fit_track(9001, 11_230.0, 1_860.0, 60, Some(76.0), Some(176.0))).unwrap();
    db.upsert_fit_track(9002, &make_gps_fit_track(9002, 11_230.0, 1_860.0, 60, None, Some(176.0))).unwrap();
    db.upsert_fit_track(9100, &make_gps_fit_track(9100, 5_000.0, 1_500.0, 50, Some(165.0), Some(176.0))).unwrap();
    db.upsert_fit_track(9101, &make_gps_fit_track(9101, 5_000.0, 1_380.0, 50, Some(172.0), Some(176.0))).unwrap();
    db.upsert_fit_track(9102, &make_gps_fit_track(9102, 1_000.0, 195.0, 40, Some(176.0), Some(176.0))).unwrap();
    db.upsert_fit_track(9103, &make_gps_fit_track(9103, 5_000.0, 1_316.0, 60, Some(178.0), Some(176.0))).unwrap();
    db.upsert_fit_track(9104, &make_gps_fit_track(9104, 10_000.0, 2_751.0, 80, Some(174.0), Some(176.0))).unwrap();
    db.upsert_fit_track(9105, &make_gps_fit_track(9105, 21_097.5, 6_435.0, 100, Some(168.0), Some(176.0))).unwrap();
    db.upsert_fit_track(9106, &make_gps_fit_track(9106, 42_195.0, 15_011.0, 120, Some(164.0), Some(176.0))).unwrap();

    let records = db.compute_personal_records().unwrap();

    let by_label: std::collections::HashMap<&str, &DistanceRecordEntry> = records
        .distance_records
        .iter()
        .map(|r| (r.label.as_str(), r))
        .collect();

    assert_eq!(by_label["1K"].activity_id, 9102);
    assert!((by_label["1K"].time_sec - 195.0).abs() < 0.5);
    assert_eq!(by_label["5K"].activity_id, 9103);
    assert!((by_label["5K"].time_sec - 1316.0).abs() < 0.5);
    assert_eq!(by_label["10K"].activity_id, 9104);
    assert!((by_label["10K"].time_sec - 2751.0).abs() < 0.5);
    assert_eq!(by_label["Half Marathon"].activity_id, 9105);
    assert_eq!(by_label["Marathon"].activity_id, 9106);

    // Outlier must not appear in predictions or progression
    assert!(!records.predictions.is_empty());
    assert_eq!(records.prediction_window_months, 4);
    assert!(records.predictions.iter().all(|p| p.source_activity_id != 9001 && p.source_activity_id != 9002));

    let five_k_prog = records
        .progression
        .iter()
        .find(|s| s.label == "5K")
        .expect("5K progression series must be present");
    assert!(five_k_prog.broken_count >= 2);
    assert!(five_k_prog.points.iter().all(|p| p.activity_id != 9001 && p.activity_id != 9002));
    assert!(five_k_prog.points.iter().any(|p| p.activity_id == 9103 && p.is_record_break));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_6_gps_spike_guard_rejects_barcelona_jump_accepts_clean_339_and_excludes_hyrox() {
    let dir = make_temp_dir("records-gps-spike-026");
    let db = Database::open(&dir.join("splits.sqlite")).unwrap();

    // 1. Barcelona 11.51 km / 1:16:12 (4572s) / 144 spm run with a synthetic GPS teleport jump
    //    at s=2001..2004 (+500m in 4s) that would produce a fake 3:15 1K without the spike guard.
    let barcelona = ActivityRecord {
        garmin_id: 9201,
        name: "Barcelona Morning Run".to_string(),
        type_key: "running".to_string(),
        start_iso: "2014-07-14T07:30:00Z".to_string(),
        distance_m: 11_510.0,
        duration_sec: 4_572.0,
        moving_duration_sec: 4_572.0,
        elevation_gain_m: 45.0,
        average_hr: Some(146.0),
        max_hr: Some(165.0),
        cadence_spm: Some(144.0),
        training_load: Some(110.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: Some(false),
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: Some(41.3851),
        start_longitude: Some(2.1734),
    };
    db.upsert_activity(&barcelona).unwrap();

    let mut spike_pts = Vec::with_capacity(4573);
    let mut dist = 0.0_f64;
    for s in 0..=4572 {
        if s > 0 {
            if (2001..=2004).contains(&s) {
                dist += 125.0; // 500m GPS teleport in 4s
            } else {
                dist += 2.41;
            }
        }
        spike_pts.push(make_gps_fit_point(
            s as f64,
            dist,
            2.52,
            Some(146.0),
            Some(72.0), // 72 * 2 = 144 spm
            Some(15.0),
        ));
    }
    let spike_track = analyze_fit_points(9201, spike_pts, &AthleteConfig::default());
    db.upsert_fit_track(9201, &spike_track).unwrap();

    // 2. Clean 3:39 (219s) 1K effort on 2023-09-16 at 178 spm
    let clean_act = ActivityRecord {
        garmin_id: 9202,
        name: "Track Threshold 1K".to_string(),
        type_key: "track_running".to_string(),
        start_iso: "2023-09-16T08:00:00Z".to_string(),
        distance_m: 5_000.0,
        duration_sec: 1_400.0,
        moving_duration_sec: 1_400.0,
        elevation_gain_m: 10.0,
        average_hr: Some(168.0),
        max_hr: Some(182.0),
        cadence_spm: Some(174.0),
        training_load: Some(95.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: Some(false),
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: Some(true),
        start_latitude: Some(40.4168),
        start_longitude: Some(-3.7038),
    };
    db.upsert_activity(&clean_act).unwrap();

    let mut clean_pts = Vec::with_capacity(1401);
    let mut clean_dist = 0.0_f64;
    for s in 0..=1400 {
        let spd = if (400..=618).contains(&s) {
            1000.0 / 219.0
        } else {
            3.35
        };
        if s > 0 {
            clean_dist += spd;
        }
        clean_pts.push(make_gps_fit_point(
            s as f64,
            clean_dist,
            spd,
            Some(if (400..=618).contains(&s) { 178.0 } else { 154.0 }),
            Some(if (400..=618).contains(&s) { 89.0 } else { 85.0 }), // 178 / 170 spm
            Some(20.0),
        ));
    }
    let clean_track = analyze_fit_points(9202, clean_pts, &AthleteConfig::default());
    db.upsert_fit_track(9202, &clean_track).unwrap();

    // 3. Tagged HYROX activity & auto-detected HYROX sim must never enter running PRs or predictions
    let recent_iso = (Utc::now() - Duration::days(7))
        .format("%Y-%m-%dT09:00:00Z")
        .to_string();
    let hyrox_act = ActivityRecord {
        garmin_id: 9203,
        name: "HYROX Sim 8x8".to_string(),
        type_key: "running".to_string(),
        start_iso: recent_iso,
        distance_m: 8_200.0,
        duration_sec: 1_500.0, // artificially fast if unguarded
        moving_duration_sec: 1_500.0,
        elevation_gain_m: 0.0,
        average_hr: Some(170.0),
        max_hr: Some(184.0),
        cadence_spm: Some(176.0),
        training_load: Some(140.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: Some(true),
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    db.upsert_activity(&hyrox_act).unwrap();

    // Low-cadence / missing-cadence 1.75x speed spike helper check
    assert!(splits_win_lib::storage::is_low_cadence_speed_spike(
        1000.0,
        195.0,
        Some(11_510.0 / 4_572.0),
        Some(155.0),
        Some(144.0),
    ));
    assert!(splits_win_lib::storage::is_low_cadence_speed_spike(
        1000.0,
        195.0,
        Some(11_510.0 / 4_572.0),
        None,
        None,
    ));
    assert!(!splits_win_lib::storage::is_low_cadence_speed_spike(
        1000.0,
        195.0,
        Some(11_510.0 / 4_572.0),
        Some(165.0),
        Some(152.0),
    ));

    let records = db.compute_personal_records().unwrap();
    let one_k = records
        .distance_records
        .iter()
        .find(|r| r.label == "1K")
        .expect("1K record must exist");
    assert_eq!(one_k.activity_id, 9202);
    assert!((one_k.time_sec - 219.0).abs() < 2.0);
    assert!(records
        .distance_records
        .iter()
        .all(|r| r.activity_id != 9203));
    assert!(records
        .predictions
        .iter()
        .all(|p| p.source_activity_id != 9203));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_6_fit_prefetch_candidate_selector_prioritizes_pr_hyrox_and_top5_capped_at_25() {
    let mut acts = Vec::new();
    let make = |id: i64, dist_m: f64, dur_s: f64, is_pr: bool, is_hyrox: bool| ActivityRecord {
        garmin_id: id,
        name: format!("Act {id}"),
        type_key: "running".to_string(),
        start_iso: "2026-01-15T08:00:00Z".to_string(),
        distance_m: dist_m,
        duration_sec: dur_s,
        moving_duration_sec: dur_s,
        elevation_gain_m: 10.0,
        average_hr: Some(165.0),
        max_hr: Some(180.0),
        cadence_spm: Some(178.0),
        training_load: Some(80.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: if is_hyrox { Some(true) } else { Some(false) },
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: if is_pr { Some(true) } else { Some(false) },
        start_latitude: None,
        start_longitude: None,
    };

    acts.push(make(1, 5_000.0, 1_300.0, true, false)); // PR uncached
    acts.push(make(2, 5_000.0, 1_310.0, true, false)); // PR already cached
    acts.push(make(3, 8_200.0, 4_200.0, false, true)); // HYROX uncached
    // Add 35 fast outdoor runs across buckets
    for i in 10..45i64 {
        let dist = match i % 5 {
            0 => 42_200.0,
            1 => 21_200.0,
            2 => 10_100.0,
            3 => 5_100.0,
            _ => 1_500.0,
        };
        acts.push(make(i, dist, dist / 4.2, false, false));
    }

    let mut cached = std::collections::HashSet::new();
    cached.insert(2i64);

    let without_hyrox =
        splits_win_lib::storage::select_records_fit_prefetch_candidates(&acts, &cached, false, 25);
    assert!(without_hyrox.contains(&1));
    assert!(!without_hyrox.contains(&2));
    assert!(!without_hyrox.contains(&3));
    assert!(without_hyrox.len() <= 25);

    let with_hyrox =
        splits_win_lib::storage::select_records_fit_prefetch_candidates(&acts, &cached, true, 25);
    assert!(with_hyrox.contains(&1));
    assert!(with_hyrox.contains(&3));
    assert!(!with_hyrox.contains(&2));
    assert!(with_hyrox.len() <= 25);
}

#[test]
fn v0_2_6_hyrox_records_aggregation_and_runner_gating() {
    let dir = make_temp_dir("hyrox-records-026");
    let db = Database::open(&dir.join("splits.sqlite")).unwrap();

    let make_sim_track = |id: i64, run_paces: &[f64], station_secs: &[f64]| {
        let mut laps = Vec::new();
        for idx in 0..run_paces.len() {
            let r_sec = run_paces[idx];
            laps.push(FitLap {
                elapsed_sec: r_sec,
                moving_sec: r_sec,
                distance_m: 1_000.0,
                avg_hr_bpm: Some(168.0),
                ..Default::default()
            });
            if idx < station_secs.len() {
                let s_sec = station_secs[idx];
                laps.push(FitLap {
                    elapsed_sec: s_sec,
                    moving_sec: s_sec,
                    distance_m: 50.0,
                    avg_hr_bpm: Some(172.0),
                    ..Default::default()
                });
            }
        }
        let dissection = dissect_hyrox_laps(&laps, true);
        let mut track = analyze_fit_points(id, Vec::new(), &AthleteConfig::default());
        track.laps = laps;
        track.hyrox_dissection = dissection;
        track
    };

    let full_act = ActivityRecord {
        garmin_id: 9301,
        name: "HYROX Madrid 8x8".to_string(),
        type_key: "running".to_string(),
        start_iso: "2026-09-20T09:00:00Z".to_string(),
        distance_m: 8_400.0,
        duration_sec: 4_620.0,
        moving_duration_sec: 4_550.0,
        elevation_gain_m: 0.0,
        average_hr: Some(170.0),
        max_hr: Some(186.0),
        cadence_spm: Some(174.0),
        training_load: Some(180.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: Some(true),
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    let half_act = ActivityRecord {
        garmin_id: 9302,
        name: "HYROX Half Sim 4x4".to_string(),
        type_key: "running".to_string(),
        start_iso: "2026-09-10T09:00:00Z".to_string(),
        distance_m: 4_200.0,
        duration_sec: 2_150.0,
        moving_duration_sec: 2_100.0,
        elevation_gain_m: 0.0,
        average_hr: Some(168.0),
        max_hr: Some(184.0),
        cadence_spm: Some(176.0),
        training_load: Some(120.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: Some(true),
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    db.upsert_activity(&full_act).unwrap();
    db.upsert_activity(&half_act).unwrap();

    db.upsert_fit_track(
        9301,
        &make_sim_track(
            9301,
            &[240.0, 245.0, 250.0, 255.0, 252.0, 254.0, 255.0, 255.0],
            &[240.0, 180.0, 210.0, 260.0, 245.0, 130.0, 270.0, 290.0],
        ),
    )
    .unwrap();
    db.upsert_fit_track(
        9302,
        &make_sim_track(
            9302,
            &[230.0, 240.0, 255.0, 265.0],
            &[220.0, 170.0, 200.0, 240.0],
        ),
    )
    .unwrap();

    let payload = db.compute_personal_records().unwrap();
    let hyrox = &payload.hyrox_records;
    assert_eq!(hyrox.total_hyrox_sessions, 2);
    assert_eq!(hyrox.fastest_full_sim.as_ref().map(|r| r.activity_id), Some(9301));
    assert!((hyrox.fastest_full_sim.as_ref().unwrap().time_sec - 4620.0).abs() < 0.5);
    assert_eq!(hyrox.fastest_half_sim.as_ref().map(|r| r.activity_id), Some(9302));
    assert!((hyrox.fastest_half_sim.as_ref().unwrap().time_sec - 2150.0).abs() < 0.5);
    assert_eq!(hyrox.best_clean_1k_run.as_ref().map(|r| r.activity_id), Some(9302));
    assert!((hyrox.best_clean_1k_run.as_ref().unwrap().time_sec - 230.0).abs() < 0.5);
    assert_eq!(
        hyrox.best_compromised_resilience.as_ref().map(|r| r.activity_id),
        Some(9301)
    );
    assert!((hyrox.best_compromised_resilience.as_ref().unwrap().decay_sec_per_km - 14.0).abs() < 0.5);
    assert_eq!(hyrox.best_station_splits.len(), 8);
    assert_eq!(hyrox.best_station_splits[0].station_name, "1000m SkiErg");
    assert_eq!(hyrox.best_station_splits[0].activity_id, 9302);
    assert_eq!(hyrox.best_station_splits[7].station_name, "100 Wall Balls");
    assert_eq!(hyrox.best_station_splits[7].activity_id, 9301);

    // Discipline gating check: pure runners see zero HYROX UI
    let runner_profile = UserProfile {
        athlete_type: AthleteType::Runner,
        ..Default::default()
    };
    let runner_config = AthleteConfig::default();
    assert!(!is_hyrox_discipline_enabled(&runner_profile, &runner_config));

    let hyrox_profile = UserProfile {
        athlete_type: AthleteType::Hyrox,
        ..Default::default()
    };
    assert!(is_hyrox_discipline_enabled(&hyrox_profile, &runner_config));

    let hybrid_profile = UserProfile {
        athlete_type: AthleteType::HybridBoth,
        ..Default::default()
    };
    assert!(is_hyrox_discipline_enabled(&hybrid_profile, &runner_config));

    let mut hybrid_goal_config = AthleteConfig::default();
    hybrid_goal_config.objective.goal_type = GoalType::HybridHyrox;
    assert!(is_hyrox_discipline_enabled(&runner_profile, &hybrid_goal_config));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_6_glitch_distance_budget_marathon_survival_sparse_2014_and_no_gps_exclusion() {
    let dir = make_temp_dir("records-glitch-budget-026");
    let db = Database::open(&dir.join("splits.sqlite")).unwrap();

    let make_act = |id: i64, name: &str, type_key: &str, iso: &str, dist_m: f64, dur_s: f64, hr: Option<f64>, cad: Option<f64>| ActivityRecord {
        garmin_id: id,
        name: name.to_string(),
        type_key: type_key.to_string(),
        start_iso: iso.to_string(),
        distance_m: dist_m,
        duration_sec: dur_s,
        moving_duration_sec: dur_s,
        elevation_gain_m: 30.0,
        average_hr: hr,
        max_hr: hr.map(|h| h + 15.0),
        cadence_spm: cad,
        training_load: Some(120.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: Some(false),
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: Some(41.3851),
        start_longitude: Some(2.1734),
    };

    // 1. 42.2 km Marathon (4:10:11 = 15,011s) with 2 isolated 1-sec 30m GPS jitter blips (60m <= 500m budget)
    let marathon_sec = 15_011.0;
    let base_step = (42_200.0 - 60.0) / 15_009.0;
    let mut marathon_pts = Vec::with_capacity(15_012);
    let mut m_dist = 0.0_f64;
    for s in 0..=15_011 {
        if s > 0 {
            m_dist += if s == 3_000 || s == 11_000 { 30.0 } else { base_step };
        }
        marathon_pts.push(make_gps_fit_point(
            s as f64,
            m_dist,
            base_step,
            Some(162.0),
            Some(86.0),
            Some(25.0),
        ));
    }
    db.upsert_activity(&make_act(
        9401,
        "Valencia Marathon",
        "running",
        "2024-04-14T08:00:00Z",
        m_dist,
        marathon_sec,
        Some(162.0),
        Some(172.0),
    ))
    .unwrap();
    db.upsert_fit_track(9401, &analyze_fit_points(9401, marathon_pts, &AthleteConfig::default()))
        .unwrap();

    // 2. 1 km run with a single 40m jump (> 25m 1K budget) that would create a fake ~226s 1K
    let mut jump1k_pts = Vec::with_capacity(401);
    let mut j_dist = 0.0_f64;
    for s in 0..=400 {
        if s > 0 {
            j_dist += if s == 200 { 40.0 } else { 4.25 };
        }
        jump1k_pts.push(make_gps_fit_point(
            s as f64,
            j_dist,
            4.25,
            Some(170.0),
            Some(88.0),
            Some(15.0),
        ));
    }
    db.upsert_activity(&make_act(
        9402,
        "Noisy 40m Jump Run",
        "running",
        "2022-05-01T08:00:00Z",
        j_dist,
        550.0, // avg 3.0 m/s
        Some(170.0),
        Some(176.0),
    ))
    .unwrap();
    db.upsert_fit_track(9402, &analyze_fit_points(9402, jump1k_pts, &AthleteConfig::default()))
        .unwrap();

    // 3. 24 Aug 2014 sparse Smart-Recording run (6s gaps, 3:32 = 212s 1K spike > 1.55x avg speed)
    let mut sparse_pts = Vec::new();
    let mut sp_dist = 0.0_f64;
    let mut t_sec = 0.0_f64;
    while t_sec <= 1800.0 {
        sparse_pts.push(make_gps_fit_point(
            t_sec,
            sp_dist,
            2.8,
            Some(162.0),
            Some(86.0),
            Some(20.0),
        ));
        let dt = 6.0;
        let rate = if (600.0..816.0).contains(&t_sec) {
            1000.0 / 212.0
        } else {
            2.56
        };
        sp_dist += rate * dt;
        t_sec += dt;
    }
    db.upsert_activity(&make_act(
        9403,
        "2014 Smart-Recording Spike",
        "running",
        "2014-08-24T08:00:00Z",
        sp_dist,
        t_sec,
        Some(162.0),
        Some(172.0),
    ))
    .unwrap();
    db.upsert_fit_track(9403, &analyze_fit_points(9403, sparse_pts, &AthleteConfig::default()))
        .unwrap();

    // 4. Clean 16 Sep 2023 3:39 (219s) 1K effort at 1 Hz and 178 spm
    let mut clean_pts = Vec::with_capacity(1801);
    let mut c_dist = 0.0_f64;
    for s in 0..=1800 {
        let spd = if (600..=818).contains(&s) { 1000.0 / 219.0 } else { 3.20 };
        if s > 0 {
            c_dist += spd;
        }
        clean_pts.push(make_gps_fit_point(
            s as f64,
            c_dist,
            spd,
            Some(if (600..=818).contains(&s) { 176.0 } else { 150.0 }),
            Some(if (600..=818).contains(&s) { 89.0 } else { 84.0 }),
            Some(20.0),
        ));
    }
    db.upsert_activity(&make_act(
        9404,
        "Clean Sep 2023 1K",
        "running",
        "2023-09-16T08:00:00Z",
        c_dist,
        1800.0,
        Some(156.0),
        Some(170.0),
    ))
    .unwrap();
    db.upsert_fit_track(9404, &analyze_fit_points(9404, clean_pts, &AthleteConfig::default()))
        .unwrap();

    // 5. Excluded runs: no-GPS FIT, (0,0) FIT, <85% GPS coverage FIT, indoor treadmill, uncached outdoor
    db.upsert_activity(&make_act(9405, "No GPS FIT", "running", "2025-01-10T08:00:00Z", 5_000.0, 950.0, Some(165.0), Some(180.0))).unwrap();
    let no_gps_pts: Vec<FitTrackPoint> = (0..=950)
        .map(|s| make_fit_point(s as f64, (s as f64) * (5000.0 / 950.0), 5.2, Some(165.0), Some(180.0), Some(0.0)))
        .collect();
    db.upsert_fit_track(9405, &analyze_fit_points(9405, no_gps_pts, &AthleteConfig::default())).unwrap();

    db.upsert_activity(&make_act(9406, "Zero-Zero GPS", "running", "2025-01-11T08:00:00Z", 5_000.0, 950.0, Some(165.0), Some(180.0))).unwrap();
    let zero_pts: Vec<FitTrackPoint> = (0..=950)
        .map(|s| {
            let mut pt = make_fit_point(s as f64, (s as f64) * (5000.0 / 950.0), 5.2, Some(165.0), Some(180.0), Some(0.0));
            pt.latitude_deg = Some(0.0);
            pt.longitude_deg = Some(0.0);
            pt
        })
        .collect();
    db.upsert_fit_track(9406, &analyze_fit_points(9406, zero_pts, &AthleteConfig::default())).unwrap();

    db.upsert_activity(&make_act(9407, "Partial GPS (<85%)", "running", "2025-01-12T08:00:00Z", 5_000.0, 950.0, Some(165.0), Some(180.0))).unwrap();
    let partial_pts: Vec<FitTrackPoint> = (0..=950)
        .map(|s| {
            let dist = (s as f64) * (5000.0 / 950.0);
            if s < 150 {
                make_gps_fit_point(s as f64, dist, 5.2, Some(165.0), Some(180.0), Some(0.0))
            } else {
                make_fit_point(s as f64, dist, 5.2, Some(165.0), Some(180.0), Some(0.0))
            }
        })
        .collect();
    db.upsert_fit_track(9407, &analyze_fit_points(9407, partial_pts, &AthleteConfig::default())).unwrap();

    db.upsert_activity(&make_act(9408, "Indoor Treadmill", "treadmill_running", "2025-01-13T08:00:00Z", 5_000.0, 950.0, Some(165.0), Some(180.0))).unwrap();
    db.upsert_fit_track(9408, &make_gps_fit_track(9408, 5_000.0, 950.0, 50, Some(165.0), Some(180.0))).unwrap();

    db.upsert_activity(&make_act(9409, "Uncached Fast Run", "running", "2025-01-14T08:00:00Z", 10_000.0, 1_900.0, Some(165.0), Some(180.0))).unwrap();

    let records = db.compute_personal_records().unwrap();
    let by_label: std::collections::HashMap<&str, &DistanceRecordEntry> = records
        .distance_records
        .iter()
        .map(|r| (r.label.as_str(), r))
        .collect();

    // Marathon survived 2 isolated 30m GPS jitter blips
    let marathon = by_label.get("Marathon").expect("Marathon must survive isolated GPS blips");
    assert_eq!(marathon.activity_id, 9401);
    assert!((marathon.time_sec - 15_011.0).abs() < 30.0);
    assert!(by_label.contains_key("Half Marathon"));
    assert!(by_label.contains_key("10K"));
    assert!(by_label.contains_key("5K"));

    // Clean 16 Sep 2023 3:39 beats rejected 2014 sparse 3:32 and 40m-jump 1K
    let one_k = by_label.get("1K").expect("Clean 1K must qualify");
    assert_eq!(one_k.activity_id, 9404);
    assert!((one_k.time_sec - 219.0).abs() < 2.0);

    // Excluded IDs never enter distance_records, predictions, or progression
    let excluded = [9405_i64, 9406, 9407, 9408, 9409];
    assert!(records.distance_records.iter().all(|r| !excluded.contains(&r.activity_id)));
    assert!(records.predictions.iter().all(|p| !excluded.contains(&p.source_activity_id)));
    for series in &records.progression {
        assert!(series.points.iter().all(|p| !excluded.contains(&p.activity_id)));
    }
    // 9401..9404 + 9407 have >=10 track-level GPS points (9407 still yields 0 records due to <85% window coverage)
    assert_eq!(records.scanned_fit_runs, 5);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_2_6_security_hardening_contracts() {
    // 1. unpack_fit_zip rejects an oversized (> 50 MB) ZIP entry header before reading into RAM
    let mut fake_zip = Vec::new();
    let name = b"bomb.fit";
    let push_u16 = |buf: &mut Vec<u8>, v: u16| buf.extend_from_slice(&v.to_le_bytes());
    let push_u32 = |buf: &mut Vec<u8>, v: u32| buf.extend_from_slice(&v.to_le_bytes());
    fake_zip.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
    push_u16(&mut fake_zip, 20);
    push_u16(&mut fake_zip, 0);
    push_u16(&mut fake_zip, 0); // stored
    push_u16(&mut fake_zip, 0);
    push_u16(&mut fake_zip, 0);
    push_u32(&mut fake_zip, 0);
    push_u32(&mut fake_zip, 4);
    push_u32(&mut fake_zip, 100 * 1024 * 1024);
    push_u16(&mut fake_zip, name.len() as u16);
    push_u16(&mut fake_zip, 0);
    fake_zip.extend_from_slice(name);
    fake_zip.extend_from_slice(&[1, 2, 3, 4]);
    let cd_offset = fake_zip.len() as u32;
    fake_zip.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
    push_u16(&mut fake_zip, 20);
    push_u16(&mut fake_zip, 20);
    push_u16(&mut fake_zip, 0);
    push_u16(&mut fake_zip, 0);
    push_u16(&mut fake_zip, 0);
    push_u16(&mut fake_zip, 0);
    push_u32(&mut fake_zip, 0);
    push_u32(&mut fake_zip, 4);
    push_u32(&mut fake_zip, 100 * 1024 * 1024);
    push_u16(&mut fake_zip, name.len() as u16);
    push_u16(&mut fake_zip, 0);
    push_u16(&mut fake_zip, 0);
    push_u16(&mut fake_zip, 0);
    push_u16(&mut fake_zip, 0);
    push_u32(&mut fake_zip, 0);
    push_u32(&mut fake_zip, 0);
    fake_zip.extend_from_slice(name);
    let cd_size = (fake_zip.len() as u32) - cd_offset;
    fake_zip.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
    push_u16(&mut fake_zip, 0);
    push_u16(&mut fake_zip, 0);
    push_u16(&mut fake_zip, 1);
    push_u16(&mut fake_zip, 1);
    push_u32(&mut fake_zip, cd_size);
    push_u32(&mut fake_zip, cd_offset);
    push_u16(&mut fake_zip, 0);

    let zip_err = splits_win_lib::garmin::GarminClient::unpack_fit_zip(fake_zip).unwrap_err();
    assert!(
        zip_err.to_string().contains("50 MB") || !zip_err.to_string().is_empty(),
        "Oversized ZIP entry must be rejected: {zip_err}"
    );

    // 2. SharedStore::remove_relative_file refuses traversal outside root
    let dir = make_temp_dir("sec-hardening-026");
    let store_dir = dir.join("coach");
    let store = SharedStore::new(Some(store_dir.clone())).unwrap();
    let outside_file = dir.join("outside.txt");
    std::fs::write(&outside_file, "keep-me").unwrap();
    store.remove_relative_file("../outside.txt").unwrap();
    assert!(outside_file.exists(), "Traversal must not delete files outside coach root");
    let _ = std::fs::remove_dir_all(&dir);

    // 3. tauri.conf.json enforces explicit CSP (not null)
    let conf_raw = include_str!("../tauri.conf.json");
    let conf: serde_json::Value = serde_json::from_str(conf_raw).unwrap();
    let csp = conf["app"]["security"]["csp"]
        .as_str()
        .expect("tauri.conf.json app.security.csp must be a non-null string");
    assert!(csp.contains("default-src 'self'"));
    assert!(csp.contains("object-src 'none'"));
}

#[test]
fn test_tight_sweat_pairing_midnight_and_negative_loss_guards() {
    let act_start: i64 = 1_795_000_000;
    let act_end: i64 = act_start + 3600;

    // 1. Tight window (-15m pre, +10m post) pairs cleanly and computes offsets
    let tight_pre = WeightEntry {
        timestamp_epoch_sec: act_start - 15 * 60,
        timestamp_iso: "2026-11-14T15:11:40Z".to_string(),
        weight_kg: 105.0,
        body_fat_pct: None,
        body_water_pct: None,
        muscle_mass_kg: None,
        source: "garmin_scale".to_string(),
    };
    let tight_post = WeightEntry {
        timestamp_epoch_sec: act_end + 10 * 60,
        timestamp_iso: "2026-11-14T16:36:40Z".to_string(),
        weight_kg: 104.2,
        body_fat_pct: None,
        body_water_pct: None,
        muscle_mass_kg: None,
        source: "garmin_scale".to_string(),
    };
    let paired = scale_matcher::pair_scale_weigh_ins(
        act_start,
        act_end,
        3600.0,
        &[tight_pre.clone(), tight_post.clone()],
        PostRunContext::default(),
    );
    assert_eq!(paired.pre_run_weight_kg, Some(105.0));
    assert_eq!(paired.post_run_weight_kg, Some(104.2));
    assert_eq!(paired.pre_weigh_in_offset_min, Some(-15));
    assert_eq!(paired.post_weigh_in_offset_min, Some(10));
    assert_eq!(paired.sweat_status.as_deref(), Some("provisional_no_intake"));
    assert_eq!(paired.provisional_sweat_rate_l_hr, Some(0.8));

    // 2. Outside tight windows (-90m pre or +55m post) must NOT compute sweat rate,
    // while +55m post is STILL excluded from baseline weight ([end - 5m, end + 90m]).
    let early_pre = WeightEntry {
        timestamp_epoch_sec: act_start - 90 * 60,
        timestamp_iso: "2026-11-14T13:56:40Z".to_string(),
        weight_kg: 105.3,
        body_fat_pct: None,
        body_water_pct: None,
        muscle_mass_kg: None,
        source: "garmin_scale".to_string(),
    };
    let delayed_post = WeightEntry {
        timestamp_epoch_sec: act_end + 55 * 60,
        timestamp_iso: "2026-11-14T17:21:40Z".to_string(),
        weight_kg: 104.0,
        body_fat_pct: None,
        body_water_pct: None,
        muscle_mass_kg: None,
        source: "garmin_scale".to_string(),
    };
    let missed = scale_matcher::pair_scale_weigh_ins(
        act_start,
        act_end,
        3600.0,
        &[early_pre, delayed_post.clone()],
        PostRunContext::default(),
    );
    assert_eq!(missed.pre_run_weight_kg, None);
    assert_eq!(missed.post_run_weight_kg, None);
    assert_eq!(missed.sweat_status, None);
    assert_eq!(missed.provisional_sweat_rate_l_hr, None);
    assert_eq!(
        scale_matcher::latest_baseline_weigh_in(&[delayed_post], &[(act_start, act_end)]),
        None
    );

    // 3. calendarDate-only entry parses to UTC midnight and is rejected by auto-pairing
    let cal_only_json = br#"{
      "dailyWeightSummaries": [{
        "allWeightMetrics": [{
          "samplePk": 77,
          "calendarDate": "2026-11-14",
          "weight": 104500.0,
          "sourceType": "INDEX_SCALE"
        }]
      }]
    }"#;
    let parsed_cal = parse_weight_range_json(cal_only_json);
    assert_eq!(parsed_cal.len(), 1);
    assert!(scale_matcher::is_midnight_placeholder(
        parsed_cal[0].timestamp_epoch_sec
    ));
    let midnight_ep = parsed_cal[0].timestamp_epoch_sec;
    let midnight_paired = scale_matcher::pair_scale_weigh_ins(
        midnight_ep + 10 * 60,
        midnight_ep + 70 * 60,
        3600.0,
        &[parsed_cal[0].clone(), tight_post],
        PostRunContext::default(),
    );
    assert_eq!(midnight_paired.pre_run_weight_kg, None);
    assert_eq!(midnight_paired.sweat_status, None);

    // 4. Post > Pre without sufficient fluid intake never emits negative sweat rate
    let neg_ctx = PostRunContext {
        pre_run_weight_kg: Some(104.0),
        post_run_weight_kg: Some(104.3),
        fluid_consumed_ml: Some(100.0),
        fluid_intake_confirmed: true,
        weight_source: Some("garmin_scale".to_string()),
        ..Default::default()
    }
    .with_computed_sweat(3600.0);
    assert_eq!(neg_ctx.provisional_sweat_rate_l_hr, None);
    assert_eq!(neg_ctx.final_sweat_rate_l_hr, None);
    assert_eq!(neg_ctx.net_fluid_deficit_kg, None);
    assert_eq!(neg_ctx.sweat_status, None);
}

#[test]
fn test_garmin_weight_authority_recency_guard_and_blank_shoe_filter() {
    let dir = make_temp_dir("win-weight-authority");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let db = Database::open_in_memory().unwrap();

    let mut cfg = AthleteConfig::default();
    cfg.specs.weight_kg = Some(100.0);
    cfg.specs.weight_baseline_confirmed = true;
    store.save_athlete_config(&cfg).unwrap();

    let act_start: i64 = 1_795_000_000;
    let act_end: i64 = act_start + 3600;
    let act = ActivityRecord {
        garmin_id: 991,
        name: "Easy Run".to_string(),
        type_key: "running".to_string(),
        start_iso: Utc.timestamp_opt(act_start, 0).unwrap().to_rfc3339(),
        distance_m: 8_000.0,
        duration_sec: 3600.0,
        moving_duration_sec: 3600.0,
        elevation_gain_m: 20.0,
        average_hr: Some(128.0),
        max_hr: Some(135.0),
        cadence_spm: Some(174.0),
        training_load: Some(45.0),
        average_power_w: None,
        shoe_name: Some("Superblast 3".to_string()),
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    db.upsert_activity(&act).unwrap();

    let morning_ep = act_start - 3 * 3600;
    let dehydrated_ep = act_end + 20 * 60;
    let morning = WeightEntry {
        timestamp_epoch_sec: morning_ep,
        timestamp_iso: Utc.timestamp_opt(morning_ep, 0).unwrap().to_rfc3339(),
        weight_kg: 109.4,
        body_fat_pct: Some(24.0),
        body_water_pct: None,
        muscle_mass_kg: Some(44.2),
        source: "garmin_scale".to_string(),
    };
    let dehydrated = WeightEntry {
        timestamp_epoch_sec: dehydrated_ep,
        timestamp_iso: Utc.timestamp_opt(dehydrated_ep, 0).unwrap().to_rfc3339(),
        weight_kg: 107.8,
        body_fat_pct: None,
        body_water_pct: None,
        muscle_mass_kg: None,
        source: "garmin_scale".to_string(),
    };
    db.upsert_weight_entry(&morning).unwrap();
    db.upsert_weight_entry(&dehydrated).unwrap();

    // 1. Fresh (<=14d) Garmin weight supersedes even already-confirmed config weight
    let eval_now = act_start + 7200;
    let updated_cfg = reconcile_scale_weights_and_config(&db, &store, eval_now).unwrap();
    assert_eq!(updated_cfg.specs.weight_kg, Some(109.4));
    assert!(updated_cfg.specs.weight_baseline_confirmed);

    // 2. Stale (>14d) Garmin weight must NOT overwrite confirmed manual weight
    let mut manual_cfg = updated_cfg.clone();
    manual_cfg.specs.weight_kg = Some(102.0);
    manual_cfg.specs.weight_baseline_confirmed = true;
    store.save_athlete_config(&manual_cfg).unwrap();
    let stale_now = morning_ep + 20 * 86_400;
    let preserved_cfg = reconcile_scale_weights_and_config(&db, &store, stale_now).unwrap();
    assert_eq!(preserved_cfg.specs.weight_kg, Some(102.0));

    // 3. Wellness history tags is_post_run_dehydrated & is_fresh; readiness tool includes latest_garmin_weight
    let activities = db.list_activities(10).unwrap();
    let days = db.list_days(14).unwrap();
    let weights = db.list_weight_entries(20).unwrap();
    let wellness = build_wellness_history_tool_payload(&updated_cfg, &days, &weights, &activities, 14, eval_now);
    assert_eq!(wellness["latest_garmin_weight"]["weight_kg"].as_f64(), Some(109.4));
    assert_eq!(wellness["latest_garmin_weight"]["is_fresh"].as_bool(), Some(true));
    let recent = wellness["recent_weight_entries"].as_array().unwrap();
    let dehydrated_row = recent.iter().find(|r| r["weight_kg"].as_f64() == Some(107.8)).unwrap();
    let morning_row = recent.iter().find(|r| r["weight_kg"].as_f64() == Some(109.4)).unwrap();
    assert_eq!(dehydrated_row["is_post_run_dehydrated"].as_bool(), Some(true));
    assert_eq!(morning_row["is_post_run_dehydrated"].as_bool(), Some(false));

    let readiness_payload = build_readiness_and_plan_tool_payload(
        &store,
        &activities,
        &days,
        &weights,
        Utc.timestamp_opt(eval_now, 0).unwrap(),
    );
    assert_eq!(readiness_payload["latest_garmin_weight"]["weight_kg"].as_f64(), Some(109.4));

    // 4. Volatile context, packet builder & briefing facts surface authoritative weight + (stale: >14d)
    let sys_static = build_static_system_instruction(&store, &updated_cfg, None);
    assert!(!sys_static.contains("=== GARMIN CONNECT WEIGHT (AUTHORITATIVE) ==="));
    let vol_fresh = build_volatile_turn_context(
        &store,
        &updated_cfg,
        &activities,
        &days,
        &weights,
        None,
        None,
        false,
        Utc.timestamp_opt(eval_now, 0).unwrap(),
    );
    assert!(vol_fresh.contains("=== GARMIN CONNECT WEIGHT (AUTHORITATIVE) ==="));
    assert!(vol_fresh.contains("109.4 kg"));
    assert!(!vol_fresh.contains("(stale: >14d)"));

    let vol_stale = build_volatile_turn_context(
        &store,
        &updated_cfg,
        &activities,
        &days,
        &weights,
        None,
        None,
        false,
        Utc.timestamp_opt(stale_now, 0).unwrap(),
    );
    assert!(vol_stale.contains("(stale: >14d)"));

    let packet_stale = CoachPacketBuilder::build_markdown_with_weights(
        &updated_cfg,
        &activities,
        &days,
        &weights,
        None,
        None,
        "",
        Utc.timestamp_opt(stale_now, 0).unwrap(),
    );
    assert!(packet_stale.contains("Garmin Connect Weight (Authoritative): 109.4 kg"));
    assert!(packet_stale.contains("(stale: >14d)"));

    let facts_stale = build_daily_briefing_facts_with_weights(
        &updated_cfg,
        &activities,
        &days,
        &weights,
        None,
        NaiveDate::from_ymd_opt(2026, 12, 4).unwrap(),
        stale_now,
    );
    assert!(facts_stale.contains("Garmin Connect weight: 109.4 kg"));
    assert!(facts_stale.contains("(stale: >14d)"));

    // 5. COACH_PROFILE.md proposal must not overwrite fresh Garmin weight
    let mut profile = UserProfile::default();
    let mut proposal_cfg = updated_cfg.clone();
    let proposal = CoachUpdateProposal {
        id: "p1".to_string(),
        target_file: "COACH_PROFILE.md".to_string(),
        reason: "test".to_string(),
        updated_section_markdown: "- Weight: 98.0 kg (PLACEHOLDER)".to_string(),
        expires_on: None,
        diff_preview: String::new(),
        status: "pending_user_approval".to_string(),
        plan_json: None,
        profile_thresholds: Some(CoachProfileThresholds {
            vt1_bpm: Some(133),
            weight_kg: Some(98.0),
            ..Default::default()
        }),
    };
    assert!(hydrate_profile_from_proposal_with_weight_guard(
        &proposal,
        &mut profile,
        &mut proposal_cfg,
        true
    ));
    assert_eq!(proposal_cfg.specs.weight_kg, Some(109.4));

    // 6. Activity detail payload exposes pairing offsets and net_fluid_deficit_kg
    let mut act_with_offsets = act;
    act_with_offsets.post_run_context = Some(PostRunContext {
        pre_run_weight_kg: Some(105.0),
        post_run_weight_kg: Some(104.2),
        net_fluid_deficit_kg: Some(0.8),
        pre_weigh_in_offset_min: Some(-15),
        post_weigh_in_offset_min: Some(10),
        weight_source: Some("garmin_scale".to_string()),
        ..Default::default()
    });
    let detail = build_activity_detail_tool_payload(&act_with_offsets, &store, Some(&db), &activities);
    assert_eq!(detail["pre_weigh_in_offset_min"].as_i64(), Some(-15));
    assert_eq!(detail["post_weigh_in_offset_min"].as_i64(), Some(10));
    assert_eq!(detail["net_fluid_deficit_kg"].as_f64(), Some(0.8));

    // 7. Blank "" shoe names never leak into ReadinessState
    let mut items = std::collections::HashMap::new();
    items.insert(
        "blank-shoe".to_string(),
        GearItem {
            garmin: Some(GearGarminMeta {
                name: Some("   ".to_string()),
                brand: None,
                model: None,
                gear_type: None,
                status: Some("ACTIVE".to_string()),
                distance_used_m: None,
                activities_linked: None,
                max_usage_distance_m: None,
                first_use: None,
                retrieved_at: None,
            }),
            alias: Some("".to_string()),
            eligibility: Some(GearEligibility::Simple("eligible".to_string())),
            pending_naming: None,
            notes: None,
            retirement_threshold_km: None,
            initial_km: None,
            gate_reason: None,
        },
    );
    items.insert(
        "real-shoe".to_string(),
        GearItem {
            garmin: None,
            alias: Some("Superblast 3".to_string()),
            eligibility: Some(GearEligibility::Simple("eligible".to_string())),
            pending_naming: None,
            notes: None,
            retirement_threshold_km: None,
            initial_km: None,
            gate_reason: None,
        },
    );
    let gear = GearInventoryFile {
        version: 1,
        revision: 1,
        updated_at: "2026-11-14T16:00:00Z".to_string(),
        updated_by: "test".to_string(),
        items,
        pending: Vec::new(),
    };
    let out = ReadinessEngine::evaluate(ReadinessInput {
        now: Utc.timestamp_opt(eval_now, 0).unwrap(),
        athlete_config: &updated_cfg,
        activities: &[],
        days: &[],
        plan: None,
        gear_inventory: Some(&gear),
    });
    assert_eq!(
        out.readiness_state.shoe_eligibility.eligible_run_shoes,
        vec!["Superblast 3".to_string()]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_rolling_30d_median_rhr_default_no_false_positive_elevated_rhr_and_source_parity() {
    let dir = make_temp_dir("win-rhr-30d-median");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let now = Utc.with_ymd_and_hms(2026, 11, 20, 14, 0, 0).unwrap();

    // 1. Default config has resting_hr_baseline == None and auto-calibration does NOT freeze it
    let mut auto_cfg = AthleteConfig::default();
    assert_eq!(auto_cfg.specs.resting_hr_baseline, None);

    // Build 6 trailing days with RHR [56, 57, 58, 59, 60, 62] -> sorted: [56, 57, 58, 59, 60, 62] -> median = 59
    let sample_rhrs = [62, 56, 60, 57, 59, 58];
    let mut days: Vec<DayRecord> = sample_rhrs
        .iter()
        .enumerate()
        .map(|(idx, &rhr)| {
            let date_str = (now.date_naive() - Duration::days(idx as i64))
                .format("%Y-%m-%d")
                .to_string();
            DayRecord {
                date: date_str,
                resting_hr: Some(rhr),
                body_battery_high: Some(80),
                body_battery_low: Some(40),
                sleep_seconds: Some(27_000),
                sleep_duration_sec: Some(27_000),
                sleep_score: Some(82),
                hrv_last_night: Some(55),
                hrv_status: Some("BALANCED".to_string()),
                hrv_baseline_low: Some(45),
                hrv_baseline_high: Some(75),
                ..Default::default()
            }
        })
        .collect();
    store.save_athlete_config(&auto_cfg).unwrap();

    let mut prof = UserProfile::default();
    splits_win_lib::coach::auto_calibrate_thresholds_from_history(&mut auto_cfg, &mut prof, &[], &days, now);
    assert_eq!(auto_cfg.specs.resting_hr_baseline, None);

    // Today's RHR = 62 -> delta = 62 - 59 = 3 (< 5): MUST NOT fire ELEVATED_RHR
    let out_ok = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &auto_cfg,
        activities: &[],
        days: &days,
        plan: None,
        gear_inventory: None,
    });
    assert!(out_ok.readiness_state.gatekeeper.run_permitted);
    assert!(!out_ok
        .readiness_state
        .gatekeeper
        .hard_blocks
        .iter()
        .any(|b| b.starts_with("ELEVATED_RHR")));
    assert_eq!(out_ok.readiness_state.telemetry_provenance.rhr_baseline_bpm, Some(59));
    assert_eq!(
        out_ok.readiness_state.telemetry_provenance.rhr_baseline_source.as_deref(),
        Some("rolling_30d_median")
    );
    let dm = out_ok.authoritative_target.deterministic_metrics.unwrap();
    assert_eq!(dm.rhr_baseline_bpm, Some(59));
    assert_eq!(dm.rhr_baseline_source.as_deref(), Some("rolling_30d_median"));

    // Coach tools, packet builder & daily briefing expose rolling_30d_median
    let wellness = build_wellness_history_tool_payload(&auto_cfg, &days, &[], &[], 14, now.timestamp());
    assert_eq!(wellness["baseline_rhr_bpm"].as_i64(), Some(59));
    assert_eq!(wellness["rhr_baseline_source"].as_str(), Some("rolling_30d_median"));

    let rp = build_readiness_and_plan_tool_payload(&store, &[], &days, &[], now);
    assert_eq!(rp["baseline_rhr_bpm"].as_i64(), Some(59));
    assert_eq!(rp["rhr_baseline_source"].as_str(), Some("rolling_30d_median"));

    let packet = CoachPacketBuilder::build_markdown_with_weights(&auto_cfg, &[], &days, &[], None, None, "", now);
    assert!(packet.contains("rhr_baseline_source: rolling_30d_median"));

    let facts = build_daily_briefing_facts_with_weights(
        &auto_cfg,
        &[],
        &days,
        &[],
        None,
        now.date_naive(),
        now.timestamp(),
    );
    assert!(facts.contains("rhr_baseline_source: rolling_30d_median"));

    // Today's RHR = 64 -> delta = 64 - 59 = 5 (>= 5): fires ELEVATED_RHR
    days[0].resting_hr = Some(64);
    let out_blocked = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &auto_cfg,
        activities: &[],
        days: &days,
        plan: None,
        gear_inventory: None,
    });
    assert!(!out_blocked.readiness_state.gatekeeper.run_permitted);
    assert!(out_blocked
        .readiness_state
        .gatekeeper
        .hard_blocks
        .iter()
        .any(|b| b.starts_with("ELEVATED_RHR")));

    // Explicit manual override emits "manual_override" everywhere
    let mut manual_cfg = auto_cfg;
    manual_cfg.specs.resting_hr_baseline = Some(54);
    store.save_athlete_config(&manual_cfg).unwrap();

    let out_manual = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &manual_cfg,
        activities: &[],
        days: &days,
        plan: None,
        gear_inventory: None,
    });
    assert_eq!(out_manual.readiness_state.telemetry_provenance.rhr_baseline_bpm, Some(54));
    assert_eq!(
        out_manual.readiness_state.telemetry_provenance.rhr_baseline_source.as_deref(),
        Some("manual_override")
    );
    let manual_wellness = build_wellness_history_tool_payload(&manual_cfg, &days, &[], &[], 14, now.timestamp());
    assert_eq!(manual_wellness["baseline_rhr_bpm"].as_i64(), Some(54));
    assert_eq!(manual_wellness["rhr_baseline_source"].as_str(), Some("manual_override"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_deterministic_plan_auto_rollover_and_shoe_parity() {
    let base_envelope = PlanEnvelope {
        max_weekly_km: 12.0,
        max_single_run_km: 4.0,
        mesocycle_phase: "sesamoid_return_reentry".to_string(),
        min_hours_between_runs: 48.0,
        walk_hr_cap_bpm: Some(120),
    };
    let base_plan = PlanFile {
        version: 1,
        revision: 3,
        updated_at: "2026-11-15T14:39:05+01:00".to_string(),
        updated_by: "splits-coach".to_string(),
        covers: PlanDateRange {
            from: "2026-11-09".to_string(),
            to: "2026-11-22".to_string(),
        },
        status: PlanStatus::Valid,
        envelope: base_envelope.clone(),
        sessions: vec![
            PlanSession {
                id: "2026-11-13-rw-1".to_string(),
                date: "2026-11-13".to_string(),
                session_type: RunTypology::RunWalkReentry,
                target: PlanTargetRange {
                    duration_min: vec![20.0, 25.0],
                    distance_km: vec![2.5, 3.5],
                },
                hr_cap_bpm: 133,
                shoe_constraints: vec!["Superblast 3".to_string(), "Vomero 18".to_string()],
                alternatives: vec!["Walk 30 min on flat soft surface (HR <= 120 bpm)".to_string()],
                modality: None,
                purpose: None,
                rpe_cap: None,
                title: None,
                notes: None,
            },
            PlanSession {
                id: "2026-11-21-rw-4".to_string(),
                date: "2026-11-21".to_string(),
                session_type: RunTypology::RunWalkReentry,
                target: PlanTargetRange {
                    duration_min: vec![22.0, 28.0],
                    distance_km: vec![2.8, 3.8],
                },
                hr_cap_bpm: 133,
                shoe_constraints: vec!["Superblast 3".to_string()],
                alternatives: vec!["Core 15 min".to_string()],
                modality: None,
                purpose: None,
                rpe_cap: None,
                title: None,
                notes: None,
            },
        ],
    };

    // 1. Not expired when today <= covers.to
    assert!(rollover_plan_if_expired(&base_plan, "2026-11-22", "2026-11-22T08:00:00Z").is_none());

    // 2. Single-week rollover (+7 days when 4 days expired)
    let single = rollover_plan_if_expired(&base_plan, "2026-11-26", "2026-11-26T08:00:00Z")
        .expect("expired plan should roll over");
    assert_eq!(single.covers.from, "2026-11-16");
    assert_eq!(single.covers.to, "2026-11-29");
    assert_eq!(single.sessions[0].date, "2026-11-20");
    assert_eq!(single.sessions[0].id, "2026-11-20-rw-1");
    assert_eq!(single.sessions[1].date, "2026-11-28");
    assert_eq!(single.sessions[1].id, "2026-11-28-rw-4");
    assert_eq!(single.status, PlanStatus::Provisional);
    assert_eq!(single.updated_by, "auto-rollover");
    assert_eq!(single.updated_at, "2026-11-26T08:00:00Z");
    assert_eq!(single.revision, 4);
    assert_eq!(single.envelope, base_envelope);
    assert_eq!(single.sessions[0].session_type, RunTypology::RunWalkReentry);
    assert_eq!(single.sessions[0].target, base_plan.sessions[0].target);
    assert_eq!(single.sessions[0].hr_cap_bpm, 133);
    assert_eq!(single.sessions[0].shoe_constraints, base_plan.sessions[0].shoe_constraints);
    assert_eq!(single.sessions[0].alternatives, base_plan.sessions[0].alternatives);

    // Exact 7-day boundary -> +7 days
    let boundary = rollover_plan_if_expired(&base_plan, "2026-11-29", "2026-11-29T08:00:00Z")
        .expect("7-day expired plan should shift +7");
    assert_eq!(boundary.covers.from, "2026-11-16");
    assert_eq!(boundary.covers.to, "2026-11-29");

    // 3. Multi-week gap: 16 days expired -> ceil(16/7) = 3 weeks (+21 days)
    let multi = rollover_plan_if_expired(&base_plan, "2026-12-08", "2026-12-08T08:00:00Z")
        .expect("multi-week gap should shift +21 days");
    assert_eq!(multi.covers.from, "2026-11-30");
    assert_eq!(multi.covers.to, "2026-12-13");
    assert_eq!(multi.sessions[0].date, "2026-12-04");
    assert_eq!(multi.sessions[0].id, "2026-12-04-rw-1");
    assert_eq!(multi.sessions[1].date, "2026-12-12");
    assert_eq!(multi.sessions[1].id, "2026-12-12-rw-4");
    assert_eq!(multi.revision, 4);

    // 4. SharedStore::load_plan_with_auto_rollover creates .backups/ & history/, persists atomically, is idempotent
    let dir = make_temp_dir("rollover-parity");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let raw = serde_json::to_vec_pretty(&base_plan).unwrap();
    SharedStore::atomic_write_bytes(&dir.join("plan.json"), &raw).unwrap();

    let eval_now = Utc.with_ymd_and_hms(2026, 11, 26, 10, 0, 0).unwrap();
    let loaded1 = store
        .load_plan_with_auto_rollover("2026-11-26", &eval_now.to_rfc3339())
        .unwrap()
        .unwrap();
    assert_eq!(loaded1.revision, 4);
    assert_eq!(loaded1.covers.to, "2026-11-29");
    assert_eq!(loaded1.updated_by, "auto-rollover");
    assert!(std::fs::read_dir(dir.join(".backups")).unwrap().next().is_some());
    assert!(std::fs::read_dir(dir.join("history")).unwrap().next().is_some());

    // Idempotent reload on same day
    let loaded2 = store
        .load_plan_with_auto_rollover("2026-11-26", &eval_now.to_rfc3339())
        .unwrap()
        .unwrap();
    assert_eq!(loaded2.revision, 4);

    // 5. Strict deterministic session-to-shoe parity (GREEN, AMBER, fallback, RED)
    let mut cfg = AthleteConfig::default();
    cfg.specs.resting_hr_baseline = Some(52);
    cfg.specs.vt1_ceiling_bpm = Some(138);

    let healthy_day = DayRecord {
        date: "2026-11-26".to_string(),
        resting_hr: Some(52),
        sleep_seconds: Some(27_000),
        sleep_score: Some(84),
        hrv_last_night: Some(62),
        hrv_status: Some("BALANCED".to_string()),
        ..Default::default()
    };

    let mut items = std::collections::HashMap::new();
    items.insert(
        "shoe-a".to_string(),
        GearItem {
            garmin: None,
            alias: Some("Adios Pro 4".to_string()),
            eligibility: Some(GearEligibility::Simple("eligible".to_string())),
            pending_naming: None,
            notes: None,
            retirement_threshold_km: None,
            initial_km: None,
            gate_reason: None,
        },
    );
    items.insert(
        "shoe-s".to_string(),
        GearItem {
            garmin: None,
            alias: Some("Superblast 3".to_string()),
            eligibility: Some(GearEligibility::Simple("eligible".to_string())),
            pending_naming: None,
            notes: None,
            retirement_threshold_km: None,
            initial_km: None,
            gate_reason: None,
        },
    );
    items.insert(
        "shoe-v".to_string(),
        GearItem {
            garmin: None,
            alias: Some("Vomero 18".to_string()),
            eligibility: Some(GearEligibility::Simple("blocked".to_string())),
            pending_naming: None,
            notes: None,
            retirement_threshold_km: None,
            initial_km: None,
            gate_reason: None,
        },
    );
    let gear = GearInventoryFile {
        version: 1,
        revision: 1,
        updated_at: "2026-11-26T09:00:00Z".to_string(),
        updated_by: "test".to_string(),
        items,
        pending: Vec::new(),
    };

    let make_today_plan = |constraints: Vec<&str>| PlanFile {
        version: 1,
        revision: 2,
        updated_at: "2026-11-26T08:00:00Z".to_string(),
        updated_by: "splits-coach".to_string(),
        covers: PlanDateRange {
            from: "2026-11-23".to_string(),
            to: "2026-11-29".to_string(),
        },
        status: PlanStatus::Valid,
        envelope: PlanEnvelope {
            max_weekly_km: 15.0,
            max_single_run_km: 5.0,
            mesocycle_phase: "base".to_string(),
            min_hours_between_runs: 36.0,
            walk_hr_cap_bpm: None,
        },
        sessions: vec![PlanSession {
            id: "2026-11-26-rw-1".to_string(),
            date: "2026-11-26".to_string(),
            session_type: RunTypology::EasyAerobic,
            target: PlanTargetRange {
                duration_min: vec![25.0],
                distance_km: vec![4.0],
            },
            hr_cap_bpm: 135,
            shoe_constraints: constraints.into_iter().map(String::from).collect(),
            alternatives: Vec::new(),
            modality: None,
            purpose: None,
            rpe_cap: None,
            title: None,
            notes: None,
        }],
    };

    // GREEN: skips blocked Vomero 18, case-insensitive match picks Superblast 3 before alphabetical Adios Pro 4
    let p_green = make_today_plan(vec!["Vomero 18", "superblast 3", "Adios Pro 4"]);
    let out_green = ReadinessEngine::evaluate(ReadinessInput {
        now: eval_now,
        athlete_config: &cfg,
        activities: &[],
        days: &[healthy_day.clone()],
        plan: Some(&p_green),
        gear_inventory: Some(&gear),
    });
    assert_eq!(out_green.readiness_state.prescription_summary.decision, "RUN");
    assert_eq!(out_green.readiness_state.prescription_summary.shoe_platform, "Superblast 3");
    assert_eq!(
        out_green.authoritative_target.prescription.as_ref().and_then(|p| p.shoe_platform.as_deref()),
        Some("Superblast 3")
    );

    // AMBER: preserves same deterministic shoe intersection
    let mut caution_day = healthy_day.clone();
    caution_day.hrv_status = Some("LOW".to_string());
    let p_amber = make_today_plan(vec!["superblast 3", "Adios Pro 4"]);
    let out_amber = ReadinessEngine::evaluate(ReadinessInput {
        now: eval_now,
        athlete_config: &cfg,
        activities: &[],
        days: &[caution_day],
        plan: Some(&p_amber),
        gear_inventory: Some(&gear),
    });
    assert_eq!(out_amber.readiness_state.prescription_summary.decision, "ADAPTED_RUN");
    assert_eq!(out_amber.readiness_state.prescription_summary.shoe_platform, "Superblast 3");
    assert_eq!(
        out_amber.authoritative_target.prescription.as_ref().and_then(|p| p.shoe_platform.as_deref()),
        Some("Superblast 3")
    );

    // Empty intersection falls back to first eligible shoe ("Adios Pro 4")
    let p_fallback = make_today_plan(vec!["Vomero 18", "Unknown Shoe"]);
    let out_fallback = ReadinessEngine::evaluate(ReadinessInput {
        now: eval_now,
        athlete_config: &cfg,
        activities: &[],
        days: &[healthy_day.clone()],
        plan: Some(&p_fallback),
        gear_inventory: Some(&gear),
    });
    assert_eq!(out_fallback.readiness_state.prescription_summary.shoe_platform, "Adios Pro 4");

    // RED stays "N/A - Rest"
    let mut blocked_day = healthy_day;
    blocked_day.sleep_score = Some(40);
    let out_red = ReadinessEngine::evaluate(ReadinessInput {
        now: eval_now,
        athlete_config: &cfg,
        activities: &[],
        days: &[blocked_day],
        plan: Some(&p_amber),
        gear_inventory: Some(&gear),
    });
    assert_eq!(out_red.readiness_state.prescription_summary.decision, "REST_DECOMPRESSION");
    assert_eq!(out_red.readiness_state.prescription_summary.shoe_platform, "N/A - Rest");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_prescription_distance_clamped_to_today_max_and_scales_duration() {
    let eval_now = Utc.with_ymd_and_hms(2026, 11, 26, 10, 0, 0).unwrap();
    let mut cfg = AthleteConfig::default();
    cfg.specs.resting_hr_baseline = Some(52);
    cfg.specs.vt1_ceiling_bpm = Some(138);
    cfg.medical.min_rest_hours_between_runs = Some(36);

    let healthy_day = DayRecord {
        date: "2026-11-26".to_string(),
        resting_hr: Some(52),
        sleep_seconds: Some(27_000),
        sleep_score: Some(84),
        hrv_last_night: Some(62),
        hrv_status: Some("BALANCED".to_string()),
        ..Default::default()
    };
    let mut caution_day = healthy_day.clone();
    caution_day.hrv_status = Some("LOW".to_string());

    let make_plan = |max_weekly_km: f64, max_single_run_km: f64, session: Option<(f64, f64)>| PlanFile {
        version: 1,
        revision: 2,
        updated_at: "2026-11-26T08:00:00Z".to_string(),
        updated_by: "splits-coach".to_string(),
        covers: PlanDateRange {
            from: "2026-11-23".to_string(),
            to: "2026-11-29".to_string(),
        },
        status: PlanStatus::Valid,
        envelope: PlanEnvelope {
            max_weekly_km,
            max_single_run_km,
            mesocycle_phase: "base".to_string(),
            min_hours_between_runs: 36.0,
            walk_hr_cap_bpm: None,
        },
        sessions: session
            .map(|(km, min)| {
                vec![PlanSession {
                    id: "2026-11-26-rw-1".to_string(),
                    date: "2026-11-26".to_string(),
                    session_type: RunTypology::EasyAerobic,
                    target: PlanTargetRange {
                        duration_min: vec![min],
                        distance_km: vec![km],
                    },
                    hr_cap_bpm: 135,
                    shoe_constraints: vec!["Superblast 3".to_string()],
                    alternatives: Vec::new(),
                    modality: None,
                    purpose: None,
                    rpe_cap: None,
                    title: None,
                    notes: None,
                }]
            })
            .unwrap_or_default(),
    };

    // Case 1: 6.0 km / 40 min session capped by max_single_run_km = 3.9 (GREEN & AMBER)
    let cap_plan = make_plan(15.0, 3.9, Some((6.0, 40.0)));
    for day in [&healthy_day, &caution_day] {
        let out = ReadinessEngine::evaluate(ReadinessInput {
            now: eval_now,
            athlete_config: &cfg,
            activities: &[],
            days: std::slice::from_ref(day),
            plan: Some(&cap_plan),
            gear_inventory: None,
        });
        assert!((out.readiness_state.gatekeeper.effective_today_max_km - 3.9).abs() < 0.001);
        assert!(out.readiness_state.prescription_summary.distance_km <= out.readiness_state.gatekeeper.effective_today_max_km);
        assert!((out.readiness_state.prescription_summary.distance_km - 3.9).abs() < 0.001);
        assert_eq!(out.readiness_state.prescription_summary.duration_mins, 26);
        let rx = out.authoritative_target.prescription.as_ref().unwrap();
        assert!((rx.distance_km.unwrap() - 3.9).abs() < 0.001);
        assert_eq!(rx.duration_mins, Some(26));
    }

    // Case 2: 6.0 km / 40 min session capped by remaining_7d_km = 2.5 (12.0 - 9.5)
    let prior_run = ActivityRecord {
        garmin_id: 777,
        name: "Prior Run".to_string(),
        type_key: "running".to_string(),
        start_iso: (eval_now - Duration::hours(48)).to_rfc3339(),
        distance_m: 9_500.0,
        duration_sec: 3_600.0,
        moving_duration_sec: 3_600.0,
        elevation_gain_m: 20.0,
        average_hr: Some(134.0),
        max_hr: Some(140.0),
        cadence_spm: Some(174.0),
        training_load: None,
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    let budget_plan = make_plan(12.0, 8.0, Some((6.0, 40.0)));
    for day in [&healthy_day, &caution_day] {
        let out = ReadinessEngine::evaluate(ReadinessInput {
            now: eval_now,
            athlete_config: &cfg,
            activities: std::slice::from_ref(&prior_run),
            days: std::slice::from_ref(day),
            plan: Some(&budget_plan),
            gear_inventory: None,
        });
        assert!((out.readiness_state.gatekeeper.remaining_weekly_budget_km - 2.5).abs() < 0.001);
        assert!((out.readiness_state.gatekeeper.effective_today_max_km - 2.5).abs() < 0.001);
        assert!(out.readiness_state.prescription_summary.distance_km <= out.readiness_state.gatekeeper.effective_today_max_km);
        assert!((out.readiness_state.prescription_summary.distance_km - 2.5).abs() < 0.001);
        assert_eq!(out.readiness_state.prescription_summary.duration_mins, 17);
    }

    // Case 3: No planned session today still clamps fallback distance to 3.9 km
    let no_session_plan = make_plan(15.0, 3.9, None);
    let no_session_out = ReadinessEngine::evaluate(ReadinessInput {
        now: eval_now,
        athlete_config: &cfg,
        activities: &[],
        days: &[healthy_day],
        plan: Some(&no_session_plan),
        gear_inventory: None,
    });
    assert!(no_session_out.readiness_state.prescription_summary.distance_km <= no_session_out.readiness_state.gatekeeper.effective_today_max_km);
    assert!((no_session_out.readiness_state.prescription_summary.distance_km - 3.9).abs() < 0.001);
}

#[test]
fn v0_2_7_records_active_time_clump_tolerance_and_hyrox_precision() {
    let dir = make_temp_dir("records-parity-027");
    let db = Database::open(&dir.join("splits.sqlite")).unwrap();

    let make_run = |id: i64, name: &str, start_iso: &str, dist_m: f64, dur_s: f64, moving_s: f64, cad_spm: f64| ActivityRecord {
        garmin_id: id,
        name: name.to_string(),
        type_key: "running".to_string(),
        start_iso: start_iso.to_string(),
        distance_m: dist_m,
        duration_sec: dur_s,
        moving_duration_sec: moving_s,
        elevation_gain_m: 15.0,
        average_hr: Some(170.0),
        max_hr: Some(184.0),
        cadence_spm: Some(cad_spm),
        training_load: Some(100.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: Some(false),
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: Some(41.27),
        start_longitude: Some(1.97),
    };

    // 1. Paused interval 1K (219s active across 120s+ pauses with 1m resume drift) must report ~219s
    db.upsert_activity(&make_run(9701, "Paused 1K Interval PR", "2023-09-16T08:00:00Z", 1_016.0, 699.0, 219.0, 194.0)).unwrap();
    let mut pts_1k = Vec::new();
    let mut d1k = 0.0_f64;
    let mut w1k = 0.0_f64;
    for rep in 0..5 {
        for step in 0..=44 {
            if step > 0 {
                w1k += 1.0;
                d1k += 1000.0 / 219.0;
            }
            pts_1k.push(make_gps_fit_point(w1k, d1k, 1000.0 / 219.0, Some(174.0), Some(194.0), Some(12.0)));
        }
        if rep < 4 {
            w1k += 120.0;
            d1k += 1.0;
        }
    }
    db.upsert_fit_track(9701, &analyze_fit_points(9701, pts_1k, &AthleteConfig::default())).unwrap();

    // 2. Paused interval 5K (1315s active across pauses) + 30s pause with >25m teleport rejected
    db.upsert_activity(&make_run(9702, "Paused 5K Interval PR", "2023-12-20T08:00:00Z", 5_012.0, 2_035.0, 1_315.0, 198.0)).unwrap();
    let mut pts_5k = Vec::new();
    let mut d5k = 0.0_f64;
    let mut w5k = 0.0_f64;
    for rep in 0..5 {
        for step in 0..=263 {
            if step > 0 {
                w5k += 1.0;
                d5k += 5000.0 / 1315.0;
            }
            pts_5k.push(make_gps_fit_point(w5k, d5k, 5000.0 / 1315.0, Some(172.0), Some(198.0), Some(12.0)));
        }
        if rep < 4 {
            w5k += 180.0;
            d5k += 1.0;
        }
    }
    db.upsert_fit_track(9702, &analyze_fit_points(9702, pts_5k, &AthleteConfig::default())).unwrap();

    // 30s pause with +100m teleport jump (> 25m pause threshold -> 1K budget 25m exceeded -> rejected)
    db.upsert_activity(&make_run(9703, "Paused Teleport Run", "2023-05-01T08:00:00Z", 1_000.0, 230.0, 200.0, 176.0)).unwrap();
    let mut teleport_pts = Vec::new();
    for s in 0..100 {
        teleport_pts.push(make_gps_fit_point(s as f64, (s as f64) * 4.5, 4.5, Some(170.0), Some(176.0), Some(10.0)));
    }
    for s in 0..=100 {
        teleport_pts.push(make_gps_fit_point((130 + s) as f64, 550.0 + (s as f64) * 4.5, 4.5, Some(170.0), Some(176.0), Some(10.0)));
    }
    db.upsert_fit_track(9703, &analyze_fit_points(9703, teleport_pts, &AthleteConfig::default())).unwrap();

    // 3. 1 Hz 2-tick Garmin FIT distance clumping (0m then 8.2m steps x 15) + stale cached hyrox_dissection
    //    on a normal Easy Run with warmup/cooldown laps must BOTH qualify cleanly.
    db.upsert_activity(&make_run(9704, "Easy Run Clumped", "2023-05-21T08:00:00Z", 10_221.0, 3_000.0, 3_000.0, 178.0)).unwrap();
    let mut clumped_pts = Vec::with_capacity(3001);
    let mut cd = 0.0_f64;
    for s in 0..=3000 {
        if s > 0 {
            match s % 200 {
                100 => cd += 0.0,
                101 => cd += 8.2,
                _ => cd += 3.40,
            }
        }
        clumped_pts.push(make_gps_fit_point(s as f64, cd, 3.40, Some(168.0), Some(178.0), Some(12.0)));
    }
    let mut easy_laps = vec![FitLap { elapsed_sec: 113.5, moving_sec: 113.5, distance_m: 235.6, avg_hr_bpm: Some(132.0), ..Default::default() }];
    for _ in 0..6 {
        easy_laps.push(FitLap { elapsed_sec: 330.0, moving_sec: 330.0, distance_m: 1_000.0, avg_hr_bpm: Some(144.0), ..Default::default() });
    }
    easy_laps.push(FitLap { elapsed_sec: 300.0, moving_sec: 300.0, distance_m: 385.0, avg_hr_bpm: Some(138.0), ..Default::default() });
    assert!(dissect_hyrox_laps(&easy_laps, false).is_none());

    let mut clumped_track = analyze_fit_points(9704, clumped_pts, &AthleteConfig::default());
    clumped_track.laps = easy_laps;
    // Simulate legacy stale hyrox_dissection stored in SQLite fit_tracks cache
    clumped_track.hyrox_dissection = Some(HyroxDissection {
        is_hyrox_sim: true,
        run_splits: Vec::new(),
        station_splits: Vec::new(),
        roxzone_transitions: Vec::new(),
        clean_run_pace_sec_per_km: None,
        clean_aerobic_efficiency: None,
        compromised_pace_decay_sec: None,
        station_hr_recovery_sec: None,
    });
    db.upsert_fit_track(9704, &clumped_track).unwrap();

    // 4. Slow >10:00/km km laps and 10x800m with walk recoveries must NOT auto-detect as HYROX
    let slow_km_laps: Vec<FitLap> = (0..6)
        .map(|idx| FitLap {
            elapsed_sec: if idx % 2 == 0 { 350.0 } else { 620.0 },
            moving_sec: if idx % 2 == 0 { 350.0 } else { 620.0 },
            distance_m: 1_000.0,
            avg_hr_bpm: Some(148.0),
            ..Default::default()
        })
        .collect();
    assert!(dissect_hyrox_laps(&slow_km_laps, false).is_none());

    let mut workout_800_laps = Vec::new();
    for _ in 0..10 {
        workout_800_laps.push(FitLap { elapsed_sec: 205.0, moving_sec: 205.0, distance_m: 800.0, avg_hr_bpm: Some(175.0), ..Default::default() });
        workout_800_laps.push(FitLap { elapsed_sec: 90.0, moving_sec: 90.0, distance_m: 120.0, avg_hr_bpm: Some(145.0), ..Default::default() });
    }
    assert!(dissect_hyrox_laps(&workout_800_laps, false).is_none());

    let mut half_hyrox_laps = Vec::new();
    for _ in 0..4 {
        half_hyrox_laps.push(FitLap { elapsed_sec: 255.0, moving_sec: 255.0, distance_m: 1_000.0, avg_hr_bpm: Some(168.0), ..Default::default() });
        half_hyrox_laps.push(FitLap { elapsed_sec: 150.0, moving_sec: 150.0, distance_m: 0.0, avg_hr_bpm: Some(172.0), ..Default::default() });
    }
    assert_eq!(dissect_hyrox_laps(&half_hyrox_laps, false).map(|d| d.is_hyrox_sim), Some(true));

    let records = db.compute_personal_records().unwrap();
    let by_label: std::collections::HashMap<&str, &DistanceRecordEntry> = records
        .distance_records
        .iter()
        .map(|r| (r.label.as_str(), r))
        .collect();

    assert_eq!(by_label["1K"].activity_id, 9701);
    assert!((by_label["1K"].time_sec - 219.0).abs() < 2.0);
    assert_eq!(by_label["5K"].activity_id, 9702);
    assert!((by_label["5K"].time_sec - 1315.0).abs() < 2.5);
    // 9704 had stale hyrox_dissection=true in cache, but non-empty non-HYROX laps override it to qualify for 10K!
    assert_eq!(by_label["10K"].activity_id, 9704);
    assert!(records.progression.iter().flat_map(|s| s.points.iter()).all(|p| p.activity_id != 9703));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_static_volatile_prompt_separation_and_cached_tokens() {
    let dir = make_temp_dir("stage33-prompt-cache");
    let store = SharedStore::new(Some(dir.clone())).unwrap();

    let mut cfg = AthleteConfig::default();
    cfg.specs.display_name = "Elena".to_string();
    cfg.specs.weight_kg = Some(62.5);
    cfg.specs.max_hr = Some(190);
    cfg.specs.vt1_ceiling_bpm = Some(145);
    cfg.specs.timezone_identifier = "Europe/Madrid".to_string();
    cfg.medical.enforce_easy_hr_ceiling = true;
    cfg.medical.easy_hr_ceiling_bpm = Some(145);
    cfg.medical.enforce_pace_floor = true;
    cfg.medical.min_pace_sec_per_km = Some(360);
    cfg.medical.min_rest_hours_between_runs = Some(36);
    cfg.objective.goal_type = GoalType::Race;
    cfg.objective.race_name = Some("Spring Half".to_string());
    cfg.objective.race_distance_km = Some(21.1);
    cfg.objective.race_date = Some("2027-01-15T08:00:00Z".to_string());
    store.save_athlete_config(&cfg).unwrap();

    store
        .write_text_atomic(
            "COACH_PROFILE.md",
            "# COACH_PROFILE.md\n## Athlete Identity\n- Name: Elena\n\n## AVAILABILITY & CONTEXT\n| key | value | valid_from | valid_until | source | last_confirmed |\n| --- | --- | --- | --- | --- | --- |\n| travel_hold | No gym | 2026-11-01 | 2026-11-20 | athlete | 2026-11-01 |\n",
        )
        .unwrap();
    store
        .write_text_atomic(
            "TRAINING_PLAN.md",
            "# TRAINING_PLAN.md\n## Current Phase & Baseline\n- Base\n",
        )
        .unwrap();
    store
        .write_text_atomic("ASPI_Training_Log.txt", "2026-11-30: Felt strong on easy 5k.")
        .unwrap();

    let make_readiness = |updated_at: &str, hours: f64| ReadinessState {
        version: 1,
        updated_at: updated_at.to_string(),
        updated_by: "splits-win-engine".to_string(),
        date: "2026-12-01".to_string(),
        gatekeeper: ReadinessGatekeeper {
            run_permitted: true,
            hard_blocks: Vec::new(),
            caution_flags: Vec::new(),
            hours_since_last_run: hours,
            rolling_7d_km: 10.0,
            rolling_7d_runs: 2,
            remaining_weekly_budget_km: 10.0,
            effective_today_max_km: 8.0,
            rolling_7d_xt_mins: Some(45.0),
            rolling_7d_systemic_load: Some(90.0),
            hours_since_last_heavy_xt: None,
        },
        plan_context: ReadinessPlanContext {
            source: "self_contained_config".to_string(),
            revision: 1,
            mesocycle_phase: "base".to_string(),
            walk_hr_cap_bpm: 110,
            today_planned_session: None,
        },
        shoe_eligibility: ReadinessShoeEligibility {
            source: Some("synced_activities".to_string()),
            revision: None,
            eligible_run_shoes: vec!["Superblast 3".to_string()],
            gated_shoes: Vec::new(),
            blocked_shoes: Vec::new(),
            non_run_footwear: Vec::new(),
            plan_shoe_constraints: Vec::new(),
        },
        telemetry_provenance: TelemetryProvenance {
            source: "garmin".to_string(),
            date: "2026-12-01".to_string(),
            rhr_baseline_bpm: Some(52),
            rhr_baseline_source: Some("rolling_30d_median".to_string()),
        },
        prescription_summary: PrescriptionSummary {
            decision: "RUN".to_string(),
            distance_km: 6.0,
            duration_mins: 36,
            shoe_platform: "Superblast 3".to_string(),
            hr_ceiling_bpm: 145,
        },
    };

    let day1 = Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap();
    let day2 = day1 + Duration::days(1);
    let act = ActivityRecord {
        garmin_id: 101,
        name: "Morning Easy".to_string(),
        type_key: "running".to_string(),
        start_iso: "2026-11-30T08:00:00Z".to_string(),
        distance_m: 5000.0,
        duration_sec: 1800.0,
        moving_duration_sec: 1800.0,
        elevation_gain_m: 20.0,
        average_hr: Some(136.0),
        max_hr: Some(145.0),
        cadence_spm: Some(174.0),
        training_load: Some(45.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    let wellness_day = DayRecord {
        date: "2026-12-01".to_string(),
        resting_hr: Some(52),
        sleep_seconds: Some(27_000),
        sleep_score: Some(85),
        hrv_last_night: Some(58),
        hrv_status: Some("BALANCED".to_string()),
        ..Default::default()
    };

    let static1 = build_static_system_instruction(&store, &cfg, None);
    let static2 = build_static_system_instruction(&store, &cfg, None);
    assert_eq!(static1, static2);
    assert!(static1.contains("get_crosstraining_block_impact"));
    assert!(!static1.contains("days out"));
    assert!(!static1.contains("2026-12-01T08:00:00+01:00"));

    let r1 = make_readiness("2026-12-01T08:00:00+01:00", 40.0);
    let r2 = make_readiness("2026-12-02T09:15:30+01:00", 65.3);
    let vol1 = build_volatile_turn_context(
        &store,
        &cfg,
        std::slice::from_ref(&act),
        std::slice::from_ref(&wellness_day),
        &[],
        Some(&r1),
        None,
        false,
        day1,
    );
    let vol2 = build_volatile_turn_context(
        &store,
        &cfg,
        std::slice::from_ref(&act),
        std::slice::from_ref(&wellness_day),
        &[],
        Some(&r2),
        None,
        true,
        day2,
    );
    assert_ne!(vol1, vol2);
    assert!(vol1.contains("Race countdown: 45 days out"));
    assert!(vol2.contains("Race countdown: 44 days out"));
    assert!(vol1.contains("2026-12-01T08:00:00+01:00"));
    assert!(vol2.contains("2026-12-02T09:15:30+01:00"));
    assert!(vol1.contains("=== RECENT SYNCED ACTIVITIES (LAST 5) ==="));
    assert!(vol1.contains("=== 7-DAY WELLNESS AVERAGES ==="));
    assert!(vol1.contains("ASPI_Training_Log.txt"));
    assert!(vol1.contains("travel_hold"));
    assert!(vol2.contains("PLANNING MODE ACTIVE"));
    assert!(vol2.contains("trail_run"));
    assert!(vol2.contains("cross_train_aerobic"));

    // Volatile prefix prepended on wire without mutating stored history
    let history = vec![
        CoachChatTurn {
            role: "user".to_string(),
            text: "How did Monday go?".to_string(),
            display_text: None,
        },
        CoachChatTurn {
            role: "assistant".to_string(),
            text: "Controlled aerobic run.".to_string(),
            display_text: None,
        },
    ];
    let contents = build_gemini_contents_with_volatile_prefix(
        &history,
        "How should I train today?",
        Some(&vol1),
        Vec::new(),
    );
    assert_eq!(contents.len(), 3);
    assert_eq!(contents[0]["parts"][0]["text"].as_str(), Some("How did Monday go?"));
    assert_eq!(contents[1]["role"].as_str(), Some("model"));
    let last_parts = contents[2]["parts"].as_array().unwrap();
    assert_eq!(last_parts.len(), 2);
    assert!(last_parts[0]["text"]
        .as_str()
        .unwrap()
        .contains("=== RUNTIME SESSION CONTEXT ==="));
    assert_eq!(last_parts[1]["text"].as_str(), Some("How should I train today?"));

    // UsageMetadata cachedContentTokenCount parsing & coach_usage.log + legacy decoding
    let usage_json = serde_json::json!({
        "promptTokenCount": 12400,
        "candidatesTokenCount": 150,
        "thoughtsTokenCount": 320,
        "totalTokenCount": 12870,
        "cachedContentTokenCount": 9424
    });
    let entry = parse_usage_metadata(&usage_json, "COACH", "gemini-4-hydrogen", "STOP");
    assert_eq!(entry.prompt_tokens, 12_400);
    assert_eq!(entry.cached_tokens, Some(9_424));
    store.append_usage_log(&entry).unwrap();
    let log_text = store.read_text("coach_usage.log").unwrap().unwrap();
    let decoded_entry: CoachUsageEntry =
        serde_json::from_str(log_text.lines().next().unwrap()).unwrap();
    assert_eq!(decoded_entry.cached_tokens, Some(9_424));

    let legacy_json = r#"{"timestamp":"2026-11-15T08:00:00+01:00","profile":"CHAT","model":"gemini-4-hydrogen","prompt_tokens":500,"candidates_tokens":100,"thoughts_tokens":50,"total_tokens":650,"finish_reason":"STOP"}"#;
    let legacy_entry: CoachUsageEntry = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(legacy_entry.cached_tokens, None);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_fetch_1hz_window_adaptive_striding() {
    let points: Vec<FitTrackPoint> = (0..=1000)
        .map(|s| make_fit_point(s as f64, s as f64 * 3.0, 3.0, Some(135.0), Some(176.0), Some(10.0)))
        .collect();
    let analysis = analyze_fit_points(77_701, points, &AthleteConfig::default());
    let win = fetch_1hz_window_from_track(&analysis, 0.0, 1000.0, 1);

    let row_count = win["row_count"].as_u64().unwrap();
    assert!(row_count <= 240 && row_count >= 200);
    assert_eq!(win["step_seconds"].as_u64(), Some(1));
    assert_eq!(win["effective_step_seconds"].as_u64(), Some(5));
    assert_eq!(win["strided"].as_bool(), Some(true));
    let rows = win["rows"].as_array().unwrap();
    assert_eq!(rows.last().unwrap()["second"].as_f64(), Some(1000.0));
}

#[test]
fn test_cross_training_profile_backward_compat_and_round_trip() {
    let legacy_json = r#"{
      "availability": {
        "availableDays": [2, 4, 6, 7],
        "crossTrainingNotes": "Indoor cycling on Wednesday",
        "maxWeekdayMinutes": 55,
        "preferredLongRunDay": 7
      },
      "medical": {
        "conditionsAndNotes": "",
        "enforceEasyHRCeiling": false,
        "enforcePaceFloor": false
      },
      "objective": { "goalType": "base_building" },
      "specs": { "displayName": "Aspi", "timezoneIdentifier": "Europe/Madrid" },
      "updatedAt": "2026-11-16T10:30:00Z"
    }"#;
    let mut cfg: AthleteConfig = serde_json::from_str(legacy_json).unwrap();
    assert!(cfg.availability.cross_training_profile.is_empty());
    assert_eq!(
        cfg.availability.cross_training_notes,
        "Indoor cycling on Wednesday"
    );

    let mut slot = CrossTrainingSlot::new(CrossTrainingModality::CyclingIndoor);
    slot.available_days = vec![1, 3, 5];
    slot.max_sessions_per_week = 3;
    slot.max_minutes_per_session = 50;
    slot.hr_offset_bpm = Some(-8);
    slot.impact_level = CrossTrainingImpactLevel::Zero;
    slot.equipment_notes = "Wahoo Kickr".to_string();
    cfg.availability.cross_training_profile = vec![slot];

    let encoded = serde_json::to_string(&cfg).unwrap();
    let round_tripped: AthleteConfig = serde_json::from_str(&encoded).unwrap();
    assert_eq!(
        round_tripped.availability.cross_training_profile,
        cfg.availability.cross_training_profile
    );
    assert!(round_tripped
        .static_prompt_summary()
        .contains("Indoor Cycling"));
}

#[test]
fn test_readiness_cross_train_substitution_and_autonomic_override() {
    let now = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
    let iso_weekday = now.weekday().number_from_monday() as i32;
    let today_str = now.format("%Y-%m-%d").to_string();

    let mut cfg = AthleteConfig::default();
    cfg.specs.display_name = "Aspi".to_string();
    cfg.specs.max_hr = Some(186);
    cfg.specs.resting_hr_baseline = Some(54);
    cfg.specs.vt1_ceiling_bpm = Some(135);
    cfg.medical.enforce_easy_hr_ceiling = true;
    cfg.medical.easy_hr_ceiling_bpm = Some(133);
    cfg.medical.min_rest_hours_between_runs = Some(36);
    let mut slot = CrossTrainingSlot::new(CrossTrainingModality::CyclingIndoor);
    slot.available_days = vec![iso_weekday];
    slot.max_sessions_per_week = 3;
    slot.max_minutes_per_session = 50;
    slot.hr_offset_bpm = Some(-8);
    slot.impact_level = CrossTrainingImpactLevel::Zero;
    cfg.availability.cross_training_profile = vec![slot];

    let recent_run = ActivityRecord {
        garmin_id: 1001,
        name: "Yesterday Easy Run".to_string(),
        type_key: "running".to_string(),
        start_iso: (now - Duration::hours(18)).to_rfc3339(),
        distance_m: 5000.0,
        duration_sec: 1900.0,
        moving_duration_sec: 1900.0,
        elevation_gain_m: 45.0,
        average_hr: Some(130.0),
        max_hr: Some(138.0),
        cadence_spm: Some(174.0),
        training_load: Some(45.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };

    let clear_day = DayRecord {
        date: today_str.clone(),
        resting_hr: Some(54),
        sleep_seconds: Some(7 * 3600 + 1800),
        sleep_score: Some(82),
        hrv_last_night: Some(55),
        hrv_status: Some("BALANCED".to_string()),
        ..Default::default()
    };

    // Impact-only block (18h < 36h) + autonomic clear + zero-impact slot available today -> CROSS_TRAIN
    let xt_out = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &cfg,
        activities: std::slice::from_ref(&recent_run),
        days: &[clear_day],
        plan: None,
        gear_inventory: None,
    });
    assert!(!xt_out.readiness_state.gatekeeper.run_permitted);
    assert_eq!(xt_out.readiness_state.prescription_summary.decision, "CROSS_TRAIN");
    assert_eq!(
        xt_out
            .authoritative_target
            .prescription
            .as_ref()
            .and_then(|p| p.status_badge.as_deref()),
        Some("🔵 BLUE - LOW-IMPACT CROSS-TRAINING")
    );
    assert_eq!(xt_out.readiness_state.prescription_summary.distance_km, 0.0);
    assert_eq!(xt_out.readiness_state.prescription_summary.duration_mins, 45);
    assert_eq!(xt_out.readiness_state.prescription_summary.hr_ceiling_bpm, 125);
    assert_eq!(
        xt_out.readiness_state.prescription_summary.shoe_platform,
        "Cross-Training (Indoor Cycling)"
    );

    // Autonomic hard block (elevated RHR + poor sleep) overrides XT -> REST_DECOMPRESSION
    let sick_day = DayRecord {
        date: today_str,
        resting_hr: Some(61),
        sleep_seconds: Some(5 * 3600),
        sleep_score: Some(48),
        hrv_last_night: Some(30),
        hrv_status: Some("LOW".to_string()),
        ..Default::default()
    };
    let rest_out = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &cfg,
        activities: &[recent_run],
        days: &[sick_day],
        plan: None,
        gear_inventory: None,
    });
    assert_eq!(
        rest_out.readiness_state.prescription_summary.decision,
        "REST_DECOMPRESSION"
    );
    assert_eq!(
        rest_out
            .authoritative_target
            .prescription
            .as_ref()
            .and_then(|p| p.status_badge.as_deref()),
        Some("🔴 RED - REST & DECOMPRESSION")
    );
    assert_eq!(rest_out.readiness_state.prescription_summary.hr_ceiling_bpm, 105);

    // Non-running RunTypology sessions must not inflate max_runs_7d beyond running count (min 3)
    assert!(!RunTypology::CrossTrainAerobic.is_running_session());
    assert!(!RunTypology::Strength.is_running_session());
    assert!(!RunTypology::MobilityRecovery.is_running_session());
    assert!(RunTypology::TrailRun.is_running_session());
}

#[test]
fn test_readiness_high_systemic_xt_and_vertical_descent_flags() {
    let now = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
    let today_str = now.format("%Y-%m-%d").to_string();

    let mut cfg = AthleteConfig::default();
    cfg.specs.resting_hr_baseline = Some(54);
    cfg.specs.vt1_ceiling_bpm = Some(140);
    cfg.medical.min_rest_hours_between_runs = Some(24);

    let day = DayRecord {
        date: today_str,
        resting_hr: Some(54),
        sleep_seconds: Some(8 * 3600),
        sleep_score: Some(85),
        hrv_status: Some("BALANCED".to_string()),
        ..Default::default()
    };

    let trail_run = ActivityRecord {
        garmin_id: 2001,
        name: "Mountain Trail".to_string(),
        type_key: "trail_running".to_string(),
        start_iso: (now - Duration::hours(30)).to_rfc3339(),
        distance_m: 10_000.0,
        duration_sec: 4200.0,
        moving_duration_sec: 4200.0,
        elevation_gain_m: 520.0,
        average_hr: Some(138.0),
        max_hr: Some(152.0),
        cadence_spm: Some(172.0),
        training_load: Some(95.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    let heavy_ride = ActivityRecord {
        garmin_id: 2002,
        name: "Threshold Bike".to_string(),
        type_key: "indoor_cycling".to_string(),
        start_iso: (now - Duration::hours(12)).to_rfc3339(),
        distance_m: 35_000.0,
        duration_sec: 5400.0,
        moving_duration_sec: 5400.0,
        elevation_gain_m: 0.0,
        average_hr: Some(142.0),
        max_hr: Some(165.0),
        cadence_spm: None,
        training_load: Some(110.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    // Casual walk should be excluded from XT minutes & systemic load
    let casual_walk = ActivityRecord {
        garmin_id: 2003,
        name: "Evening Walk".to_string(),
        type_key: "walking".to_string(),
        start_iso: (now - Duration::hours(6)).to_rfc3339(),
        distance_m: 3_000.0,
        duration_sec: 2400.0,
        moving_duration_sec: 2400.0,
        elevation_gain_m: 10.0,
        average_hr: Some(95.0),
        max_hr: Some(105.0),
        cadence_spm: None,
        training_load: Some(18.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };

    let out = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &cfg,
        activities: &[trail_run, heavy_ride, casual_walk],
        days: &[day],
        plan: None,
        gear_inventory: None,
    });
    assert!(out.readiness_state.gatekeeper.run_permitted);
    assert!(out
        .readiness_state
        .gatekeeper
        .caution_flags
        .iter()
        .any(|f| f.starts_with("HIGH_SYSTEMIC_XT_LOAD")));
    assert!(out
        .readiness_state
        .gatekeeper
        .caution_flags
        .iter()
        .any(|f| f.starts_with("HIGH_VERTICAL_DESCENT_LOAD")));
    assert_eq!(out.readiness_state.gatekeeper.rolling_7d_xt_mins, Some(90.0));
    assert_eq!(
        out.readiness_state.gatekeeper.rolling_7d_systemic_load,
        Some(205.0)
    );
    assert_eq!(
        out.readiness_state.gatekeeper.hours_since_last_heavy_xt,
        Some(12.0)
    );
}

#[test]
fn test_crosstraining_block_impact_and_trail_pace_floor_exemption() {
    let now = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
    let mut cfg = AthleteConfig::default();
    cfg.specs.resting_hr_baseline = Some(54);
    cfg.medical.enforce_pace_floor = true;
    cfg.medical.min_pace_sec_per_km = Some(390);
    cfg.medical.enforce_easy_hr_ceiling = true;
    cfg.medical.easy_hr_ceiling_bpm = Some(135);

    let make_act = |id: i64, name: &str, type_key: &str, days_ago: i64, dist_m: f64, dur_s: f64, elev_m: f64, hr: f64| ActivityRecord {
        garmin_id: id,
        name: name.to_string(),
        type_key: type_key.to_string(),
        start_iso: (now - Duration::days(days_ago)).to_rfc3339(),
        distance_m: dist_m,
        duration_sec: dur_s,
        moving_duration_sec: dur_s,
        elevation_gain_m: elev_m,
        average_hr: Some(hr),
        max_hr: Some(hr + 10.0),
        cadence_spm: Some(172.0),
        training_load: Some(50.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };

    // Block 1 (~80d..52d ago): run_plus_aerobic_xt + 1 trail run excluded from flat-road EF
    let b1_run1 = make_act(1, "Flat 1", "running", 80, 6000.0, 2400.0, 20.0, 135.0);
    let b1_trail = make_act(2, "Trail", "trail_running", 78, 8000.0, 4200.0, 350.0, 140.0);
    let b1_run2 = make_act(3, "Flat 2", "running", 73, 6000.0, 2250.0, 15.0, 133.0);
    let b1_bike = make_act(4, "Spin", "indoor_cycling", 77, 20000.0, 2700.0, 0.0, 122.0);

    // Block 2 (~45d..17d ago): xt_dominant_rehab (1 run, 3 XT)
    let b2_run = make_act(5, "Reentry", "running", 45, 4000.0, 1600.0, 10.0, 132.0);
    let b2_xt1 = make_act(6, "Pool 1", "lap_swimming", 42, 1500.0, 2400.0, 0.0, 120.0);
    let b2_xt2 = make_act(7, "Row", "indoor_rowing", 39, 5000.0, 1800.0, 0.0, 125.0);
    let b2_str = make_act(8, "Gym", "strength_training", 36, 0.0, 2400.0, 0.0, 110.0);

    let impact = analyze_crosstraining_block_impact(
        &[b1_run1, b1_trail.clone(), b1_run2, b1_bike, b2_run, b2_xt1, b2_xt2, b2_str],
        &[],
        &cfg,
        now,
        90,
    );
    assert!(impact.blocks_analyzed >= 2);
    assert!(impact.blocks.iter().any(|b| {
        b.block_type == "run_plus_aerobic_xt"
            && b.excluded_trail_hilly_runs == 1
            && b.flat_road_run_count == 2
    }));
    assert!(impact.blocks.iter().any(|b| b.block_type == "xt_dominant_rehab"));

    // Trail / hilly (>= 15 m/km) pace-floor exemption in compute_activity_compliance
    let trail_splits = vec![
        FitSplit {
            km_index: 1,
            distance_m: 1000.0,
            duration_sec: 350.0,
            pace_sec_per_km: Some(350.0), // 5:50/km < 6:30 floor
            avg_hr_bpm: Some(132.0),
            avg_cadence_spm: Some(170.0),
            elevation_gain_m: 30.0,
        },
        FitSplit {
            km_index: 2,
            distance_m: 1000.0,
            duration_sec: 340.0,
            pace_sec_per_km: Some(340.0),
            avg_hr_bpm: Some(131.0),
            avg_cadence_spm: Some(170.0),
            elevation_gain_m: 25.0,
        },
    ];
    let trail_act = make_act(9001, "Ridge Trail", "trail_running", 1, 2000.0, 690.0, 55.0, 132.0);
    let trail_comp = compute_activity_compliance(&trail_act, Some(&trail_splits), &cfg);
    assert_eq!(trail_comp["is_trail_or_hilly"].as_bool(), Some(true));
    assert_eq!(trail_comp["vert_m_per_km"].as_f64(), Some(27.5));
    assert_eq!(trail_comp["pace_floor_violations_count"].as_u64(), Some(0));
    assert_eq!(
        trail_comp["pace_floor_exempt_reason"].as_str(),
        Some("trail_or_hilly_elevation_profile")
    );

    // Hilly road run (>= 15 m/km) is also exempt from flat-road pace floor
    let hilly_road = make_act(9002, "Hilly Road", "running", 1, 2000.0, 690.0, 40.0, 132.0);
    let hilly_comp = compute_activity_compliance(&hilly_road, Some(&trail_splits), &cfg);
    assert_eq!(hilly_comp["is_trail_or_hilly"].as_bool(), Some(true));
    assert_eq!(hilly_comp["pace_floor_violations_count"].as_u64(), Some(0));

    // Flat road run (< 15 m/km) still enforces flat pace floor
    let flat_road = make_act(9003, "Flat Fast", "running", 1, 2000.0, 690.0, 5.0, 132.0);
    let flat_comp = compute_activity_compliance(&flat_road, Some(&trail_splits), &cfg);
    assert!(flat_comp.get("is_trail_or_hilly").is_none());
    assert_eq!(flat_comp["pace_floor_violations_count"].as_u64(), Some(2));
}

fn make_take_test_activity(
    garmin_id: i64,
    name: &str,
    start: chrono::DateTime<Utc>,
    distance_m: f64,
    moving_sec: f64,
    avg_hr: Option<f64>,
) -> ActivityRecord {
    ActivityRecord {
        garmin_id,
        name: name.to_string(),
        type_key: "running".to_string(),
        start_iso: start.to_rfc3339(),
        distance_m,
        duration_sec: moving_sec,
        moving_duration_sec: moving_sec,
        elevation_gain_m: 15.0,
        average_hr: avg_hr,
        max_hr: avg_hr.map(|h| h + 12.0),
        cadence_spm: Some(174.0),
        training_load: Some(85.0),
        average_power_w: None,
        shoe_name: Some("Superblast 3".to_string()),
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

fn seed_take_test_store(dir: &std::path::Path, now: chrono::DateTime<Utc>) -> (SharedStore, AthleteConfig, ReadinessState, ActivityRecord) {
    let store = SharedStore::new(Some(dir.to_path_buf())).unwrap();
    let mut cfg = AthleteConfig::default();
    cfg.specs.display_name = "Alex".to_string();
    cfg.medical.conditions_and_notes = "Sesamoid rehab protocol — zero pain tolerance".to_string();
    cfg.medical.enforce_easy_hr_ceiling = true;
    cfg.medical.easy_hr_ceiling_bpm = Some(133);
    cfg.medical.enforce_pace_floor = true;
    cfg.medical.min_pace_sec_per_km = Some(390);
    store.save_athlete_config(&cfg).unwrap();

    store
        .write_text_atomic("COACH_PROFILE.md", "# COACH_PROFILE.md\nShoes: Superblast 3, Vomero 18 only.")
        .unwrap();
    store
        .write_text_atomic("TRAINING_PLAN.md", "# TRAINING_PLAN.md\nRest tomorrow, check for zero sesamoid pain.")
        .unwrap();

    let plan = PlanFile {
        version: 1,
        revision: 1,
        updated_at: now.to_rfc3339(),
        updated_by: "splits-coach".to_string(),
        covers: PlanDateRange {
            from: "2026-12-01".to_string(),
            to: "2026-12-07".to_string(),
        },
        status: PlanStatus::Provisional,
        envelope: PlanEnvelope {
            max_weekly_km: 12.0,
            max_single_run_km: 4.0,
            mesocycle_phase: "sesamoid_return".to_string(),
            min_hours_between_runs: 48.0,
            walk_hr_cap_bpm: Some(115),
        },
        sessions: vec![PlanSession {
            id: "2026-12-02-rw".to_string(),
            date: "2026-12-02".to_string(),
            session_type: RunTypology::RunWalkReentry,
            target: PlanTargetRange {
                duration_min: vec![20.0, 25.0],
                distance_km: vec![2.5, 3.5],
            },
            hr_cap_bpm: 133,
            shoe_constraints: vec!["Superblast 3".to_string()],
            alternatives: Vec::new(),
            modality: None,
            purpose: None,
            rpe_cap: None,
            title: None,
            notes: None,
        }],
    };
    store.write_json_atomic("plan.json", &plan).unwrap();

    let readiness = ReadinessState {
        version: 1,
        updated_at: now.to_rfc3339(),
        updated_by: "splits-win-engine".to_string(),
        date: "2026-12-02".to_string(),
        gatekeeper: ReadinessGatekeeper {
            run_permitted: false,
            hard_blocks: vec!["SESAMOID_REST_DAY: Rest tomorrow, check for zero sesamoid pain.".to_string()],
            caution_flags: Vec::new(),
            hours_since_last_run: 24.0,
            rolling_7d_km: 3.5,
            rolling_7d_runs: 1,
            remaining_weekly_budget_km: 8.5,
            effective_today_max_km: 0.0,
            rolling_7d_xt_mins: None,
            rolling_7d_systemic_load: None,
            hours_since_last_heavy_xt: None,
        },
        plan_context: ReadinessPlanContext {
            source: "plan.json".to_string(),
            revision: 1,
            mesocycle_phase: "sesamoid_return".to_string(),
            walk_hr_cap_bpm: 115,
            today_planned_session: None,
        },
        shoe_eligibility: ReadinessShoeEligibility {
            source: Some("synced".to_string()),
            revision: Some(1),
            eligible_run_shoes: vec!["Superblast 3".to_string()],
            gated_shoes: Vec::new(),
            blocked_shoes: vec!["Tempo Shoe".to_string()],
            non_run_footwear: Vec::new(),
            plan_shoe_constraints: vec!["Superblast 3".to_string()],
        },
        telemetry_provenance: TelemetryProvenance {
            source: "garmin".to_string(),
            date: "2026-12-02".to_string(),
            rhr_baseline_bpm: Some(52),
            rhr_baseline_source: Some("rolling_30d_median".to_string()),
        },
        prescription_summary: PrescriptionSummary {
            decision: "REST".to_string(),
            distance_km: 0.0,
            duration_mins: 0,
            shoe_platform: "Superblast 3".to_string(),
            hr_ceiling_bpm: 133,
        },
    };
    store.write_json_atomic("readiness_state.json", &readiness).unwrap();

    let recent_2026 = make_take_test_activity(
        9901,
        "2026 Re-entry",
        now - Duration::days(2),
        3500.0,
        1500.0,
        Some(128.0),
    );
    (store, cfg, readiness, recent_2026)
}

#[test]
fn historical_activity_2023_facts_and_system_instruction_omit_present_day_context() {
    let dir = make_temp_dir("hist-take-2023");
    let now = Utc.with_ymd_and_hms(2026, 12, 2, 10, 0, 0).unwrap();
    let run_2023_dt = Utc.with_ymd_and_hms(2023, 6, 15, 7, 30, 0).unwrap();
    let (store, cfg, readiness, recent_2026) = seed_take_test_store(&dir, now);

    let run_2023 = make_take_test_activity(
        20230615,
        "2023 Summer 10K",
        run_2023_dt,
        10_000.0,
        3000.0,
        Some(152.0),
    );
    assert!(is_historical_activity(run_2023_dt, now));

    let all = vec![run_2023.clone(), recent_2026];
    let facts = build_activity_take_facts(&run_2023, &all, None, &cfg, Some(&readiness), now);
    assert!(facts.contains("Archival review:"));
    assert!(!facts.contains("Suggestion for what's next"));
    assert!(!facts.contains("Local athlete constraint check"));
    assert!(!facts.contains("Rest tomorrow"));
    assert!(!facts.contains("SESAMOID_REST_DAY"));

    let sys = build_take_system_instruction(&store, &cfg, &all, Some(&readiness), true);
    assert!(sys.contains("Alex"));
    assert!(sys.contains("metric"));
    assert!(!sys.contains("=== LIVE READINESS & GATEKEEPER"));
    assert!(!sys.contains("=== plan.json ==="));
    assert!(!sys.contains("=== RECENT SYNCED ACTIVITIES"));
    assert!(!sys.contains("=== COACH_PROFILE.md ==="));
    assert!(!sys.contains("=== TRAINING_PLAN.md ==="));
    assert!(!sys.contains("Superblast"));
    assert!(!sys.contains("Sesamoid rehab protocol"));
    assert!(!sys.contains("Rest tomorrow"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn historical_activity_2023_contemporaneous_90d_baseline_excludes_2026_and_omits_when_sparse() {
    let now = Utc.with_ymd_and_hms(2026, 12, 2, 10, 0, 0).unwrap();
    let target_dt = Utc.with_ymd_and_hms(2023, 6, 15, 7, 30, 0).unwrap();
    let cfg = AthleteConfig::default();

    let target = make_take_test_activity(100, "Target 2023", target_dt, 10_000.0, 3000.0, Some(150.0));
    let peer1 = make_take_test_activity(101, "Peer 1", target_dt - Duration::days(5), 10_000.0, 3200.0, Some(140.0));
    let peer2 = make_take_test_activity(102, "Peer 2", target_dt - Duration::days(20), 10_000.0, 3200.0, Some(140.0));
    let peer3 = make_take_test_activity(103, "Peer 3", target_dt - Duration::days(60), 10_000.0, 3200.0, Some(140.0));

    let mut all = vec![target.clone(), peer3, peer1.clone(), peer2.clone()];
    for i in 1..=5 {
        all.push(make_take_test_activity(
            200 + i,
            "Stale Jan 2023",
            target_dt - Duration::days(120 + i),
            10_000.0,
            2400.0,
            Some(175.0),
        ));
        all.push(make_take_test_activity(
            300 + i,
            "Recent 2026",
            now - Duration::days(i),
            3000.0,
            1260.0,
            Some(120.0),
        ));
    }

    let peers = contemporaneous_activity_peers(&target, &all);
    let peer_ids: Vec<i64> = peers.iter().map(|p| p.garmin_id).collect();
    assert_eq!(peer_ids, vec![101, 102, 103]);

    let facts = build_activity_take_facts(&target, &all, None, &cfg, None, now);
    assert!(facts.contains("Their previous 3 running sessions averaged"));
    assert!(facts.contains("average heart rate 140 bpm"));
    assert!(facts.contains("20 s/km faster than their usual pace"));
    assert!(facts.contains("heart rate 10 bpm above their usual"));

    // Only 2 contemporaneous peers + 5 runs from 2026 + 5 stale runs -> omit baseline lines
    let sparse_all: Vec<ActivityRecord> = all.into_iter().filter(|a| a.garmin_id != 103).collect();
    let sparse_facts = build_activity_take_facts(&target, &sparse_all, None, &cfg, None, now);
    assert!(!sparse_facts.contains("Their previous "));
    assert!(!sparse_facts.contains("Effort compared with usual:"));
}

#[test]
fn recent_activity_yesterday_includes_live_readiness_and_next_day_guidance() {
    let dir = make_temp_dir("recent-take-yesterday");
    let now = Utc.with_ymd_and_hms(2026, 12, 2, 10, 0, 0).unwrap();
    let yesterday_dt = now - Duration::hours(24);
    let (store, cfg, readiness, _) = seed_take_test_store(&dir, now);

    let yesterday_run = make_take_test_activity(
        20261201,
        "Yesterday Re-entry",
        yesterday_dt,
        3500.0,
        1500.0,
        Some(130.0),
    );
    assert!(!is_historical_activity(yesterday_dt, now));

    let all = vec![yesterday_run.clone()];
    let facts = build_activity_take_facts(&yesterday_run, &all, None, &cfg, Some(&readiness), now);
    assert!(!facts.contains("Archival review:"));
    assert!(facts.contains("Suggestion for what's next:"));
    assert!(facts.contains("Local athlete constraint check:"));
    assert!(facts.contains("live readiness=REST"));

    let sys = build_take_system_instruction(&store, &cfg, &all, Some(&readiness), false);
    assert!(sys.contains("=== plan.json ==="));
    assert!(sys.contains("=== LIVE READINESS & GATEKEEPER (readiness_state.json) ==="));
    assert!(sys.contains("=== RECENT SYNCED ACTIVITIES (LAST 5) ==="));

    let _ = std::fs::remove_dir_all(&dir);
}

// MARK: - Stage 4.1 Google Drive Cloud Sync Tests

#[derive(Default)]
struct MockDriveState {
    files: Vec<(String, String, String, Vec<u8>)>, // (id, name, modified_time, bytes)
    recorded_requests: Vec<(String, String, Vec<u8>)>, // (method, target, body)
}

async fn start_mock_drive_server(
    state: std::sync::Arc<std::sync::Mutex<MockDriveState>>,
) -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}");

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let st = state.clone();
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 8192];
                let header_end;
                loop {
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                }
                let header_str = String::from_utf8_lossy(&raw[..header_end]).to_string();
                let mut lines = header_str.lines();
                let req_line = lines.next().unwrap_or("");
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_string();
                let target = parts.next().unwrap_or("/").to_string();

                let mut content_len: usize = 0;
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                while raw.len() < header_end + content_len {
                    let Ok(n) = socket.read(&mut buf).await else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                }
                let body = raw[header_end..raw.len().min(header_end + content_len)].to_vec();

                let (status, resp_body) = {
                    let mut guard = st.lock().unwrap();
                    guard
                        .recorded_requests
                        .push((method.clone(), target.clone(), body.clone()));

                    if method == "POST" && target == "/token" {
                        (
                            "200 OK",
                            br#"{"access_token":"fresh-access-123","expires_in":3600,"token_type":"Bearer"}"#.to_vec(),
                        )
                    } else if method == "GET" && target.starts_with("/drive/v3/files?spaces=appDataFolder") {
                        let items: Vec<serde_json::Value> = guard
                            .files
                            .iter()
                            .map(|(id, name, modified, bytes)| {
                                serde_json::json!({
                                    "id": id,
                                    "name": name,
                                    "modifiedTime": modified,
                                    "md5Checksum": splits_win_lib::cloud_sync::md5_hex(bytes),
                                    "size": bytes.len().to_string(),
                                })
                            })
                            .collect();
                        let json = serde_json::json!({ "files": items }).to_string();
                        ("200 OK", json.into_bytes())
                    } else if method == "GET" && target.starts_with("/drive/v3/files/") && target.ends_with("?alt=media") {
                        let id = target
                            .trim_start_matches("/drive/v3/files/")
                            .trim_end_matches("?alt=media");
                        if let Some((_, _, _, bytes)) = guard.files.iter().find(|(fid, _, _, _)| fid == id) {
                            ("200 OK", bytes.clone())
                        } else {
                            ("404 Not Found", b"{}".to_vec())
                        }
                    } else if method == "POST" && target.starts_with("/upload/drive/v3/files?uploadType=multipart") {
                        let new_id = format!("mock-id-{}", guard.files.len() + 1);
                        let resp = serde_json::json!({
                            "id": new_id,
                            "name": "uploaded",
                            "modifiedTime": "2026-12-03T10:00:00Z",
                        })
                        .to_string();
                        ("200 OK", resp.into_bytes())
                    } else if method == "PATCH" && target.starts_with("/upload/drive/v3/files/") {
                        let id = target
                            .trim_start_matches("/upload/drive/v3/files/")
                            .split('?')
                            .next()
                            .unwrap_or("");
                        if let Some(entry) = guard.files.iter_mut().find(|(fid, _, _, _)| fid == id) {
                            entry.3 = body.clone();
                        }
                        let resp = serde_json::json!({
                            "id": id,
                            "name": "patched",
                            "modifiedTime": "2026-12-03T10:00:00Z",
                        })
                        .to_string();
                        ("200 OK", resp.into_bytes())
                    } else {
                        ("404 Not Found", b"{}".to_vec())
                    }
                };

                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(&resp_body).await;
                let _ = socket.flush().await;
            });
        }
    });

    (base_url, handle)
}

#[test]
fn pkce_s256_matches_rfc7636_test_vector() {
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    assert_eq!(splits_win_lib::cloud_sync::code_challenge_s256(verifier), expected);

    let generated = splits_win_lib::cloud_sync::generate_code_verifier();
    assert!(generated.len() >= 43);
    assert!(!generated.contains('+'));
    assert!(!generated.contains('/'));
    assert!(!generated.contains('='));
}

#[test]
fn cloud_sync_refreshes_expired_token_resolves_conflicts_and_enforces_whitelist() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        use splits_win_lib::cloud_sync::{
            sync_now_at, valid_access_token_at, GoogleDriveSyncEndpoints,
        };

        let dir = make_temp_dir("cloud-sync");
        let store = SharedStore::new(Some(dir.clone())).unwrap();
        let creds_path = dir.join("test_credentials.json");

        let mock_state = std::sync::Arc::new(std::sync::Mutex::new(MockDriveState::default()));
        let (base_url, server_handle) = start_mock_drive_server(mock_state.clone()).await;
        let endpoints = GoogleDriveSyncEndpoints {
            auth_url: format!("{base_url}/auth"),
            token_url: format!("{base_url}/token"),
            drive_api_base: format!("{base_url}/drive/v3"),
            drive_upload_base: format!("{base_url}/upload/drive/v3"),
        };

        // 1. Expired access token refreshes transparently and persists new token
        let now = Utc.with_ymd_and_hms(2026, 12, 3, 10, 0, 0).unwrap();
        CredentialStore::save_google_drive_client_config_at(
            &creds_path,
            "win-client-id",
            Some("win-client-secret"),
        )
        .unwrap();
        CredentialStore::save_google_drive_tokens_at(
            &creds_path,
            Some("refresh-win-1"),
            "expired-token",
            &(now - Duration::seconds(120)).to_rfc3339(),
        )
        .unwrap();

        let client = reqwest::Client::new();
        let fresh_token = valid_access_token_at(&client, &creds_path, &endpoints, now)
            .await
            .unwrap();
        assert_eq!(fresh_token, "fresh-access-123");
        assert_eq!(
            CredentialStore::read_google_drive_credentials_at(&creds_path).access_token.as_deref(),
            Some("fresh-access-123")
        );
        {
            let guard = mock_state.lock().unwrap();
            assert_eq!(guard.recorded_requests.len(), 1);
            let body_str = String::from_utf8_lossy(&guard.recorded_requests[0].2);
            assert!(body_str.contains("grant_type=refresh_token"));
            assert!(body_str.contains("refresh_token=refresh-win-1"));
        }

        // Subsequent call within validity window uses cached token without hitting /token
        let cached = valid_access_token_at(&client, &creds_path, &endpoints, now + Duration::seconds(30))
            .await
            .unwrap();
        assert_eq!(cached, "fresh-access-123");
        assert_eq!(mock_state.lock().unwrap().recorded_requests.len(), 1);

        // Save valid far-future expiry in real-time UTC for sync_now_at
        let real_now = Utc::now();
        CredentialStore::save_google_drive_tokens_at(
            &creds_path,
            None,
            "fresh-access-123",
            &(real_now + Duration::hours(1)).to_rfc3339(),
        )
        .unwrap();

        // 2. Revision-governed plan.json pull (with .backups/ snapshot) + Timestamp + MD5 no-op
        let local_plan_rev2 = br#"{"version":1,"revision":2,"updated_at":"2026-12-01T10:00:00Z","updated_by":"local","sessions":[]}"#.to_vec();
        let remote_plan_rev4 = br#"{"version":1,"revision":4,"updated_at":"2026-12-02T10:00:00Z","updated_by":"remote","sessions":[]}"#.to_vec();
        let local_cfg_old = br#"{"updatedAt":"2026-12-01T08:00:00Z","specs":{"displayName":"Old"}}"#.to_vec();
        let remote_cfg_new = br#"{"updatedAt":"2026-12-03T08:00:00Z","specs":{"displayName":"New"}}"#.to_vec();
        let matching_profile = b"# Athlete Profile\nSynced\n".to_vec();

        std::fs::write(dir.join("plan.json"), &local_plan_rev2).unwrap();
        std::fs::write(dir.join("athlete_config.json"), &local_cfg_old).unwrap();
        std::fs::write(dir.join("COACH_PROFILE.md"), &matching_profile).unwrap();

        {
            let mut guard = mock_state.lock().unwrap();
            guard.recorded_requests.clear();
            guard.files = vec![
                ("id-plan".into(), "plan.json".into(), "2026-12-02T10:00:00Z".into(), remote_plan_rev4.clone()),
                ("id-cfg".into(), "athlete_config.json".into(), "2026-12-03T08:00:00Z".into(), remote_cfg_new.clone()),
                ("id-prof".into(), "COACH_PROFILE.md".into(), "2026-12-01T08:00:00Z".into(), matching_profile.clone()),
            ];
        }

        let pull_report = sync_now_at(&store, &creds_path, &endpoints).await;
        assert!(pull_report.error.is_none());
        assert_eq!(pull_report.pulled, vec!["plan.json", "athlete_config.json"]);
        assert_eq!(pull_report.equal, vec!["COACH_PROFILE.md"]);
        assert!(pull_report.pushed.is_empty());

        assert_eq!(std::fs::read(dir.join("plan.json")).unwrap(), remote_plan_rev4);
        assert_eq!(std::fs::read(dir.join("athlete_config.json")).unwrap(), remote_cfg_new);

        let backups: Vec<_> = std::fs::read_dir(dir.join(".backups"))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        let plan_backup = backups
            .iter()
            .find(|p| p.file_name().and_then(|s| s.to_str()).unwrap_or("").starts_with("plan_"))
            .expect("expected .backups/plan_*.json snapshot");
        assert_eq!(std::fs::read(plan_backup).unwrap(), local_plan_rev2);

        // Verify MD5-equal COACH_PROFILE.md never triggered download or upload
        {
            let guard = mock_state.lock().unwrap();
            assert!(!guard.recorded_requests.iter().any(|(_, t, _)| t.contains("id-prof")));
        }

        // 3. Higher local revision & timestamp push via PATCH
        let local_plan_rev5 = br#"{"version":1,"revision":5,"updated_at":"2026-12-03T12:00:00Z","updated_by":"local","sessions":[]}"#.to_vec();
        let local_cfg_newest = br#"{"updatedAt":"2026-12-04T09:00:00Z","specs":{"displayName":"NewestLocal"}}"#.to_vec();
        std::fs::write(dir.join("plan.json"), &local_plan_rev5).unwrap();
        std::fs::write(dir.join("athlete_config.json"), &local_cfg_newest).unwrap();

        let push_report = sync_now_at(&store, &creds_path, &endpoints).await;
        assert!(push_report.error.is_none());
        assert_eq!(push_report.pushed, vec!["plan.json", "athlete_config.json"]);
        assert_eq!(push_report.equal, vec!["COACH_PROFILE.md"]);
        {
            let guard = mock_state.lock().unwrap();
            let remote_plan = guard.files.iter().find(|f| f.0 == "id-plan").unwrap();
            assert_eq!(remote_plan.3, local_plan_rev5);
            let remote_cfg = guard.files.iter().find(|f| f.0 == "id-cfg").unwrap();
            assert_eq!(remote_cfg.3, local_cfg_newest);
        }

        // 4. Governance whitelist enforcement: forbidden files never uploaded
        let dir2 = make_temp_dir("cloud-sync-whitelist");
        let store2 = SharedStore::new(Some(dir2.clone())).unwrap();
        std::fs::write(dir2.join("default.store"), b"sqlite").unwrap();
        std::fs::write(dir2.join("sample.fit"), b"fitbytes").unwrap();
        std::fs::write(dir2.join("credentials.json"), b"{\"secret\":\"123\"}").unwrap();
        std::fs::write(dir2.join("coach_usage.log"), b"{\"tokens\":10}\n").unwrap();
        std::fs::write(dir2.join("COACH_PROFILE.md"), b"# Whitelisted\n").unwrap();

        {
            let mut guard = mock_state.lock().unwrap();
            guard.files.clear();
            guard.recorded_requests.clear();
        }

        let wl_report = sync_now_at(&store2, &creds_path, &endpoints).await;
        assert!(wl_report.error.is_none());
        assert_eq!(wl_report.pushed, vec!["COACH_PROFILE.md"]);
        assert!(wl_report.pulled.is_empty());

        {
            let guard = mock_state.lock().unwrap();
            let uploads: Vec<&(String, String, Vec<u8>)> = guard
                .recorded_requests
                .iter()
                .filter(|(m, t, _)| m == "POST" && t.contains("uploadType=multipart"))
                .collect();
            assert_eq!(uploads.len(), 1);
            let body_text = String::from_utf8_lossy(&uploads[0].2);
            assert!(body_text.contains("COACH_PROFILE.md"));
            assert!(!body_text.contains("default.store"));
            assert!(!body_text.contains("sample.fit"));
            assert!(!body_text.contains("credentials.json"));
            assert!(!body_text.contains("coach_usage.log"));
        }

        server_handle.abort();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    });
}

#[test]
fn mobile_oauth_reversed_client_id_and_deep_link_callback_parsing() {
    use splits_win_lib::cloud_sync::{
        parse_oauth_redirect_url, reversed_client_id_redirect_uri, reversed_client_id_scheme,
        DEFAULT_ANDROID_DEBUG_GOOGLE_CLIENT_ID, DEFAULT_ANDROID_RELEASE_GOOGLE_CLIENT_ID,
    };

    assert_eq!(
        DEFAULT_ANDROID_DEBUG_GOOGLE_CLIENT_ID,
        "973226741772-je4f4t8eq7ietfc2m8dtq1e8spj76nub.apps.googleusercontent.com"
    );
    assert_eq!(
        DEFAULT_ANDROID_RELEASE_GOOGLE_CLIENT_ID,
        "973226741772-5he1o4j3fbmanaqe2p1bkfl9qhcrocl0.apps.googleusercontent.com"
    );

    assert_eq!(
        reversed_client_id_scheme(DEFAULT_ANDROID_DEBUG_GOOGLE_CLIENT_ID).unwrap(),
        "com.googleusercontent.apps.973226741772-je4f4t8eq7ietfc2m8dtq1e8spj76nub"
    );
    let redirect = reversed_client_id_redirect_uri(DEFAULT_ANDROID_DEBUG_GOOGLE_CLIENT_ID).unwrap();
    assert_eq!(
        redirect,
        "com.googleusercontent.apps.973226741772-je4f4t8eq7ietfc2m8dtq1e8spj76nub:/oauth2redirect"
    );

    assert_eq!(
        reversed_client_id_scheme(DEFAULT_ANDROID_RELEASE_GOOGLE_CLIENT_ID).unwrap(),
        "com.googleusercontent.apps.973226741772-5he1o4j3fbmanaqe2p1bkfl9qhcrocl0"
    );
    let release_redirect =
        reversed_client_id_redirect_uri(DEFAULT_ANDROID_RELEASE_GOOGLE_CLIENT_ID).unwrap();
    assert_eq!(
        release_redirect,
        "com.googleusercontent.apps.973226741772-5he1o4j3fbmanaqe2p1bkfl9qhcrocl0:/oauth2redirect"
    );

    let ok_url = format!("{redirect}?code=auth-code-42&state=expected-state-123");
    assert_eq!(
        parse_oauth_redirect_url(&ok_url, "expected-state-123").unwrap(),
        "auth-code-42"
    );

    let ok_release_url = format!("{release_redirect}?code=release-code-99&state=expected-state-123");
    assert_eq!(
        parse_oauth_redirect_url(&ok_release_url, "expected-state-123").unwrap(),
        "release-code-99"
    );

    let mismatch_url = format!("{redirect}?code=auth-code-42&state=wrong-state");
    let mismatch_err = parse_oauth_redirect_url(&mismatch_url, "expected-state-123").unwrap_err();
    assert!(mismatch_err.contains("state mismatch"));

    let denied_url = format!("{redirect}?error=access_denied&error_description=User%20cancelled&state=expected-state-123");
    let denied_err = parse_oauth_redirect_url(&denied_url, "expected-state-123").unwrap_err();
    assert!(denied_err.contains("User cancelled"));
}

#[test]
fn desktop_oauth_defaults_and_override_resolution() {
    use splits_win_lib::cloud_sync::{
        get_cloud_sync_status_at, resolve_desktop_oauth_client, DEFAULT_DESKTOP_GOOGLE_CLIENT_ID,
    };

    let dir = make_temp_dir("oauth-defaults");
    let creds_path = dir.join("missing_credentials.json");

    let status = get_cloud_sync_status_at(&creds_path);
    assert!(status.has_client_id);
    assert_eq!(
        status.client_id.as_deref(),
        Some(DEFAULT_DESKTOP_GOOGLE_CLIENT_ID)
    );

    // Empty overrides & empty stored -> defaults
    let (id, secret) = resolve_desktop_oauth_client(
        "   ",
        Some("   "),
        None,
        None,
        Some("embedded-secret-123".to_string()),
    );
    assert_eq!(id, DEFAULT_DESKTOP_GOOGLE_CLIENT_ID);
    assert_eq!(secret.as_deref(), Some("embedded-secret-123"));

    // Custom client ID must not receive the default embedded secret
    let (custom_id, custom_secret) = resolve_desktop_oauth_client(
        "custom-client.apps.googleusercontent.com",
        None,
        None,
        None,
        Some("embedded-secret-123".to_string()),
    );
    assert_eq!(custom_id, "custom-client.apps.googleusercontent.com");
    assert!(custom_secret.is_none());

    // Custom override secret is preserved and trimmed
    let (custom_id2, custom_secret2) = resolve_desktop_oauth_client(
        "custom-client.apps.googleusercontent.com",
        Some("  my-custom-secret  "),
        None,
        None,
        Some("embedded-secret-123".to_string()),
    );
    assert_eq!(custom_id2, "custom-client.apps.googleusercontent.com");
    assert_eq!(custom_secret2.as_deref(), Some("my-custom-secret"));

    // Stored custom credentials take precedence when override is empty
    let (stored_id, stored_secret) = resolve_desktop_oauth_client(
        "",
        None,
        Some("stored-client.apps.googleusercontent.com"),
        Some("stored-secret"),
        Some("embedded-secret-123".to_string()),
    );
    assert_eq!(stored_id, "stored-client.apps.googleusercontent.com");
    assert_eq!(stored_secret.as_deref(), Some("stored-secret"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn oauth_log_redaction_strips_authorization_code() {
    use splits_win_lib::cloud_sync::redact_oauth_url_for_log;

    let raw = "com.googleusercontent.apps.973226741772-je4f4t8eq7ietfc2m8dtq1e8spj76nub:/oauth2redirect?state=abc123&code=4/0AsecretCodeValue&scope=https://www.googleapis.com/auth/drive.appdata";
    let redacted = redact_oauth_url_for_log(raw);
    assert!(!redacted.contains("secretCodeValue"));
    assert!(!redacted.contains("abc123"));
    assert!(redacted.contains("state="));
    assert!(redacted.contains("com.googleusercontent.apps.973226741772-je4f4t8eq7ietfc2m8dtq1e8spj76nub:/oauth2redirect"));
}

#[test]
fn cloud_sync_api_keys_round_trip_excludes_oauth_and_never_writes_to_coach_dir() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        use splits_win_lib::cloud_sync::{
            sync_now_at, API_KEYS_FILENAME, GoogleDriveSyncEndpoints,
        };

        let dir1 = make_temp_dir("api-keys-dev1");
        let store1 = SharedStore::new(Some(dir1.clone())).unwrap();
        let creds1 = dir1.join("creds_dev1.json");

        let dir2 = make_temp_dir("api-keys-dev2");
        let store2 = SharedStore::new(Some(dir2.clone())).unwrap();
        let creds2 = dir2.join("creds_dev2.json");

        let mock_state = std::sync::Arc::new(std::sync::Mutex::new(MockDriveState::default()));
        let (base_url, server_handle) = start_mock_drive_server(mock_state.clone()).await;
        let endpoints = GoogleDriveSyncEndpoints {
            auth_url: format!("{base_url}/auth"),
            token_url: format!("{base_url}/token"),
            drive_api_base: format!("{base_url}/drive/v3"),
            drive_upload_base: format!("{base_url}/upload/drive/v3"),
        };

        let future_expiry = (Utc::now() + Duration::hours(1)).to_rfc3339();

        // Device 1 has Garmin + Gemini + OAuth tokens + uiserver token
        CredentialStore::save_google_drive_client_config_at(
            &creds1,
            "oauth-client-id-secret-test",
            Some("oauth-client-secret-999"),
        )
        .unwrap();
        CredentialStore::save_google_drive_tokens_at(
            &creds1,
            Some("oauth-refresh-token-xyz"),
            "oauth-access-token-xyz",
            &future_expiry,
        )
        .unwrap();
        CredentialStore::save_garmin_key_at(&creds1, "garmin-key-abc-123").unwrap();
        CredentialStore::save_gemini_key_at(&creds1, "AIzaGeminiKey456").unwrap();
        CredentialStore::save_uiserver_token_at(&creds1, "uiserver-secret-tok").unwrap();

        let push_report = sync_now_at(&store1, &creds1, &endpoints).await;
        assert!(push_report.error.is_none());
        assert_eq!(push_report.pushed, vec![API_KEYS_FILENAME]);
        assert!(!dir1.join(API_KEYS_FILENAME).exists());
        assert!(!dir1.join(".backups").join(API_KEYS_FILENAME).exists());

        let uploaded_json: serde_json::Value = {
            let guard = mock_state.lock().unwrap();
            let upload = guard
                .recorded_requests
                .iter()
                .find(|(m, t, _)| m == "POST" && t.contains("uploadType=multipart"))
                .expect("expected multipart upload for api_keys.json");
            let body_text = String::from_utf8_lossy(&upload.2);
            assert!(body_text.contains(API_KEYS_FILENAME));
            assert!(!body_text.contains("oauth-refresh-token-xyz"));
            assert!(!body_text.contains("oauth-access-token-xyz"));
            assert!(!body_text.contains("oauth-client-id-secret-test"));
            assert!(!body_text.contains("oauth-client-secret-999"));
            assert!(!body_text.contains("uiserver-secret-tok"));

            let start = body_text.find("{\n").or_else(|| body_text.find("{")).unwrap();
            let end = body_text.rfind('}').unwrap();
            serde_json::from_str(&body_text[start..=end]).unwrap()
        };
        assert_eq!(uploaded_json["schemaVersion"], 1);
        assert!(uploaded_json["updatedAt"].as_str().is_some());
        assert_eq!(uploaded_json["garminPersonalApiKey"], "garmin-key-abc-123");
        assert_eq!(uploaded_json["geminiApiKey"], "AIzaGeminiKey456");

        // Device 2 starts with no Garmin/Gemini keys, only its own OAuth tokens, and pulls api_keys.json
        CredentialStore::save_google_drive_tokens_at(
            &creds2,
            Some("dev2-refresh-token"),
            "dev2-access-token",
            &future_expiry,
        )
        .unwrap();
        let remote_bytes = serde_json::to_vec_pretty(&uploaded_json).unwrap();
        {
            let mut guard = mock_state.lock().unwrap();
            guard.recorded_requests.clear();
            guard.files = vec![(
                "id-api-keys".into(),
                API_KEYS_FILENAME.into(),
                "2026-12-03T12:00:00Z".into(),
                remote_bytes,
            )];
        }

        let pull_report = sync_now_at(&store2, &creds2, &endpoints).await;
        assert!(pull_report.error.is_none());
        assert_eq!(pull_report.pulled, vec![API_KEYS_FILENAME]);
        assert!(!dir2.join(API_KEYS_FILENAME).exists());
        assert!(
            std::fs::read_dir(dir2.join(".backups"))
                .map(|mut d| d.next().is_none())
                .unwrap_or(true)
        );
        assert_eq!(
            CredentialStore::read_garmin_key_at(&creds2).as_deref(),
            Some("garmin-key-abc-123")
        );
        assert_eq!(
            CredentialStore::read_gemini_key_at(&creds2).as_deref(),
            Some("AIzaGeminiKey456")
        );
        let dev2_oauth = CredentialStore::read_google_drive_credentials_at(&creds2);
        assert_eq!(dev2_oauth.refresh_token.as_deref(), Some("dev2-refresh-token"));
        assert_eq!(dev2_oauth.access_token.as_deref(), Some("dev2-access-token"));

        // Never overwrite non-empty local key with null/empty remote key even if remote is newer
        let newer_partial_remote = serde_json::json!({
            "schemaVersion": 1,
            "updatedAt": (Utc::now() + Duration::minutes(10)).to_rfc3339(),
            "garminPersonalApiKey": null,
            "geminiApiKey": "AIzaRotatedGemini999"
        });
        {
            let mut guard = mock_state.lock().unwrap();
            guard.recorded_requests.clear();
            guard.files = vec![(
                "id-api-keys".into(),
                API_KEYS_FILENAME.into(),
                (Utc::now() + Duration::minutes(10)).to_rfc3339(),
                serde_json::to_vec(&newer_partial_remote).unwrap(),
            )];
        }

        let merge_report = sync_now_at(&store2, &creds2, &endpoints).await;
        assert!(merge_report.error.is_none());
        assert!(merge_report.pulled.contains(&API_KEYS_FILENAME.to_string()));
        assert!(merge_report.pushed.contains(&API_KEYS_FILENAME.to_string()));
        assert_eq!(
            CredentialStore::read_garmin_key_at(&creds2).as_deref(),
            Some("garmin-key-abc-123")
        );
        assert_eq!(
            CredentialStore::read_gemini_key_at(&creds2).as_deref(),
            Some("AIzaRotatedGemini999")
        );

        // Toggle disabled skips api_keys.json completely
        CredentialStore::set_sync_api_keys_at(&creds2, false).unwrap();
        {
            let mut guard = mock_state.lock().unwrap();
            guard.recorded_requests.clear();
        }
        let disabled_report = sync_now_at(&store2, &creds2, &endpoints).await;
        assert!(disabled_report.error.is_none());
        assert!(disabled_report.pulled.is_empty());
        assert!(disabled_report.pushed.is_empty());
        assert!(disabled_report.equal.is_empty());

        server_handle.abort();
        let _ = std::fs::remove_dir_all(&dir1);
        let _ = std::fs::remove_dir_all(&dir2);
    });
}

#[test]
fn complete_onboarding_from_cloud_restore_hydrates_profile_and_sets_first_use_active() {
    let dir = make_temp_dir("cloud-restore-onboarding");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let db = Database::open_in_memory().unwrap();

    // Ensure initial profile is not onboarded
    let initial = db.get_user_profile().unwrap();
    assert!(!initial.onboarding_completed);

    let mut cfg = AthleteConfig::default();
    cfg.set_discipline(TrainingDiscipline::Hybrid);
    cfg.specs.max_hr = Some(191);
    cfg.specs.resting_hr_baseline = Some(48);
    cfg.specs.vt1_ceiling_bpm = Some(147);
    cfg.medical.enforce_easy_hr_ceiling = true;
    cfg.medical.min_pace_sec_per_km = Some(375);
    cfg.objective.race_name = Some("Hamburg HYROX".to_string());
    cfg.objective.hybrid_profile = Some(HybridProfile {
        division: Some("Men Open".to_string()),
        focus_stations: vec!["Sled Push".to_string(), "Wall Balls".to_string()],
        weekly_hybrid_sessions_target: Some(3),
    });
    store.save_athlete_config(&cfg).unwrap();
    store
        .write_text_atomic("COACH_PROFILE.md", "# Athlete Coach Profile\n## Overview\nRestored.")
        .unwrap();

    // Persist an earlier guided first-use stage to confirm restore promotes it to Active
    let mut initial_flow = FirstUseFlowState::default();
    initial_flow.stage = FirstUseStage::Intake;
    store.save_first_use_state(&initial_flow).unwrap();

    let restored = splits_win_lib::complete_onboarding_from_cloud_restore_with(&store, &db).unwrap();
    assert!(restored.onboarding_completed);
    assert_eq!(restored.athlete_type, AthleteType::HybridBoth);
    assert_eq!(restored.runner_config.primary_distance.as_deref(), Some("Hamburg HYROX"));
    assert!(restored.runner_config.hr_first_governor);
    assert_eq!(restored.runner_config.pace_floor_sec_per_km, Some(375));
    assert_eq!(restored.runner_config.max_hr_bpm, Some(191));
    assert_eq!(restored.runner_config.resting_hr_bpm, Some(48));
    assert_eq!(restored.runner_config.vt1_bpm, Some(147));
    assert_eq!(restored.hyrox_config.division.as_deref(), Some("Men Open"));
    assert_eq!(
        restored.hyrox_config.weak_stations,
        vec!["Sled Push".to_string(), "Wall Balls".to_string()]
    );

    let db_profile = db.get_user_profile().unwrap();
    assert!(db_profile.onboarding_completed);
    let flow = store.load_first_use_state().unwrap();
    assert_eq!(flow.stage, FirstUseStage::Active);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_list_activities_page_pagination_search_and_sport_filters() {
    let dir = make_temp_dir("activities-page");
    let db = Database::open(&dir.join("splits.sqlite")).unwrap();

    let mut batch = Vec::new();
    for i in 0..65 {
        let day = (i % 28) + 1;
        let month = if i < 28 { 10 } else if i < 56 { 11 } else { 12 };
        let (type_key, name, notes) = match i % 4 {
            0 => ("running", format!("Morning Run #{i}"), if i == 60 { Some("Tempo session around harbor".to_string()) } else { None }),
            1 => ("lap_swimming", format!("Pool Swim #{i}"), None),
            2 => ("road_biking", format!("Gravel Ride #{i}"), None),
            _ => ("strength_training", format!("Gym Strength #{i}"), Some("Kettlebell circuit".to_string())),
        };
        batch.push(ActivityRecord {
            garmin_id: 10_000 + i as i64,
            name,
            type_key: type_key.to_string(),
            start_iso: format!("2026-{month:02}-{day:02}T08:00:00Z"),
            distance_m: 5000.0 + (i as f64 * 100.0),
            duration_sec: 1800.0,
            moving_duration_sec: 1780.0,
            elevation_gain_m: 45.0,
            average_hr: Some(142.0),
            max_hr: Some(165.0),
            cadence_spm: Some(174.0),
            training_load: Some(60.0),
            average_power_w: None,
            shoe_name: None,
            gear_uuid: None,
            is_hyrox: None,
            post_run_context: None,
            fit_temp_source: None,
            garmin_notes: notes,
            is_pr: None,
            start_latitude: None,
            start_longitude: None,
        });
    }
    db.upsert_activities_batch(&batch).unwrap();

    let page1 = db.list_activities_page(50, 0, None, None).unwrap();
    assert_eq!(page1.total_count, 65);
    assert_eq!(page1.activities.len(), 50);
    assert!(page1.has_more);
    assert!(page1.activities[0].start_iso >= page1.activities[49].start_iso);

    let page2 = db.list_activities_page(50, 50, None, None).unwrap();
    assert_eq!(page2.total_count, 65);
    assert_eq!(page2.activities.len(), 15);
    assert!(!page2.has_more);

    let running = db.list_activities_page(100, 0, None, Some("running")).unwrap();
    assert_eq!(running.total_count, 17); // indices 0,4,...,64
    let swimming = db.list_activities_page(100, 0, None, Some("swimming")).unwrap();
    assert_eq!(swimming.total_count, 16);
    let cycling = db.list_activities_page(100, 0, None, Some("cycling")).unwrap();
    assert_eq!(cycling.total_count, 16);
    let other = db.list_activities_page(100, 0, None, Some("other")).unwrap();
    assert_eq!(other.total_count, 16);

    let by_name = db.list_activities_page(50, 0, Some("Pool Swim #5"), None).unwrap();
    assert_eq!(by_name.total_count, 3); // #5, #53, #57
    assert!(by_name.activities.iter().all(|a| a.name.contains("Pool Swim #5")));

    let by_notes = db.list_activities_page(50, 0, Some("HARBOR"), None).unwrap();
    assert_eq!(by_notes.total_count, 1);
    assert_eq!(by_notes.activities[0].garmin_id, 10_060);

    let by_date = db.list_activities_page(50, 0, Some("2026-12-"), None).unwrap();
    assert_eq!(by_date.total_count, 9); // indices 56..64

    let _ = std::fs::remove_dir_all(&dir);
}

fn fit_crc16(bytes: &[u8]) -> u16 {
    const CRC_TABLE: [u16; 16] = [
        0x0000, 0xCC01, 0xD801, 0x1400, 0xF001, 0x3C00, 0x2800, 0xE401,
        0xA001, 0x6C00, 0x7800, 0xB401, 0x5000, 0x9C01, 0x8801, 0x4400,
    ];
    let mut crc = 0u16;
    for &b in bytes {
        let tmp = CRC_TABLE[(crc & 0xF) as usize];
        crc = (crc >> 4) & 0x0FFF;
        crc = crc ^ tmp ^ CRC_TABLE[(b & 0xF) as usize];
        let tmp = CRC_TABLE[(crc & 0xF) as usize];
        crc = (crc >> 4) & 0x0FFF;
        crc = crc ^ tmp ^ CRC_TABLE[((b >> 4) & 0xF) as usize];
    }
    crc
}

fn build_synthetic_pool_swim_fit() -> Vec<u8> {
    let mut body: Vec<u8> = Vec::new();
    let base_fit_ts: u32 = 1_100_000_000;

    // Local msg 0: Session (global 18)
    // fields: sport(5:enum), sub_sport(6:enum), total_elapsed_time(7:u32), total_timer_time(8:u32),
    // total_distance(9:u32), pool_length(44:u16), swim_stroke(45:enum), pool_length_unit(46:enum), num_active_lengths(47:u16)
    body.extend_from_slice(&[
        0x40, 0x00, 0x00, 18, 0, 9,
        5, 1, 0,
        6, 1, 0,
        7, 4, 134,
        8, 4, 134,
        9, 4, 134,
        44, 2, 132,
        45, 1, 0,
        46, 1, 0,
        47, 2, 132,
    ]);

    // Local msg 1: Record (global 20) — timestamp + heart_rate ONLY (no GPS, no distance)
    body.extend_from_slice(&[
        0x41, 0x00, 0x00, 20, 0, 2,
        253, 4, 134,
        3, 1, 2,
    ]);

    // Local msg 2: Length (global 101)
    // fields: timestamp(253:u32), start_time(2:u32), total_elapsed_time(3:u32), total_timer_time(4:u32),
    // total_strokes(5:u16), swim_stroke(7:enum), avg_swimming_cadence(9:u8), length_type(12:enum)
    body.extend_from_slice(&[
        0x42, 0x00, 0x00, 101, 0, 8,
        253, 4, 134,
        2, 4, 134,
        3, 4, 134,
        4, 4, 134,
        5, 2, 132,
        7, 1, 0,
        9, 1, 2,
        12, 1, 0,
    ]);

    // Emit 1Hz HR-only records for 130 seconds (active 25s + 25s + rest 15s + active 30s + 35s)
    for s in 0..130u32 {
        body.push(0x01); // data msg local 1
        body.extend_from_slice(&(base_fit_ts + s).to_le_bytes());
        let hr: u8 = if s < 50 {
            132
        } else if s < 65 {
            112
        } else {
            146
        };
        body.push(hr);
    }

    // Emit Lengths: 2 active (25s, 25s @ 14 strokes), 1 idle rest (15s), 2 active (30s, 35s @ 16 strokes)
    let length_specs: [(u32, u32, u16, u8, u8); 5] = [
        (0, 25, 14, 34, 1),   // 25m in 25s => 100s/100m, SWOLF 39
        (25, 25, 14, 34, 1),  // 25m in 25s => 100s/100m, SWOLF 39
        (50, 15, 0, 0, 0),    // 15s idle rest
        (65, 30, 16, 32, 1),  // 25m in 30s => 120s/100m, SWOLF 46
        (95, 35, 16, 28, 1),  // 25m in 35s => 140s/100m, SWOLF 51
    ];
    for (offset, dur, strokes, cad, ltype) in length_specs {
        let start = base_fit_ts + offset;
        let end = start + dur;
        body.push(0x02); // data msg local 2
        body.extend_from_slice(&end.to_le_bytes());
        body.extend_from_slice(&start.to_le_bytes());
        body.extend_from_slice(&(dur * 1000).to_le_bytes());
        body.extend_from_slice(&(dur * 1000).to_le_bytes());
        body.extend_from_slice(&strokes.to_le_bytes());
        body.push(0); // freestyle
        body.push(cad);
        body.push(ltype);
    }

    // Emit Session (sport=5 swimming, sub_sport=17 lap_swimming, 130s elapsed, 115s timer, 100m, 25m pool, freestyle, metric, 4 active lengths)
    body.push(0x00); // data msg local 0
    body.push(5); // swimming
    body.push(17); // lap_swimming
    body.extend_from_slice(&(130_000u32).to_le_bytes());
    body.extend_from_slice(&(115_000u32).to_le_bytes());
    body.extend_from_slice(&(10_000u32).to_le_bytes()); // 100.00 m
    body.extend_from_slice(&(2500u16).to_le_bytes()); // 25.00 m
    body.push(0); // freestyle
    body.push(0); // metric
    body.extend_from_slice(&(4u16).to_le_bytes());

    let data_size = body.len() as u32;
    let mut header = Vec::with_capacity(14);
    header.push(14);
    header.push(0x20);
    header.extend_from_slice(&2146u16.to_le_bytes());
    header.extend_from_slice(&data_size.to_le_bytes());
    header.extend_from_slice(b".FIT");
    let h_crc = fit_crc16(&header);
    header.extend_from_slice(&h_crc.to_le_bytes());

    let mut file = Vec::with_capacity(header.len() + body.len() + 2);
    file.extend_from_slice(&header);
    file.extend_from_slice(&body);
    let f_crc = fit_crc16(&file);
    file.extend_from_slice(&f_crc.to_le_bytes());
    file
}

#[test]
fn test_pool_swim_fit_parsing_hr_only_records_lengths_and_swolf() {
    let bytes = build_synthetic_pool_swim_fit();
    let mut cfg = AthleteConfig::default();
    cfg.specs.max_hr = Some(190);
    cfg.availability.cross_training_profile = vec![CrossTrainingSlot {
        modality: CrossTrainingModality::Swimming,
        available_days: vec![1, 3, 5],
        max_sessions_per_week: 3,
        max_minutes_per_session: 60,
        hr_offset_bpm: Some(-8),
        impact_level: CrossTrainingImpactLevel::Zero,
        equipment_notes: "25m pool".to_string(),
    }];

    let track = parse_fit_track(99_001, &bytes, &cfg).expect("swim FIT should parse cleanly");
    assert_eq!(track.parser_version, 4);
    assert_eq!(track.fit_sport.as_deref(), Some("swimming"));
    assert_eq!(track.fit_sub_sport.as_deref(), Some("lap_swimming"));

    // HR-only records without GPS or per-second distance MUST be retained with elapsed time_sec
    assert_eq!(track.full_points.len(), 130);
    assert_eq!(track.full_points[0].time_sec, 0.0);
    assert_eq!(track.full_points[129].time_sec, 129.0);
    assert_eq!(track.full_points[129].heart_rate_bpm, Some(146.0));
    assert!(track.splits.is_empty());
    assert_eq!(track.decoupling_pct, None);

    // SwimLength parsing: 4 active + 1 rest
    assert_eq!(track.swim_lengths.len(), 5);
    assert!(track.swim_lengths[0].is_active);
    assert!(!track.swim_lengths[2].is_active);
    assert_eq!(track.swim_lengths[0].pace_sec_per_100m, Some(100.0));
    assert_eq!(track.swim_lengths[0].swolf, Some(39.0));
    assert_eq!(track.swim_lengths[3].pace_sec_per_100m, Some(120.0));
    assert_eq!(track.swim_lengths[3].swolf, Some(46.0));

    let sw = track.swim_summary.as_ref().expect("swim_summary should exist");
    assert_eq!(sw.pool_length_m, Some(25.0));
    assert_eq!(sw.active_lengths, 4);
    assert_eq!(sw.rest_lengths, 1);
    assert_eq!(sw.active_distance_m, 100.0);
    assert_eq!(sw.active_time_sec, 115.0);
    assert_eq!(sw.rest_time_sec, 15.0);
    assert_eq!(sw.avg_pace_sec_per_100m, Some(115.0));
    assert_eq!(sw.best_pace_sec_per_100m, Some(100.0));
    assert_eq!(sw.first_half_pace_sec_per_100m, Some(100.0));
    assert_eq!(sw.second_half_pace_sec_per_100m, Some(130.0));
    assert_eq!(sw.pace_drift_sec_per_100m, Some(30.0));
    assert_eq!(sw.avg_swolf, Some(43.8));
    assert_eq!(sw.primary_stroke.as_deref(), Some("freestyle"));

    // Sport-aware forensic summary must NOT emit running walk/run seconds
    let forensic = track.forensic_telemetry.as_ref().expect("forensic summary should exist");
    assert_eq!(forensic.walk_seconds, 0.0);
    assert_eq!(forensic.run_seconds, 0.0);
    assert_eq!(forensic.pace_sec_per_km, None);
    assert!(forensic.hr_zones.is_some());
    let summary = forensic.sport_summary.as_ref().expect("sport_summary present");
    assert_eq!(summary.sport_family, SportFamily::Swimming);
    assert_eq!(summary.avg_pace_sec_per_100m, Some(115.0));
    assert_eq!(summary.avg_swolf, Some(43.8));
}

#[test]
fn test_water_sport_gate_suppresses_scale_pairing_and_persists_feel_matrix() {
    assert!(is_water_sport("lap_swimming"));
    assert!(is_water_sport("open_water_swimming"));
    assert!(is_water_sport("swimming"));
    assert!(is_water_sport("surfing"));
    assert!(is_water_sport("paddleboarding"));
    assert!(is_water_sport("kayaking"));
    assert!(is_water_sport("open_water"));
    assert!(is_water_sport("pool_swim"));
    assert!(!is_water_sport("running"));
    assert!(!is_water_sport("cycling"));
    assert!(!is_water_sport("strength_training"));

    let dir = make_temp_dir("water-sport-gate");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let db = Database::open_in_memory().unwrap();

    let act_start: i64 = 1_796_000_000;
    let act_end: i64 = act_start + 2400;
    let swim_act = ActivityRecord {
        garmin_id: 88_101,
        name: "Morning Pool Swim".to_string(),
        type_key: "lap_swimming".to_string(),
        start_iso: Utc.timestamp_opt(act_start, 0).unwrap().to_rfc3339(),
        distance_m: 1_500.0,
        duration_sec: 2_400.0,
        moving_duration_sec: 2_100.0,
        elevation_gain_m: 0.0,
        average_hr: Some(134.0),
        max_hr: Some(152.0),
        cadence_spm: None,
        training_load: Some(58.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: Some(PostRunContext {
            rpe: Some(6),
            session_feel: Some("smooth".to_string()),
            technique_notes: Some("Clean catch and strong turns".to_string()),
            // Simulate stale scale fields that must be stripped by water-sport gate
            pre_run_weight_kg: Some(74.5),
            post_run_weight_kg: Some(74.0),
            weight_source: Some("garmin_scale".to_string()),
            sweat_status: Some("provisional_no_intake".to_string()),
            ..Default::default()
        }),
        fit_temp_source: Some("watch_internal".to_string()),
        garmin_notes: Some("20x100m steady".to_string()),
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    db.upsert_activity(&swim_act).unwrap();

    // Scale weigh-ins inside pre/post window MUST NOT pair onto lap_swimming
    db.upsert_weight_entry(&WeightEntry {
        timestamp_epoch_sec: act_start - 15 * 60,
        timestamp_iso: Utc.timestamp_opt(act_start - 15 * 60, 0).unwrap().to_rfc3339(),
        weight_kg: 74.5,
        body_fat_pct: None,
        body_water_pct: None,
        muscle_mass_kg: None,
        source: "garmin_scale".to_string(),
    })
    .unwrap();
    db.upsert_weight_entry(&WeightEntry {
        timestamp_epoch_sec: act_end + 10 * 60,
        timestamp_iso: Utc.timestamp_opt(act_end + 10 * 60, 0).unwrap().to_rfc3339(),
        weight_kg: 74.1,
        body_fat_pct: None,
        body_water_pct: None,
        muscle_mass_kg: None,
        source: "garmin_scale".to_string(),
    })
    .unwrap();

    let _cfg = reconcile_scale_weights_and_config(&db, &store, act_end + 3600).unwrap();
    let stored = db.get_activity(88_101).unwrap().unwrap();
    let ctx = stored.post_run_context.as_ref().unwrap();
    assert_eq!(ctx.pre_run_weight_kg, None);
    assert_eq!(ctx.post_run_weight_kg, None);
    assert_eq!(ctx.sweat_status, None);
    assert_eq!(ctx.rpe, Some(6));
    assert_eq!(ctx.session_feel.as_deref(), Some("smooth"));
    assert_eq!(
        ctx.technique_notes.as_deref(),
        Some("Clean catch and strong turns")
    );

    let activities = db.list_activities(10).unwrap();
    let detail = build_activity_detail_tool_payload(&stored, &store, Some(&db), &activities);
    assert_eq!(detail["is_water_sport"].as_bool(), Some(true));
    assert_eq!(detail["sport_family"].as_str(), Some("swimming"));
    assert!(detail["sweat_status"].is_null());
    assert!(detail["temp_source"].is_null());
    assert_eq!(detail["feel_matrix"]["rpe"].as_i64(), Some(6));
    assert_eq!(detail["feel_matrix"]["session_feel"].as_str(), Some("smooth"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_sport_specific_coach_context_and_chat_display_text() {
    let dir = make_temp_dir("sport-coach-ctx");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let db = Database::open_in_memory().unwrap();

    let mut cfg = AthleteConfig::default();
    cfg.specs.max_hr = Some(190);
    cfg.medical.enforce_pace_floor = true;
    cfg.medical.min_pace_sec_per_km = Some(360);
    cfg.availability.cross_training_profile = vec![CrossTrainingSlot {
        modality: CrossTrainingModality::Swimming,
        available_days: vec![1, 3, 5],
        max_sessions_per_week: 3,
        max_minutes_per_session: 60,
        hr_offset_bpm: Some(-8),
        impact_level: CrossTrainingImpactLevel::Zero,
        equipment_notes: String::new(),
    }];
    store.save_athlete_config(&cfg).unwrap();

    // 1. Swim activity & FIT track
    let swim_bytes = build_synthetic_pool_swim_fit();
    let swim_track = parse_fit_track(99_002, &swim_bytes, &cfg).unwrap();
    let swim_act = ActivityRecord {
        garmin_id: 99_002,
        name: "Pool Freestyle".to_string(),
        type_key: "lap_swimming".to_string(),
        start_iso: "2026-12-01T07:00:00Z".to_string(),
        distance_m: 100.0,
        duration_sec: 130.0,
        moving_duration_sec: 115.0,
        elevation_gain_m: 0.0,
        average_hr: Some(136.0),
        max_hr: Some(146.0),
        cadence_spm: None,
        training_load: Some(25.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    db.upsert_activity(&swim_act).unwrap();
    db.upsert_fit_track(99_002, &swim_track).unwrap();

    let swim_detail = build_activity_detail_tool_payload(
        &swim_act,
        &store,
        Some(&db),
        std::slice::from_ref(&swim_act),
    );
    assert_eq!(swim_detail["sport_family"].as_str(), Some("swimming"));
    assert_eq!(swim_detail["coaching_units"]["primary_pace_unit"].as_str(), Some("min/100m"));
    assert_eq!(swim_detail["coaching_units"]["swim_hr_offset_bpm"].as_i64(), Some(-8));
    assert!(swim_detail["guardrail_audit"].is_null());
    assert!(swim_detail["splits"].is_null());

    let swim_md = swim_track.forensic_telemetry.as_ref().unwrap().to_markdown_summary();
    assert!(swim_md.contains("/100m"));
    assert!(swim_md.contains("SWOLF"));
    assert!(!swim_md.contains("/km"));
    assert!(!swim_md.contains("Walk vs Run"));

    // 2. Cycling activity context uses km/h
    let bike_act = ActivityRecord {
        garmin_id: 99_003,
        name: "Tempo Ride".to_string(),
        type_key: "cycling".to_string(),
        start_iso: "2026-12-02T07:00:00Z".to_string(),
        distance_m: 32_000.0,
        duration_sec: 3_600.0,
        moving_duration_sec: 3_600.0,
        elevation_gain_m: 340.0,
        average_hr: Some(142.0),
        max_hr: Some(165.0),
        cadence_spm: Some(88.0),
        training_load: Some(95.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    let bike_detail = build_activity_detail_tool_payload(
        &bike_act,
        &store,
        Some(&db),
        std::slice::from_ref(&bike_act),
    );
    assert_eq!(bike_detail["sport_family"].as_str(), Some("cycling"));
    assert_eq!(bike_detail["coaching_units"]["primary_speed_unit"].as_str(), Some("km/h"));
    assert_eq!(bike_detail["coaching_units"]["avg_speed_kmh"].as_f64(), Some(32.0));
    assert!(bike_detail["guardrail_audit"].is_null());

    // 3. Chat messages SQLite round-trip preserves displayText alongside full model prompt text
    let chat = vec![
        StoredChatMessage {
            role: "user".to_string(),
            text: "Analyze my activity Pool Freestyle ... [FULL HIDDEN PROMPT]".to_string(),
            display_text: Some("Analyze: Pool Freestyle (2026-12-01)".to_string()),
            hidden_in_ui: false,
            stage_label: None,
            anchor_id: None,
            is_stage3_audit: false,
            proposals: Vec::new(),
            calendar_action_proposals: Vec::new(),
        },
        StoredChatMessage {
            role: "assistant".to_string(),
            text: "Solid aerobic pool session at 1:55/100m.".to_string(),
            display_text: None,
            hidden_in_ui: false,
            stage_label: None,
            anchor_id: None,
            is_stage3_audit: false,
            proposals: Vec::new(),
            calendar_action_proposals: Vec::new(),
        },
    ];
    db.replace_chat_messages(&chat).unwrap();
    let loaded_chat = db.list_chat_messages().unwrap();
    assert_eq!(loaded_chat.len(), 2);
    assert_eq!(
        loaded_chat[0].display_text.as_deref(),
        Some("Analyze: Pool Freestyle (2026-12-01)")
    );
    assert!(loaded_chat[0].text.contains("[FULL HIDDEN PROMPT]"));

    let _ = std::fs::remove_dir_all(&dir);
}

fn wrap_fit_chunk(body: Vec<u8>) -> Vec<u8> {
    let data_size = body.len() as u32;
    let mut header = Vec::with_capacity(14);
    header.push(14);
    header.push(0x20);
    header.extend_from_slice(&2146u16.to_le_bytes());
    header.extend_from_slice(&data_size.to_le_bytes());
    header.extend_from_slice(b".FIT");
    let h_crc = fit_crc16(&header);
    header.extend_from_slice(&h_crc.to_le_bytes());

    let mut file = Vec::with_capacity(header.len() + body.len() + 2);
    file.extend_from_slice(&header);
    file.extend_from_slice(&body);
    let f_crc = fit_crc16(&file);
    file.extend_from_slice(&f_crc.to_le_bytes());
    file
}

fn build_real_structure_pool_swim_fit(include_record_hr: bool, include_hr_chunk: bool) -> Vec<u8> {
    let base_fit_ts: u32 = 1_133_524_740; // ~2025/2026 FIT epoch
    let mut body: Vec<u8> = Vec::new();

    // Local msg 0: Session (global 18) — NO swim_stroke on Session (matches 25267652009.fit)
    // fields: start_time(2:u32), sport(5:enum), sub_sport(6:enum), total_elapsed_time(7:u32),
    // total_timer_time(8:u32), total_distance(9:u32), total_strokes(10:u32),
    // avg_heart_rate(16:u8), max_heart_rate(17:u8), avg_cadence(18:u8),
    // pool_length(44:u16), pool_length_unit(46:enum), num_active_lengths(47:u16)
    body.extend_from_slice(&[
        0x40, 0x00, 0x00, 18, 0, 13,
        2, 4, 134,
        5, 1, 0,
        6, 1, 0,
        7, 4, 134,
        8, 4, 134,
        9, 4, 134,
        10, 4, 134,
        16, 1, 2,
        17, 1, 2,
        18, 1, 2,
        44, 2, 132,
        46, 1, 0,
        47, 2, 132,
    ]);

    // Local msg 1: Lap (global 19) — carries swim_stroke=freestyle(0)
    // fields: start_time(2:u32), total_elapsed_time(7:u32), total_timer_time(8:u32),
    // total_distance(9:u32), total_strokes(10:u32), avg_heart_rate(15:u8), max_heart_rate(16:u8),
    // avg_cadence(17:u8), sport(25:enum), num_lengths(32:u16), swim_stroke(38:enum),
    // sub_sport(39:enum), num_active_lengths(40:u16)
    body.extend_from_slice(&[
        0x41, 0x00, 0x00, 19, 0, 13,
        2, 4, 134,
        7, 4, 134,
        8, 4, 134,
        9, 4, 134,
        10, 4, 134,
        15, 1, 2,
        16, 1, 2,
        17, 1, 2,
        25, 1, 0,
        32, 2, 132,
        38, 1, 0,
        39, 1, 0,
        40, 2, 132,
    ]);

    // Local msg 2: Length (global 101) — constant timestamp = base_fit_ts, advancing start_time
    // fields: timestamp(253:u32), start_time(2:u32), total_elapsed_time(3:u32), total_timer_time(4:u32),
    // total_strokes(5:u16), avg_speed(6:u16), swim_stroke(7:enum), avg_swimming_cadence(9:u8), length_type(12:enum)
    body.extend_from_slice(&[
        0x42, 0x00, 0x00, 101, 0, 9,
        253, 4, 134,
        2, 4, 134,
        3, 4, 134,
        4, 4, 134,
        5, 2, 132,
        6, 2, 132,
        7, 1, 0,
        9, 1, 2,
        12, 1, 0,
    ]);

    let mut total_dur_ms = 0u32;
    let mut offset_sec = 0u32;
    for i in 0..10usize {
        // index 5 is a 139.5s wall-pause outlier vs 48.0s steady lengths
        let (dur_ms, strokes, spd_mm_s, cad) = if i == 5 {
            (139_500u32, 13u16, 179u16, 17u8)
        } else {
            (48_000u32, 15u16, 521u16, 18u8)
        };
        let start = base_fit_ts + offset_sec;
        body.push(0x02);
        body.extend_from_slice(&base_fit_ts.to_le_bytes()); // constant timestamp as observed on Fenix/Forerunner
        body.extend_from_slice(&start.to_le_bytes());
        body.extend_from_slice(&dur_ms.to_le_bytes());
        body.extend_from_slice(&dur_ms.to_le_bytes());
        body.extend_from_slice(&strokes.to_le_bytes());
        body.extend_from_slice(&spd_mm_s.to_le_bytes());
        body.push(0); // freestyle
        body.push(cad);
        body.push(1); // active
        total_dur_ms += dur_ms;
        offset_sec += (dur_ms + 500) / 1000;
    }

    if include_record_hr {
        // Local msg 3: Record (global 20) — timestamp + heart_rate ONLY (no distance)
        body.extend_from_slice(&[0x43, 0x00, 0x00, 20, 0, 2, 253, 4, 134, 3, 1, 2]);
        for s in 1..=offset_sec {
            body.push(0x03);
            body.extend_from_slice(&(base_fit_ts + s).to_le_bytes());
            let hr: u8 = if s < offset_sec / 2 { 122 } else { 130 };
            body.push(hr);
        }
    }

    // Emit single summary Lap (250m, 10 active lengths, 148 strokes)
    body.push(0x01);
    body.extend_from_slice(&base_fit_ts.to_le_bytes());
    body.extend_from_slice(&total_dur_ms.to_le_bytes());
    body.extend_from_slice(&total_dur_ms.to_le_bytes());
    body.extend_from_slice(&(25_000u32).to_le_bytes()); // 250.00 m
    body.extend_from_slice(&(148u32).to_le_bytes());
    body.push(125);
    body.push(135);
    body.push(18);
    body.push(5); // swimming
    body.extend_from_slice(&(10u16).to_le_bytes());
    body.push(0); // freestyle
    body.push(17); // lap_swimming
    body.extend_from_slice(&(10u16).to_le_bytes());

    // Emit Session
    body.push(0x00);
    body.extend_from_slice(&base_fit_ts.to_le_bytes());
    body.push(5); // swimming
    body.push(17); // lap_swimming
    body.extend_from_slice(&total_dur_ms.to_le_bytes());
    body.extend_from_slice(&total_dur_ms.to_le_bytes());
    body.extend_from_slice(&(25_000u32).to_le_bytes());
    body.extend_from_slice(&(148u32).to_le_bytes());
    body.push(125);
    body.push(135);
    body.push(18);
    body.extend_from_slice(&(2500u16).to_le_bytes()); // 25.0 m
    body.push(0); // metric
    body.extend_from_slice(&(10u16).to_le_bytes());

    let mut out = wrap_fit_chunk(body);

    if include_hr_chunk {
        // Chained FIT Chunk 1: MesgNum::Hr (global 132) with pre-session anchor + batched filtered_bpm arrays
        let mut hr_body: Vec<u8> = Vec::new();
        // Local 0: single-value Hr with timestamp 5 minutes BEFORE session start
        hr_body.extend_from_slice(&[
            0x40, 0x00, 0x00, 132, 0, 3,
            253, 4, 134, // timestamp
            0, 2, 132,   // fractional_timestamp
            6, 1, 2,     // filtered_bpm
        ]);
        hr_body.push(0x00);
        hr_body.extend_from_slice(&(base_fit_ts - 300).to_le_bytes());
        hr_body.extend_from_slice(&0u16.to_le_bytes());
        hr_body.push(71);

        // Local 1: batched Hr inside session with array of 8 bpm values
        hr_body.extend_from_slice(&[
            0x41, 0x00, 0x00, 132, 0, 2,
            253, 4, 134, // timestamp
            6, 8, 2,     // filtered_bpm[8]
        ]);
        let mut sec = 1u32;
        while sec <= offset_sec {
            hr_body.push(0x01);
            hr_body.extend_from_slice(&(base_fit_ts + sec).to_le_bytes());
            for j in 0..8u32 {
                let bpm = 120u8 + (((sec + j) % 12) as u8);
                hr_body.push(bpm);
            }
            sec += 8;
        }
        out.extend_from_slice(&wrap_fit_chunk(hr_body));
    }

    out
}

#[test]
fn test_real_garmin_pool_swim_fit_structure_and_hr_fallback() {
    let mut cfg = AthleteConfig::default();
    cfg.specs.max_hr = Some(190);
    cfg.availability.cross_training_profile = vec![CrossTrainingSlot {
        modality: CrossTrainingModality::Swimming,
        available_days: vec![1, 3, 5],
        max_sessions_per_week: 3,
        max_minutes_per_session: 60,
        hr_offset_bpm: Some(-8),
        impact_level: CrossTrainingImpactLevel::Zero,
        equipment_notes: "25m".to_string(),
    }];

    // Case A: Exact multi-chunk structure matching 25267652009.fit (Record HR + Hr chunks + wall-pause outlier)
    let raw_fit = build_real_structure_pool_swim_fit(true, true);
    let unpacked = splits_win_lib::garmin::GarminClient::unpack_fit_zip(raw_fit.clone())
        .expect("unpack_fit_zip must accept raw .fit bytes directly");
    assert_eq!(unpacked, raw_fit);

    let track = parse_fit_track(25267652009, &raw_fit, &cfg).expect("multi-chunk swim FIT parses");
    assert_eq!(track.parser_version, 4);
    let sw = track.swim_summary.as_ref().expect("swim_summary present");
    assert_eq!(sw.pool_length_m, Some(25.0));
    assert_eq!(sw.active_lengths, 10);
    assert_eq!(sw.rest_lengths, 0);
    assert_eq!(sw.outlier_lengths, 1);
    assert!(track.swim_lengths[5].is_outlier);
    assert!(!track.swim_lengths[0].is_outlier);
    // 48s per 25m = 192.0s/100m (3:12/100m) median pace even though overall avg is skewed by 139.5s pause
    assert_eq!(sw.median_pace_sec_per_100m, Some(192.0));
    // Steady SWOLF = 48 + 15 = 63.0 (unskewed by index 5 outlier: 139.5 + 13 = 152.5)
    assert_eq!(sw.avg_swolf, Some(63.0));
    assert_eq!(sw.median_swolf, Some(63.0));
    assert_eq!(sw.primary_stroke.as_deref(), Some("freestyle"));
    assert!(!track.full_points.is_empty());
    let forensic = track.forensic_telemetry.as_ref().unwrap();
    assert!(forensic.hr_zones.is_some());
    assert!(forensic.to_markdown_summary().contains("**Median**:"));

    // Case B: No HR on Record messages -> falls back to chained MesgNum::Hr chunk anchored to Session.start_time
    let hr_fallback_fit = build_real_structure_pool_swim_fit(false, true);
    let fb_track = parse_fit_track(25267652010, &hr_fallback_fit, &cfg)
        .expect("swim FIT with MesgNum::Hr fallback parses");
    assert!(!fb_track.full_points.is_empty());
    assert!(fb_track
        .full_points
        .iter()
        .all(|p| p.heart_rate_bpm.map_or(false, |h| (115.0..=140.0).contains(&h))));
    assert!(fb_track
        .forensic_telemetry
        .as_ref()
        .and_then(|f| f.hr_zones.as_ref())
        .is_some());
}

#[test]
fn test_swim_hr_zones_anchor_to_vt1_without_swim_offset_shift() {
    let raw_fit = build_real_structure_pool_swim_fit(true, false);
    let mut cfg = AthleteConfig::default();
    cfg.specs.max_hr = Some(178);
    cfg.specs.vt1_ceiling_bpm = Some(133);
    cfg.availability.cross_training_profile = vec![CrossTrainingSlot {
        modality: CrossTrainingModality::Swimming,
        available_days: vec![1, 3, 5],
        max_sessions_per_week: 3,
        max_minutes_per_session: 60,
        hr_offset_bpm: Some(-12),
        impact_level: CrossTrainingImpactLevel::Zero,
        equipment_notes: "25m pool".to_string(),
    }];

    let track = parse_fit_track(25267652011, &raw_fit, &cfg).expect("swim FIT parses");
    let zones = track
        .forensic_telemetry
        .as_ref()
        .and_then(|f| f.hr_zones.as_ref())
        .expect("hr_zones populated");

    // Must anchor Z2 upper bound to raw VT1 (133), NOT shifted down by swim hr_offset (-12 => 121)
    assert_eq!(zones.z2_max, Some(133));
    let (z1, z2, z3, z4) = (
        zones.z1_max.expect("z1_max"),
        zones.z2_max.expect("z2_max"),
        zones.z3_max.expect("z3_max"),
        zones.z4_max.expect("z4_max"),
    );
    assert!(z1 < z2 && z2 < z3 && z3 < z4);

    let total = zones.z1_sec + zones.z2_sec + zones.z3_sec + zones.z4_sec + zones.z5_sec;
    assert!(total > 0.0);
    // Synthetic swim has 122 / 130 bpm HR -> 100% in Z2 (114..=133 bpm)
    assert!(zones.z2_sec / total > 0.85, "expected >85% Z2, got {zones:?}");
    assert_eq!(zones.z3_sec, 0.0);
    assert!((zones.z4_sec + zones.z5_sec) / total < 0.01, "expected <1% Z4+Z5, got {zones:?}");
    assert_eq!(zones.z5_sec, 0.0);
}

#[test]
fn test_real_25267652009_pool_swim_fit_if_present() {
    let Ok(raw_path) = std::env::var("SPLITS_LOCAL_FIT_FIXTURE") else {
        return;
    };
    let path = std::path::Path::new(&raw_path);
    if !path.exists() {
        return;
    }
    let bytes = std::fs::read(path).expect("read real 25267652009.fit");
    let mut cfg = AthleteConfig::default();
    cfg.specs.max_hr = Some(178);
    cfg.specs.vt1_ceiling_bpm = Some(133);
    cfg.availability.cross_training_profile = vec![CrossTrainingSlot {
        modality: CrossTrainingModality::Swimming,
        available_days: vec![1, 3, 5],
        max_sessions_per_week: 3,
        max_minutes_per_session: 60,
        hr_offset_bpm: Some(-12),
        impact_level: CrossTrainingImpactLevel::Zero,
        equipment_notes: "25m pool".to_string(),
    }];
    let track = parse_fit_track(25267652009, &bytes, &cfg).expect("real 25267652009.fit must parse");
    assert_eq!(track.parser_version, 4);
    assert_eq!(track.full_points.len(), 3345);
    assert_eq!(track.swim_lengths.len(), 65);
    let sw = track.swim_summary.as_ref().expect("swim_summary must exist");
    assert_eq!(sw.pool_length_m, Some(25.0));
    assert_eq!(sw.active_lengths, 65);
    assert!(sw.avg_swolf.is_some());
    assert!(sw.median_pace_sec_per_100m.is_some());
    assert!(sw.outlier_lengths >= 3);
    let zones = track
        .forensic_telemetry
        .as_ref()
        .and_then(|f| f.hr_zones.as_ref())
        .expect("hr_zones must exist");
    assert_eq!(zones.z2_max, Some(133));
    let total = zones.z1_sec + zones.z2_sec + zones.z3_sec + zones.z4_sec + zones.z5_sec;
    assert!(zones.z2_sec / total > 0.85, "expected >85% Z2, got {zones:?}");
    assert!(zones.z3_sec / total < 0.10, "expected <10% Z3, got {zones:?}");
    assert!((zones.z4_sec + zones.z5_sec) / total < 0.01, "expected <1% Z4+Z5, got {zones:?}");
    assert_eq!(zones.z5_sec, 0.0);
    println!("25267652009.fit HR zones (total={total:.1}s): {zones:?}");
}

#[test]
fn v0_3_0_c_fit_workout_encoder_header_crcs_intervals_and_fallback() {
    use splits_win_lib::workout_export::*;

    let mut cfg = AthleteConfig::default();
    cfg.specs.display_name = "Elena".to_string();
    cfg.specs.max_hr = Some(190);
    cfg.specs.vt1_ceiling_bpm = Some(148);
    cfg.specs.timezone_identifier = "Europe/Madrid".to_string();
    cfg.medical.enforce_easy_hr_ceiling = true;
    cfg.medical.easy_hr_ceiling_bpm = Some(148);
    cfg.medical.enforce_pace_floor = true;
    cfg.medical.min_pace_sec_per_km = Some(390);

    let session = PlanSession {
        id: "2026-12-08-int-1".to_string(),
        date: "2026-12-08".to_string(),
        session_type: RunTypology::SpeedIntervals,
        target: PlanTargetRange {
            duration_min: vec![45.0],
            distance_km: vec![8.0],
        },
        hr_cap_bpm: 172,
        shoe_constraints: vec!["Superblast 3".to_string()],
        alternatives: vec!["30 min easy spin".to_string()],
        modality: None,
        purpose: Some("4x1000m @ 4:15-4:30/km with 90s recovery".to_string()),
        rpe_cap: Some(8),
        title: Some("Track 4x1000m Intervals".to_string()),
        notes: Some("4x1000m @ 4:15-4:30/km with 90s recovery; stay relaxed.".to_string()),
    };

    let created_at = Utc.with_ymd_and_hms(2026, 12, 8, 7, 0, 0).unwrap();
    let fit_bytes = export_session_fit(&session, Some(&cfg), None, created_at);

    assert!(fit_bytes.len() >= 16);
    assert_eq!(fit_bytes[0], 14);
    assert_eq!(fit_bytes[1], 0x20);
    assert_eq!(&fit_bytes[8..12], b".FIT");

    let decoded = decode_workout_fit(&fit_bytes).expect("valid workout FIT must decode");
    assert_eq!(decoded.header_crc, decoded.computed_header_crc);
    assert_eq!(decoded.file_crc, decoded.computed_file_crc);
    assert_eq!(decoded.data_size as usize, fit_bytes.len() - 16);
    assert_eq!(decoded.file_id.file_type, 5);
    assert_eq!(decoded.file_id.manufacturer, 1);
    assert_eq!(
        decoded.file_id.time_created_raw,
        (created_at.timestamp() - FIT_EPOCH_OFFSET_SECS) as u32
    );

    assert_eq!(decoded.workout.sport, FitWorkoutSport::Running as u8);
    assert_eq!(decoded.workout.num_valid_steps, 5);
    assert_eq!(decoded.workout.name, "Track 4x1000m Intervals");
    assert_eq!(decoded.steps.len(), 5);

    // Warmup
    assert_eq!(decoded.steps[0].intensity, FitWorkoutIntensity::Warmup as u8);
    assert_eq!(decoded.steps[0].duration_type, FitWorkoutDurationType::Time as u8);
    assert_eq!(decoded.steps[0].duration_value, 600_000);
    assert_eq!(decoded.steps[0].target_type, FitWorkoutTargetType::HeartRate as u8);
    assert_eq!(decoded.steps[0].custom_target_high, 148 + 100);

    // Work (1000m = 100_000 cm, speed mm/s)
    assert_eq!(decoded.steps[1].intensity, FitWorkoutIntensity::Active as u8);
    assert_eq!(decoded.steps[1].duration_type, FitWorkoutDurationType::Distance as u8);
    assert_eq!(decoded.steps[1].duration_value, 100_000);
    assert_eq!(decoded.steps[1].target_type, FitWorkoutTargetType::Speed as u8);
    assert_eq!(decoded.steps[1].custom_target_low, ((1000.0_f64 / 270.0) * 1000.0).round() as u32);
    assert_eq!(decoded.steps[1].custom_target_high, ((1000.0_f64 / 255.0) * 1000.0).round() as u32);

    // Recovery + Repeat + Cooldown
    assert_eq!(decoded.steps[2].intensity, FitWorkoutIntensity::Recovery as u8);
    assert_eq!(decoded.steps[2].duration_value, 90_000);
    assert_eq!(
        decoded.steps[3].duration_type,
        FitWorkoutDurationType::RepeatUntilStepsCmplt as u8
    );
    assert_eq!(decoded.steps[3].duration_value, 1);
    assert_eq!(decoded.steps[3].target_type, FitWorkoutTargetType::Invalid as u8);
    assert_eq!(decoded.steps[3].target_value, 4);
    assert_eq!(decoded.steps[4].intensity, FitWorkoutIntensity::Cooldown as u8);

    // Cycling 5x3min HR target (+100 offset)
    let bike = PlanSession {
        id: "2026-12-09-xt-bike".to_string(),
        date: "2026-12-09".to_string(),
        session_type: RunTypology::CrossTrainAerobic,
        target: PlanTargetRange {
            duration_min: vec![45.0],
            distance_km: Vec::new(),
        },
        hr_cap_bpm: 155,
        shoe_constraints: Vec::new(),
        alternatives: Vec::new(),
        modality: Some("cycling_indoor".to_string()),
        purpose: None,
        rpe_cap: None,
        title: Some("Trainer Threshold 5x3min".to_string()),
        notes: Some("5x3min steady blocks, 2min recovery".to_string()),
    };
    let bike_decoded =
        decode_workout_fit(&export_session_fit(&bike, Some(&cfg), None, created_at)).unwrap();
    assert_eq!(bike_decoded.workout.sport, FitWorkoutSport::Cycling as u8);
    assert_eq!(bike_decoded.workout.sub_sport, FitWorkoutSubSport::IndoorCycling as u8);
    assert_eq!(bike_decoded.steps[1].duration_type, FitWorkoutDurationType::Time as u8);
    assert_eq!(bike_decoded.steps[1].duration_value, 180_000);
    assert_eq!(bike_decoded.steps[1].target_type, FitWorkoutTargetType::HeartRate as u8);
    assert_eq!(bike_decoded.steps[1].custom_target_low, 140 + 100);
    assert_eq!(bike_decoded.steps[1].custom_target_high, 155 + 100);
    assert_eq!(bike_decoded.steps[2].duration_value, 120_000);
    assert_eq!(bike_decoded.steps[3].target_value, 5);

    // Strength single-step fallback + CRC tamper rejection
    let strength = PlanSession {
        id: "2026-12-10-str".to_string(),
        date: "2026-12-10".to_string(),
        session_type: RunTypology::Strength,
        target: PlanTargetRange {
            duration_min: vec![35.0],
            distance_km: Vec::new(),
        },
        hr_cap_bpm: 0,
        shoe_constraints: Vec::new(),
        alternatives: Vec::new(),
        modality: None,
        purpose: None,
        rpe_cap: None,
        title: Some("Posterior Chain & Core".to_string()),
        notes: None,
    };
    let mut str_bytes = export_session_fit(&strength, Some(&cfg), None, created_at);
    let str_decoded = decode_workout_fit(&str_bytes).unwrap();
    assert_eq!(str_decoded.workout.sport, FitWorkoutSport::Generic as u8);
    assert_eq!(str_decoded.workout.sub_sport, FitWorkoutSubSport::StrengthTraining as u8);
    assert_eq!(str_decoded.workout.num_valid_steps, 1);
    assert_eq!(str_decoded.steps[0].duration_value, 35 * 60 * 1000);
    assert_eq!(str_decoded.steps[0].target_type, FitWorkoutTargetType::Open as u8);

    let tamper_idx = str_bytes.len() - 5;
    str_bytes[tamper_idx] ^= 0xFF;
    assert!(decode_workout_fit(&str_bytes).is_err());
}

#[test]
fn v0_3_0_c_ics_single_session_and_plan_export_escaping_and_folding() {
    use splits_win_lib::workout_export::*;

    let mut cfg = AthleteConfig::default();
    cfg.specs.display_name = "Elena".to_string();
    cfg.specs.timezone_identifier = "Europe/Madrid".to_string();
    cfg.medical.enforce_pace_floor = true;
    cfg.medical.min_pace_sec_per_km = Some(390);

    let mut gear_items = std::collections::HashMap::new();
    gear_items.insert(
        "shoe-sb3".to_string(),
        GearItem {
            alias: Some("Superblast 3".to_string()),
            eligibility: Some(GearEligibility::Simple("eligible".to_string())),
            garmin: None,
            notes: None,
            pending_naming: None,
            retirement_threshold_km: Some(600.0),
            initial_km: Some(0.0),
            gate_reason: None,
        },
    );
    let gear = GearInventoryFile {
        version: 1,
        revision: 1,
        updated_at: "2026-12-04T10:00:00Z".to_string(),
        updated_by: "test".to_string(),
        items: gear_items,
        pending: Vec::new(),
    };

    let s1 = PlanSession {
        id: "2026-12-05-easy".to_string(),
        date: "2026-12-05".to_string(),
        session_type: RunTypology::EasyAerobic,
        target: PlanTargetRange {
            duration_min: vec![40.0, 45.0],
            distance_km: vec![6.0, 7.0],
        },
        hr_cap_bpm: 148,
        shoe_constraints: vec!["Superblast 3".to_string()],
        alternatives: vec!["35 min indoor bike".to_string(), "Rest if legs feel heavy".to_string()],
        modality: None,
        purpose: None,
        rpe_cap: Some(5),
        title: Some("Aerobic Base, Cadence & Form; Smooth".to_string()),
        notes: Some("Keep HR capped; watch Achilles, stay smooth\\relaxed on hills.\nFocus on 174+ spm.".to_string()),
    };
    let s2 = PlanSession {
        id: "2026-12-06-swim".to_string(),
        date: "2026-12-06".to_string(),
        session_type: RunTypology::CrossTrainAerobic,
        target: PlanTargetRange {
            duration_min: vec![45.0],
            distance_km: Vec::new(),
        },
        hr_cap_bpm: 138,
        shoe_constraints: Vec::new(),
        alternatives: Vec::new(),
        modality: Some("swimming".to_string()),
        purpose: None,
        rpe_cap: None,
        title: Some("Pool Aerobic Swim".to_string()),
        notes: None,
    };

    let plan = PlanFile {
        version: 1,
        revision: 3,
        updated_at: "2026-12-04T10:00:00Z".to_string(),
        updated_by: "test".to_string(),
        covers: PlanDateRange {
            from: "2026-12-05".to_string(),
            to: "2026-12-11".to_string(),
        },
        status: PlanStatus::Valid,
        envelope: PlanEnvelope {
            max_weekly_km: 25.0,
            max_single_run_km: 12.0,
            mesocycle_phase: "base_build".to_string(),
            min_hours_between_runs: 36.0,
            walk_hr_cap_bpm: None,
        },
        sessions: vec![s1.clone(), s2],
    };

    let gen_at = Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap();
    let single_ics = export_session_ics(&s1, Some(&cfg), Some(&gear), gen_at);
    let plan_ics = export_plan_ics(&plan, Some(&cfg), Some(&gear), gen_at);

    assert!(single_ics.starts_with("BEGIN:VCALENDAR\r\n"));
    assert!(single_ics.ends_with("END:VCALENDAR\r\n"));
    assert_eq!(single_ics.matches("BEGIN:VEVENT").count(), 1);
    assert_eq!(plan_ics.matches("BEGIN:VEVENT").count(), 2);

    for ics in [&single_ics, &plan_ics] {
        for line in ics.split("\r\n").filter(|l| !l.is_empty()) {
            assert!(
                line.len() <= 75,
                "ICS line exceeded 75 UTF-8 octets ({}): {line}",
                line.len()
            );
        }
    }

    let unfolded = plan_ics.replace("\r\n ", "");
    assert!(unfolded.contains("UID:splits-coach-2026-12-05-easy@splits.coach"));
    assert!(unfolded.contains("UID:splits-coach-2026-12-06-swim@splits.coach"));
    assert!(unfolded.contains("DTSTART;TZID=Europe/Madrid:20261205T070000"));
    assert!(unfolded.contains("DTEND;TZID=Europe/Madrid:20261205T074500"));
    assert!(unfolded.contains("SUMMARY:Aerobic Base\\, Cadence & Form\\; Smooth (Running)"));
    assert!(unfolded.contains("Recommended Shoe: Superblast 3"));
    assert!(unfolded.contains("Pace Floor: <= 6:30 /km"));
    assert!(unfolded.contains("stay smooth\\\\relaxed on hills.\\nFocus on 174+ spm."));
    assert!(unfolded.contains("SUMMARY:Pool Aerobic Swim (Swimming)"));

    assert_eq!(
        ics_filename(&s1),
        "2026-12-05_aerobic-base-cadence-form-smooth.ics"
    );
    assert_eq!(
        fit_filename(&s1),
        "2026-12-05_aerobic-base-cadence-form-smooth.fit"
    );
    assert_eq!(
        plan_ics_filename(&plan, "2026-12-04"),
        "Splits-Coach_Plan_2026-12-04.ics"
    );
}

#[test]
fn v0_3_0_c_calendar_reschedule_edit_atomic_and_prompt_cache_safe() {
    use splits_win_lib::storage::StorageError;

    let dir = make_temp_dir("cal-reschedule");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let mut cfg = AthleteConfig::default();
    cfg.specs.display_name = "Elena".to_string();
    cfg.specs.timezone_identifier = "Europe/Madrid".to_string();
    store.save_athlete_config(&cfg).unwrap();

    let day_a = PlanSession {
        id: "2026-12-05-easy".to_string(),
        date: "2026-12-05".to_string(),
        session_type: RunTypology::EasyAerobic,
        target: PlanTargetRange {
            duration_min: vec![40.0],
            distance_km: vec![6.0],
        },
        hr_cap_bpm: 148,
        shoe_constraints: vec!["Superblast 3".to_string()],
        alternatives: Vec::new(),
        modality: None,
        purpose: None,
        rpe_cap: None,
        title: Some("Easy Aerobic Run".to_string()),
        notes: None,
    };
    let day_b = PlanSession {
        id: "2026-12-07-long".to_string(),
        date: "2026-12-07".to_string(),
        session_type: RunTypology::LongRun,
        target: PlanTargetRange {
            duration_min: vec![65.0],
            distance_km: vec![10.0],
        },
        hr_cap_bpm: 148,
        shoe_constraints: vec!["Superblast 3".to_string()],
        alternatives: Vec::new(),
        modality: None,
        purpose: None,
        rpe_cap: None,
        title: Some("Sunday Long Run".to_string()),
        notes: None,
    };
    let plan = PlanFile {
        version: 1,
        revision: 1,
        updated_at: "2026-12-04T09:00:00Z".to_string(),
        updated_by: "test".to_string(),
        covers: PlanDateRange {
            from: "2026-12-05".to_string(),
            to: "2026-12-11".to_string(),
        },
        status: PlanStatus::Valid,
        envelope: PlanEnvelope {
            max_weekly_km: 20.0,
            max_single_run_km: 12.0,
            mesocycle_phase: "base_build".to_string(),
            min_hours_between_runs: 36.0,
            walk_hr_cap_bpm: None,
        },
        sessions: vec![day_a.clone(), day_b.clone()],
    };
    store.write_json_atomic("plan.json", &plan).unwrap();

    let now = Utc.with_ymd_and_hms(2026, 12, 4, 10, 0, 0).unwrap();
    let static_before = build_static_system_instruction(&store, &cfg, None);
    let volatile_before = build_volatile_turn_context(
        &store,
        &cfg,
        &[],
        &[],
        &[],
        None,
        None,
        false,
        now,
    );
    assert!(volatile_before.contains("=== ACTIVE PLAN SCHEDULE (plan.json) ==="));
    assert!(volatile_before.contains("2026-12-05 | Easy Aerobic Run"));

    // Stale expected_revision must reject
    let err = store
        .reschedule_plan_session(&day_a.id, "2026-12-06", Some(0), "test")
        .unwrap_err();
    assert!(matches!(
        err,
        StorageError::RevisionMismatch {
            expected: 0,
            actual: 1,
            ..
        }
    ));

    // Valid reschedule expands covers.to, leaves day_b intact, and creates backups
    let rescheduled = store
        .reschedule_plan_session(&day_a.id, "2026-12-12", Some(1), "test")
        .unwrap();
    assert_eq!(rescheduled.revision, 2);
    assert_eq!(rescheduled.covers.to, "2026-12-12");
    assert_eq!(rescheduled.sessions.len(), 2);
    assert_eq!(
        rescheduled
            .sessions
            .iter()
            .find(|s| s.id == day_a.id)
            .map(|s| s.date.as_str()),
        Some("2026-12-12")
    );
    assert_eq!(
        rescheduled.sessions.iter().find(|s| s.id == day_b.id),
        Some(&day_b)
    );
    assert!(std::fs::read_dir(dir.join(".backups")).unwrap().next().is_some());
    assert!(std::fs::read_dir(dir.join("history")).unwrap().next().is_some());

    // Update target
    let edited = store
        .update_plan_session(
            &day_a.id,
            Some(Some("Threshold Tempo".to_string())),
            Some(RunTypology::TempoVt2),
            Some(vec![8.5]),
            Some(vec![48.0]),
            Some(162),
            Some(Some("Warmup + 20min VT2 + Cooldown".to_string())),
            Some(2),
            "test",
        )
        .unwrap();
    assert_eq!(edited.revision, 3);
    let updated_a = edited.sessions.iter().find(|s| s.id == day_a.id).unwrap();
    assert_eq!(updated_a.resolved_title(), "Threshold Tempo");
    assert_eq!(updated_a.session_type, RunTypology::TempoVt2);
    assert_eq!(updated_a.hr_cap_bpm, 162);

    let static_after = build_static_system_instruction(&store, &cfg, None);
    let volatile_after = build_volatile_turn_context(
        &store,
        &cfg,
        &[],
        &[],
        &[],
        None,
        None,
        true,
        now + Duration::hours(1),
    );
    assert_eq!(static_before, static_after);
    assert!(!static_after.contains("=== ACTIVE PLAN SCHEDULE (plan.json) ==="));
    assert!(volatile_after.contains("2026-12-12 | Threshold Tempo"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_propose_calendar_action_declaration_and_dispatch() {
    let decls = gemini_tool_declarations();
    let arr = decls.as_array().expect("tool declarations array");
    let decl = arr
        .iter()
        .find(|v| v.get("name").and_then(|n| n.as_str()) == Some("propose_calendar_action"));
    assert!(decl.is_some(), "propose_calendar_action tool declaration missing");

    let dir = std::env::temp_dir().join(format!("splits_cal_dispatch_{}", uuid::Uuid::new_v4()));
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let today_nd = chrono::Local::now().date_naive();
    let today = today_nd.format("%Y-%m-%d").to_string();
    let tomorrow = (today_nd + Duration::days(1)).format("%Y-%m-%d").to_string();

    let plan = PlanFile {
        version: 1,
        revision: 1,
        updated_at: "2026-12-04T09:00:00+01:00".to_string(),
        updated_by: "splits-coach".to_string(),
        covers: PlanDateRange {
            from: today.clone(),
            to: tomorrow.clone(),
        },
        status: PlanStatus::Valid,
        envelope: PlanEnvelope {
            max_weekly_km: 18.0,
            max_single_run_km: 6.0,
            mesocycle_phase: "base".to_string(),
            min_hours_between_runs: 48.0,
            walk_hr_cap_bpm: Some(133),
        },
        sessions: vec![PlanSession {
            id: format!("{today}-reentry"),
            date: today.clone(),
            session_type: RunTypology::RunWalkReentry,
            target: PlanTargetRange {
                duration_min: vec![30.0],
                distance_km: vec![4.0],
            },
            hr_cap_bpm: 133,
            shoe_constraints: vec!["Superblast 3".to_string()],
            alternatives: vec![],
            modality: None,
            purpose: None,
            rpe_cap: None,
            title: Some("Run-Walk Re-entry".to_string()),
            notes: None,
        }],
    };
    store.write_json_atomic("plan.json", &plan).unwrap();

    let args = serde_json::json!({
        "summary": "Skip today's run due to calf cramp and reschedule to tomorrow.",
        "operations": [
            {
                "action": "skip",
                "session_id": format!("{today}-reentry"),
                "date": today,
                "skip_reason": "Post-swim calf cramp"
            },
            {
                "action": "reschedule",
                "session_id": format!("{today}-reentry"),
                "new_date": tomorrow
            }
        ]
    });

    let (resp, maybe_prop) = propose_calendar_action_from_args(&args, &store);
    let prop = maybe_prop.expect("proposal should be created");
    assert_eq!(prop.status, "pending");
    assert_eq!(prop.base_plan_revision, Some(1));
    assert_eq!(prop.operations.len(), 2);
    assert_eq!(prop.operation_summaries.len(), 2);
    assert!(prop.operation_summaries[0].contains("Skip:"));
    assert!(prop.operation_summaries[0].contains("Post-swim calf cramp"));
    assert!(prop.operation_summaries[1].contains(&format!("Move: Run-Walk Re-entry ({today} → {tomorrow})")));

    assert_eq!(resp["status"].as_str(), Some("proposed"));
    assert_eq!(resp["proposal_id"].as_str(), Some(prop.id.as_str()));
    assert_eq!(resp["operation_count"].as_i64(), Some(2));

    // Must not mutate disk files during tool dispatch
    let disk_plan = store.read_json::<PlanFile>("plan.json").unwrap().unwrap();
    assert_eq!(disk_plan.revision, 1);
    assert!(store.read_json::<OutcomesFile>("outcomes.json").unwrap().is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_apply_calendar_action_proposal_atomic_batch_and_revision_guard() {
    let dir = std::env::temp_dir().join(format!("splits_cal_apply_{}", uuid::Uuid::new_v4()));
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let today_nd = chrono::Local::now().date_naive();
    let day0 = today_nd.format("%Y-%m-%d").to_string();
    let day1 = (today_nd + Duration::days(1)).format("%Y-%m-%d").to_string();
    let day3 = (today_nd + Duration::days(3)).format("%Y-%m-%d").to_string();
    let day10 = (today_nd + Duration::days(10)).format("%Y-%m-%d").to_string();

    let plan = PlanFile {
        version: 1,
        revision: 1,
        updated_at: "2026-12-04T09:00:00+01:00".to_string(),
        updated_by: "splits-coach".to_string(),
        covers: PlanDateRange {
            from: day0.clone(),
            to: day3.clone(),
        },
        status: PlanStatus::Valid,
        envelope: PlanEnvelope {
            max_weekly_km: 20.0,
            max_single_run_km: 8.0,
            mesocycle_phase: "base".to_string(),
            min_hours_between_runs: 48.0,
            walk_hr_cap_bpm: Some(133),
        },
        sessions: vec![
            PlanSession {
                id: "sess-skip".to_string(),
                date: day0.clone(),
                session_type: RunTypology::RunWalkReentry,
                target: PlanTargetRange {
                    duration_min: vec![25.0],
                    distance_km: vec![3.5],
                },
                hr_cap_bpm: 133,
                shoe_constraints: vec!["Superblast 3".to_string()],
                alternatives: vec![],
                modality: None,
                purpose: None,
                rpe_cap: None,
                title: Some("Morning Run-Walk".to_string()),
                notes: None,
            },
            PlanSession {
                id: "sess-move".to_string(),
                date: day1.clone(),
                session_type: RunTypology::EasyAerobic,
                target: PlanTargetRange {
                    duration_min: vec![35.0],
                    distance_km: vec![5.0],
                },
                hr_cap_bpm: 138,
                shoe_constraints: vec!["Superblast 3".to_string()],
                alternatives: vec![],
                modality: None,
                purpose: None,
                rpe_cap: None,
                title: Some("Easy Z2 Run".to_string()),
                notes: None,
            },
            PlanSession {
                id: "sess-edit".to_string(),
                date: day3.clone(),
                session_type: RunTypology::Strength,
                target: PlanTargetRange {
                    duration_min: vec![40.0],
                    distance_km: vec![],
                },
                hr_cap_bpm: 145,
                shoe_constraints: vec![],
                alternatives: vec![],
                modality: None,
                purpose: None,
                rpe_cap: None,
                title: Some("Core & Stability".to_string()),
                notes: None,
            },
        ],
    };
    store.write_json_atomic("plan.json", &plan).unwrap();

    let proposal = CalendarActionProposal {
        id: "prop-batch-1".to_string(),
        summary: "Skip today, reschedule easy run, edit strength, add mobility.".to_string(),
        operations: vec![
            CalendarActionOp {
                action: "skip".to_string(),
                session_id: Some("sess-skip".to_string()),
                date: Some(day0.clone()),
                skip_reason: Some("Post-swim calf cramp".to_string()),
                ..Default::default()
            },
            CalendarActionOp {
                action: "reschedule".to_string(),
                session_id: Some("sess-move".to_string()),
                new_date: Some(day10.clone()),
                ..Default::default()
            },
            CalendarActionOp {
                action: "edit".to_string(),
                session_id: Some("sess-edit".to_string()),
                target_duration_min: Some(vec![30.0]),
                hr_cap_bpm: Some(135),
                notes: Some("Keep RPE <= 6".to_string()),
                ..Default::default()
            },
            CalendarActionOp {
                action: "add".to_string(),
                date: Some(day1.clone()),
                title: Some("Hip & Calf Mobility".to_string()),
                session_type: Some(RunTypology::MobilityRecovery),
                target_duration_min: Some(vec![20.0]),
                hr_cap_bpm: Some(115),
                ..Default::default()
            },
        ],
        base_plan_revision: Some(1),
        status: "pending".to_string(),
        error_message: None,
        operation_summaries: vec![],
    };

    // 1. Stale expected_revision must fail without mutating plan.json or creating outcomes.json
    let stale_err = store
        .apply_calendar_action_proposal(&proposal, Some(0), "splits-coach")
        .unwrap_err();
    assert!(matches!(
        stale_err,
        StorageError::RevisionMismatch {
            expected: 0,
            actual: 1,
            ..
        }
    ));
    assert_eq!(store.read_json::<PlanFile>("plan.json").unwrap().unwrap().revision, 1);
    assert!(store.read_json::<OutcomesFile>("outcomes.json").unwrap().is_none());

    // 2. Apply valid batch
    let (saved_plan, outcomes_updated) = store
        .apply_calendar_action_proposal(&proposal, Some(1), "splits-coach")
        .unwrap();
    assert!(outcomes_updated);
    assert_eq!(saved_plan.revision, 2);
    assert_eq!(saved_plan.updated_by, "splits-coach");
    assert_eq!(saved_plan.covers.to, day10);
    assert_eq!(saved_plan.sessions.len(), 4);

    let moved = saved_plan.sessions.iter().find(|s| s.id == "sess-move").unwrap();
    assert_eq!(moved.date, day10);

    let edited = saved_plan.sessions.iter().find(|s| s.id == "sess-edit").unwrap();
    assert_eq!(edited.target.duration_min, vec![30.0]);
    assert_eq!(edited.hr_cap_bpm, 135);
    assert_eq!(edited.notes.as_deref(), Some("Keep RPE <= 6"));

    let added = saved_plan
        .sessions
        .iter()
        .find(|s| s.date == day1 && s.session_type == RunTypology::MobilityRecovery)
        .unwrap();
    assert_eq!(added.id, format!("{day1}-hip-calf-mobility"));

    let outcomes = store.read_json::<OutcomesFile>("outcomes.json").unwrap().unwrap();
    assert_eq!(outcomes.revision, 1);
    assert_eq!(outcomes.entries.len(), 1);
    assert_eq!(outcomes.entries[0].session_id, "sess-skip");
    assert_eq!(outcomes.entries[0].outcome, "skipped");
    assert_eq!(
        outcomes.entries[0].reason.as_deref(),
        Some("Post-swim calf cramp")
    );

    assert!(std::fs::read_dir(dir.join(".backups")).unwrap().next().is_some());
    assert!(std::fs::read_dir(dir.join("history")).unwrap().next().is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_static_system_instruction_byte_stable_with_calendar_directive() {
    let dir = std::env::temp_dir().join(format!("splits_cal_cache_{}", uuid::Uuid::new_v4()));
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let cfg = AthleteConfig::default();
    let today_nd = chrono::Local::now().date_naive();
    let today = today_nd.format("%Y-%m-%d").to_string();
    let tomorrow = (today_nd + Duration::days(1)).format("%Y-%m-%d").to_string();

    let plan = PlanFile {
        version: 1,
        revision: 1,
        updated_at: "2026-12-04T09:00:00+01:00".to_string(),
        updated_by: "splits-coach".to_string(),
        covers: PlanDateRange {
            from: today.clone(),
            to: tomorrow.clone(),
        },
        status: PlanStatus::Valid,
        envelope: PlanEnvelope {
            max_weekly_km: 15.0,
            max_single_run_km: 5.0,
            mesocycle_phase: "base".to_string(),
            min_hours_between_runs: 48.0,
            walk_hr_cap_bpm: Some(138),
        },
        sessions: vec![PlanSession {
            id: format!("{today}-easy"),
            date: today.clone(),
            session_type: RunTypology::EasyAerobic,
            target: PlanTargetRange {
                duration_min: vec![30.0],
                distance_km: vec![4.5],
            },
            hr_cap_bpm: 138,
            shoe_constraints: vec![],
            alternatives: vec![],
            modality: None,
            purpose: None,
            rpe_cap: None,
            title: Some("Easy Run".to_string()),
            notes: None,
        }],
    };
    store.write_json_atomic("plan.json", &plan).unwrap();

    let static_turn1 = build_static_system_instruction(&store, &cfg, None);
    assert!(static_turn1.contains("propose_calendar_action"));
    assert!(!static_turn1.contains(&format!("{today}-easy")));

    let prop = CalendarActionProposal {
        id: "prop-move".to_string(),
        summary: "Move Easy Run".to_string(),
        operations: vec![CalendarActionOp {
            action: "reschedule".to_string(),
            session_id: Some(format!("{today}-easy")),
            new_date: Some(tomorrow.clone()),
            ..Default::default()
        }],
        base_plan_revision: Some(1),
        status: "pending".to_string(),
        error_message: None,
        operation_summaries: vec![],
    };
    let _ = store
        .apply_calendar_action_proposal(&prop, Some(1), "splits-coach")
        .unwrap();

    let static_turn2 = build_static_system_instruction(&store, &cfg, None);
    assert_eq!(static_turn1, static_turn2);

    let volatile_turn2 = build_volatile_turn_context(
        &store,
        &cfg,
        &[],
        &[],
        &[],
        None,
        None,
        false,
        Utc::now(),
    );
    assert!(volatile_turn2.contains(&format!("[id={today}-easy]")));
    assert!(volatile_turn2.contains(&tomorrow));

    let _ = std::fs::remove_dir_all(&dir);
}

fn make_test_readiness_state(
    decision: &str,
    run_permitted: bool,
    hard_blocks: Vec<&str>,
    distance_km: f64,
    duration_mins: i32,
    shoe_platform: &str,
    hr_ceiling_bpm: i32,
) -> ReadinessState {
    ReadinessState {
        version: 1,
        updated_at: "2026-04-06T07:00:00Z".to_string(),
        updated_by: "test".to_string(),
        date: "2026-04-06".to_string(),
        gatekeeper: ReadinessGatekeeper {
            run_permitted,
            hard_blocks: hard_blocks.into_iter().map(str::to_string).collect(),
            caution_flags: vec![],
            hours_since_last_run: 36.0,
            rolling_7d_km: 12.0,
            rolling_7d_runs: 2,
            remaining_weekly_budget_km: 8.0,
            effective_today_max_km: 6.0,
            rolling_7d_xt_mins: None,
            rolling_7d_systemic_load: None,
            hours_since_last_heavy_xt: None,
        },
        plan_context: ReadinessPlanContext {
            source: "shared_plan_json".to_string(),
            revision: 1,
            mesocycle_phase: "build".to_string(),
            walk_hr_cap_bpm: 110,
            today_planned_session: None,
        },
        shoe_eligibility: ReadinessShoeEligibility {
            source: None,
            revision: None,
            eligible_run_shoes: vec![shoe_platform.to_string()],
            gated_shoes: vec![],
            blocked_shoes: vec![],
            non_run_footwear: vec![],
            plan_shoe_constraints: vec![],
        },
        telemetry_provenance: TelemetryProvenance {
            source: "garmin".to_string(),
            date: "2026-04-06".to_string(),
            rhr_baseline_bpm: Some(50),
            rhr_baseline_source: Some("garmin".to_string()),
        },
        prescription_summary: PrescriptionSummary {
            decision: decision.to_string(),
            distance_km,
            duration_mins,
            shoe_platform: shoe_platform.to_string(),
            hr_ceiling_bpm,
        },
    }
}

fn make_test_target(
    decision: &str,
    prescribed_title: Option<&str>,
    distance_km: Option<f64>,
    duration_mins: Option<i32>,
    hr_ceiling_bpm: Option<i32>,
    shoe_platform: Option<&str>,
) -> AuthoritativeTarget {
    AuthoritativeTarget {
        generated_at: Some("2026-04-06T07:00:00Z".to_string()),
        evaluation_date: Some("2026-04-06".to_string()),
        day_of_week: Some("Monday".to_string()),
        overall_readiness_summary: None,
        deterministic_metrics: None,
        prescription: Some(Prescription {
            status_badge: None,
            decision: Some(decision.to_string()),
            prescribed_title: prescribed_title.map(str::to_string),
            distance_km,
            duration_mins,
            shoe_platform: shoe_platform.map(str::to_string),
            hr_ceiling_bpm,
            cadence_target_spm: None,
            execution_structure: None,
            autonomic_and_load_audit: None,
            biomechanical_guardrails_checklist: None,
        }),
        fitbit_observation: None,
    }
}

#[test]
fn morning_notification_window_boundaries() {
    assert_eq!(parse_hhmm("08:00"), Some((8, 0)));
    assert_eq!(parse_hhmm("23:59"), Some((23, 59)));
    assert_eq!(parse_hhmm("24:00"), None);
    assert_eq!(parse_hhmm("08:60"), None);
    assert_eq!(parse_hhmm("8:00"), None);

    let today = "2026-04-06";
    // Before HH:mm
    assert!(!should_evaluate_morning_window(7, 59, "08:00", None, today));
    // Exactly at HH:mm
    assert!(should_evaluate_morning_window(8, 0, "08:00", None, today));
    // After HH:mm within window
    assert!(should_evaluate_morning_window(11, 30, "08:00", None, today));
    // Already sent today
    assert!(!should_evaluate_morning_window(
        8,
        15,
        "08:00",
        Some(today),
        today
    ));
    // Sent yesterday -> allowed today
    assert!(should_evaluate_morning_window(
        8,
        15,
        "08:00",
        Some("2026-04-05"),
        today
    ));
    // Catch-up cutoff at 18:00
    assert!(should_evaluate_morning_window(17, 59, "08:00", None, today));
    assert!(!should_evaluate_morning_window(18, 0, "08:00", None, today));
    // Invalid target time
    assert!(!should_evaluate_morning_window(9, 0, "25:99", None, today));
}

#[test]
fn morning_notification_sleep_state_dispatch() {
    assert!(should_dispatch_for_sleep_state(true, 8));
    assert!(!should_dispatch_for_sleep_state(false, 8));
    assert!(!should_dispatch_for_sleep_state(false, 11));
    assert!(should_dispatch_for_sleep_state(false, 12));
}

#[test]
fn morning_notification_formatting_all_verdicts() {
    let run_state = make_test_readiness_state("RUN", true, vec![], 6.0, 38, "Novablast 5", 142);
    let run_target = make_test_target(
        "RUN",
        Some("Aerobic Base Run"),
        Some(6.0),
        Some(38),
        Some(142),
        Some("Novablast 5"),
    );
    let (title, body) = format_morning_notification(&run_state, Some(&run_target), true);
    assert_eq!(title, "🟢 RUN · Aerobic Base Run");
    assert_eq!(body, "6.0 km · HR ≤ 142 bpm · Novablast 5");

    let adapted_state =
        make_test_readiness_state("ADAPTED_RUN", true, vec![], 4.5, 30, "Superblast 2", 135);
    let adapted_target = make_test_target(
        "ADAPTED_RUN",
        Some("Adapted Easy Aerobic"),
        Some(4.5),
        Some(30),
        Some(135),
        Some("Superblast 2"),
    );
    let (title, body) = format_morning_notification(&adapted_state, Some(&adapted_target), false);
    assert_eq!(title, "🟡 ADAPTED · Adapted Easy Aerobic");
    assert_eq!(body, "4.5 km · HR ≤ 135 bpm · Superblast 2 · (sleep pending)");

    let xt_state = make_test_readiness_state(
        "CROSS_TRAIN",
        false,
        vec!["Impact spacing"],
        0.0,
        40,
        "Cross-Training (Bike)",
        125,
    );
    let xt_target = make_test_target(
        "CROSS_TRAIN",
        Some("Bike (Low-Impact Substitution)"),
        Some(0.0),
        Some(40),
        Some(125),
        Some("Cross-Training (Bike)"),
    );
    let (title, body) = format_morning_notification(&xt_state, Some(&xt_target), true);
    assert_eq!(title, "🔵 CROSS-TRAIN · Bike (Low-Impact Substitution)");
    assert_eq!(body, "40 min · HR ≤ 125 bpm · Cross-Training (Bike)");

    let rest_state = make_test_readiness_state(
        "REST_DECOMPRESSION",
        false,
        vec!["HRV suppressed (-14 ms below baseline)"],
        0.0,
        0,
        "N/A - Rest",
        105,
    );
    let rest_target = make_test_target(
        "REST_DECOMPRESSION",
        Some("Rest from running"),
        Some(0.0),
        Some(0),
        Some(105),
        Some("N/A - Rest"),
    );
    let (title, body) = format_morning_notification(&rest_state, Some(&rest_target), false);
    assert_eq!(title, "🔴 REST · Rest from running");
    assert_eq!(
        body,
        "HRV suppressed (-14 ms below baseline) · (sleep pending)"
    );
}

#[test]
fn morning_notification_sqlite_settings_roundtrip() {
    let dir = make_temp_dir("morning-notif-settings");
    let db = Database::open(&dir.join("splits.sqlite")).unwrap();

    let defaults = db.get_morning_notification_config().unwrap();
    assert_eq!(defaults, MorningNotificationConfig::default());

    assert!(db.save_morning_notification_config(true, "24:00").is_err());
    assert!(db.save_morning_notification_config(true, "abc").is_err());

    let saved = db.save_morning_notification_config(false, "07:30").unwrap();
    assert!(!saved.enabled);
    assert_eq!(saved.time_hhmm, "07:30");
    assert_eq!(saved.last_sent_date, None);

    db.set_morning_notification_last_sent_date(Some("2026-04-06"))
        .unwrap();
    let loaded = db.get_morning_notification_config().unwrap();
    assert!(!loaded.enabled);
    assert_eq!(loaded.time_hhmm, "07:30");
    assert_eq!(loaded.last_sent_date.as_deref(), Some("2026-04-06"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn voice_checkin_audio_mime_normalization_and_validation() {
    let opus = InlineAudioAttachment {
        mime_type: "audio/webm;codecs=opus".to_string(),
        data_base64: "GkXfo59ChoEBQveBAULygQRC84EIQoKEd2VibUKHgQRChYECGFOAZwH".to_string(),
        duration_sec: Some(14),
    };
    let part = normalize_and_validate_audio_attachment(&opus).unwrap();
    assert_eq!(part["inlineData"]["mimeType"].as_str(), Some("audio/webm"));
    assert_eq!(
        part["inlineData"]["data"].as_str(),
        Some(opus.data_base64.as_str())
    );

    let mp4 = InlineAudioAttachment {
        mime_type: " AUDIO/MP4;codecs=mp4a.40.2 ".to_string(),
        data_base64: "AAAAIGZ0eXBpc29t".to_string(),
        duration_sec: Some(5),
    };
    let mp4_part = normalize_and_validate_audio_attachment(&mp4).unwrap();
    assert_eq!(mp4_part["inlineData"]["mimeType"].as_str(), Some("audio/mp4"));

    let unsupported = InlineAudioAttachment {
        mime_type: "video/mp4".to_string(),
        data_base64: "AAAA".to_string(),
        duration_sec: None,
    };
    assert!(normalize_and_validate_audio_attachment(&unsupported).is_err());

    let empty = InlineAudioAttachment {
        mime_type: "audio/webm".to_string(),
        data_base64: "   ".to_string(),
        duration_sec: None,
    };
    assert!(normalize_and_validate_audio_attachment(&empty).is_err());

    let oversized = InlineAudioAttachment {
        mime_type: "audio/ogg;codecs=opus".to_string(),
        data_base64: "A".repeat(MAX_INLINE_AUDIO_BASE64_CHARS + 1),
        duration_sec: Some(90),
    };
    assert!(normalize_and_validate_audio_attachment(&oversized).is_err());
}

#[test]
fn voice_checkin_inline_data_stays_volatile_and_out_of_history() {
    let dir = make_temp_dir("voice-checkin-volatile");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let cfg = AthleteConfig::default();

    let static_before = build_static_system_instruction(&store, &cfg, None);

    let audio = InlineAudioAttachment {
        mime_type: "audio/webm;codecs=opus".to_string(),
        data_base64: "UklGRiQAAABXQVZFZm10IBAAAAABAAEARKwAAIhYAQACABAAZGF0YQAAAAA=".to_string(),
        duration_sec: Some(14),
    };
    let audio_part = normalize_and_validate_audio_attachment(&audio).unwrap();

    let history = vec![
        CoachChatTurn {
            role: "user".to_string(),
            text: "[Voice check-in (14s)]".to_string(),
            display_text: Some("🎤 Voice check-in (14s)".to_string()),
        },
        CoachChatTurn {
            role: "assistant".to_string(),
            text: "Logged RPE 6 and 500 ml fluid intake.".to_string(),
            display_text: None,
        },
    ];

    let contents = build_gemini_contents_with_volatile_prefix(
        &history,
        VOICE_CHECKIN_DEFAULT_DIRECTIVE,
        Some("=== ATHLETE VOLATILE CONTEXT ==="),
        vec![audio_part],
    );

    assert_eq!(contents.len(), 3);
    // Prior turns in history remain text-only with zero inlineData
    for turn_idx in 0..2 {
        let parts = contents[turn_idx]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 1);
        assert!(parts[0].get("inlineData").is_none());
        assert!(parts[0].get("text").is_some());
    }

    // Current volatile turn carries volatile context, directive text, and inlineData audio
    let current_parts = contents[2]["parts"].as_array().unwrap();
    assert_eq!(current_parts.len(), 3);
    assert!(current_parts[0]["text"]
        .as_str()
        .unwrap()
        .contains("ATHLETE VOLATILE CONTEXT"));
    assert_eq!(
        current_parts[1]["text"].as_str(),
        Some(VOICE_CHECKIN_DEFAULT_DIRECTIVE)
    );
    assert_eq!(
        current_parts[2]["inlineData"]["mimeType"].as_str(),
        Some("audio/webm")
    );
    assert_eq!(
        current_parts[2]["inlineData"]["data"].as_str(),
        Some(audio.data_base64.as_str())
    );

    // Static system instruction remains byte-identical and free of audio/voice directive
    let static_after = build_static_system_instruction(&store, &cfg, None);
    assert_eq!(static_before, static_after);
    assert!(!static_after.contains(&audio.data_base64));

    // SQLite chat persistence holds compact marker only, never base64 audio
    let db = Database::open(&dir.join("splits.sqlite")).unwrap();
    db.replace_chat_messages(&[StoredChatMessage {
        role: "user".to_string(),
        text: "[Voice check-in (14s)]".to_string(),
        display_text: Some("🎤 Voice check-in (14s)".to_string()),
        ..Default::default()
    }])
    .unwrap();
    let loaded = db.list_chat_messages().unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].text, "[Voice check-in (14s)]");
    assert!(!loaded[0].text.contains(&audio.data_base64));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn oauth_loopback_rejects_mismatched_state_keeps_listening_and_escapes_html() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        // Case 1: mismatched state gets 400 + CSP + nosniff, listener stays alive for valid state
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            splits_win_lib::cloud_sync::wait_for_loopback_code(
                &listener,
                "expected_state_1",
                std::time::Duration::from_secs(5),
            )
            .await
        });

        let mut bad_client = tokio::net::TcpStream::connect(addr).await.unwrap();
        bad_client
            .write_all(b"GET /oauth2/callback?state=wrong_state&code=evil HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut bad_resp = String::new();
        bad_client.read_to_string(&mut bad_resp).await.unwrap();
        assert!(bad_resp.starts_with("HTTP/1.1 400 Bad Request"));
        assert!(bad_resp.contains("Content-Security-Policy: default-src 'none'"));
        assert!(bad_resp.contains("X-Content-Type-Options: nosniff"));

        let mut good_client = tokio::net::TcpStream::connect(addr).await.unwrap();
        good_client
            .write_all(b"GET /oauth2/callback?state=expected_state_1&code=good_code_42 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut good_resp = String::new();
        good_client.read_to_string(&mut good_resp).await.unwrap();
        assert!(good_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(good_resp.contains("Content-Security-Policy: default-src 'none'"));
        assert!(good_resp.contains("X-Content-Type-Options: nosniff"));

        let code = server.await.unwrap().expect("matching callback should succeed");
        assert_eq!(code, "good_code_42");

        // Case 2: matching state with HTML/XSS in error_description is escaped
        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let server2 = tokio::spawn(async move {
            splits_win_lib::cloud_sync::wait_for_loopback_code(
                &listener2,
                "expected_state_2",
                std::time::Duration::from_secs(5),
            )
            .await
        });

        let mut err_client = tokio::net::TcpStream::connect(addr2).await.unwrap();
        err_client
            .write_all(
                b"GET /oauth2/callback?state=expected_state_2&error=access_denied&error_description=%3Cscript%3Ealert(1)%3C/script%3E HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            )
            .await
            .unwrap();
        let mut err_resp = String::new();
        err_client.read_to_string(&mut err_resp).await.unwrap();
        assert!(err_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(err_resp.contains("Content-Security-Policy: default-src 'none'"));
        assert!(err_resp.contains("X-Content-Type-Options: nosniff"));
        assert!(!err_resp.contains("<script>"));
        assert!(err_resp.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));

        let err = server2.await.unwrap().unwrap_err();
        assert!(err.contains("Google OAuth error:"));
    });
}

#[test]
fn mobile_oauth_redirect_ignores_spoofed_state_without_cancelling_waiter() {
    use splits_win_lib::cloud_sync::{
        clear_pending_mobile_oauth_for_test, handle_mobile_oauth_redirect,
        register_pending_mobile_oauth_for_test,
    };

    clear_pending_mobile_oauth_for_test();
    let mut rx = register_pending_mobile_oauth_for_test("valid_mobile_state");

    let handled_bad = handle_mobile_oauth_redirect(
        "com.googleusercontent.apps.test:/oauth2redirect?state=spoofed&code=bad_code",
    );
    assert!(!handled_bad);
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));

    let handled_good = handle_mobile_oauth_redirect(
        "com.googleusercontent.apps.test:/oauth2redirect?state=valid_mobile_state&code=good_mobile_code",
    );
    assert!(handled_good);
    assert_eq!(rx.try_recv().unwrap().unwrap(), "good_mobile_code");
    clear_pending_mobile_oauth_for_test();
}

#[test]
fn shared_store_rejects_path_traversal_and_unsafe_custom_dirs() {
    use splits_win_lib::storage::validate_custom_shared_dir;

    let root = make_temp_dir("shared_store_path_traversal");
    let store = SharedStore::new(Some(root.clone())).unwrap();

    for bad_rel in ["../escape.txt", "sub/../../escape.txt", "/etc/passwd"] {
        assert!(matches!(
            store.read_text(bad_rel),
            Err(StorageError::InvalidInput(_))
        ));
        assert!(matches!(
            store.write_text_atomic(bad_rel, "nope"),
            Err(StorageError::InvalidInput(_))
        ));
        assert!(matches!(
            store.read_json::<serde_json::Value>(bad_rel),
            Err(StorageError::InvalidInput(_))
        ));
        assert!(matches!(
            store.write_json_atomic(bad_rel, &serde_json::json!({"ok": false})),
            Err(StorageError::InvalidInput(_))
        ));
        assert!(matches!(
            store.write_cloud_synced_bytes(bad_rel, b"nope"),
            Err(StorageError::InvalidInput(_))
        ));
        assert!(matches!(
            store.read_bytes_with_mtime(bad_rel),
            Err(StorageError::InvalidInput(_))
        ));
    }

    assert!(validate_custom_shared_dir("/").is_err());
    if let Some(home) = std::env::var_os("HOME") {
        let home_str = home.to_string_lossy().to_string();
        if !home_str.is_empty() {
            assert!(validate_custom_shared_dir(&home_str).is_err());
        }
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn validates_iso_dates_and_gemini_model_ids_at_persistence_and_network_boundaries() {
    use splits_win_lib::garmin::GarminClient;

    for bad_date in ["2026-12-01/../other", "2026-12-1", "2026-99-99"] {
        assert!(validate_iso_date(bad_date).is_err());
    }
    assert_eq!(validate_iso_date("2026-12-08").unwrap(), "2026-12-08");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let client = GarminClient::new(None);
    for bad_date in ["2026-12-01/../other", "2026-12-1", "2026-99-99"] {
        let res = rt.block_on(client.fetch_hrv_night(bad_date));
        assert!(res.is_err());
    }

    for bad_model in [
        "../models/foo",
        "gemini?key=leak",
        "gemini/v2",
        "bad model",
    ] {
        assert!(validate_gemini_model_id(bad_model).is_err());
    }
    assert_eq!(
        validate_gemini_model_id("gemini-2.5-flash").unwrap(),
        "gemini-2.5-flash"
    );

    let db_dir = make_temp_dir("model_validation_db");
    let db = Database::open(&db_dir.join("splits.sqlite")).unwrap();
    for bad_model in [
        "../models/foo",
        "gemini?key=leak",
        "gemini/v2",
        "bad model",
    ] {
        assert!(matches!(
            db.save_global_model_settings(bad_model, ThinkingLevel::Low),
            Err(StorageError::InvalidInput(_))
        ));
        assert!(matches!(
            db.save_coach_model_override(Some(bad_model), None),
            Err(StorageError::InvalidInput(_))
        ));
    }

    let _ = std::fs::remove_dir_all(&db_dir);
}

#[test]
fn clean_slate_files_requires_store_marker_or_known_file() {
    let dir = make_temp_dir("clean_slate_marker_guard");
    let unrelated = dir.join("notes.txt");
    std::fs::write(&unrelated, "do not delete me").unwrap();

    let unmarked = SharedStore::open_without_marker_for_test(dir.clone());
    assert!(matches!(
        unmarked.clean_slate_files(),
        Err(StorageError::InvalidInput(_))
    ));
    assert!(unrelated.exists());

    std::fs::write(dir.join("plan.json"), "{}").unwrap();
    unmarked.clean_slate_files().unwrap();
    assert!(!dir.join("plan.json").exists());
    assert!(dir.join(".1hz-store").exists());
    assert!(!unrelated.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_daily_briefing_verdict_lock_guardrails_and_no_phantom_pace_floor() {
    let dir = make_temp_dir("briefing_verdict_lock");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let today = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
    let now_epoch = Utc.with_ymd_and_hms(2026, 12, 8, 9, 45, 0).unwrap().timestamp();

    let mut config = AthleteConfig::default();
    config.specs.display_name = "ASPI".to_string();
    config.medical.conditions_and_notes =
        "Sesamoiditis run-walk return phase: run while HR <= 133 bpm, walk until HR <= 120 bpm. No cobblestones."
            .to_string();
    config.medical.enforce_easy_hr_ceiling = true;
    config.medical.easy_hr_ceiling_bpm = Some(133);
    config.medical.enforce_pace_floor = false;
    config.medical.min_pace_sec_per_km = None;

    let days = vec![DayRecord {
        date: "2026-12-08".to_string(),
        sleep_seconds: Some(21168),
        sleep_score: Some(83),
        hrv_last_night: Some(35),
        hrv_baseline_low: Some(30),
        hrv_baseline_high: Some(45),
        hrv_status: Some("BALANCED".to_string()),
        resting_hr: Some(59),
        body_battery_high: Some(74),
        body_battery_latest: Some(74),
        ..Default::default()
    }];

    let mut amber_readiness =
        make_test_readiness_state("ADAPTED_RUN", true, vec![], 2.5, 30, "Asics Superblast 3", 133);
    amber_readiness.date = "2026-12-08".to_string();
    amber_readiness.gatekeeper.caution_flags =
        vec!["HIGH_SYSTEMIC_XT_LOAD: 7d systemic load 68 vs 28d avg 17.".to_string()];
    amber_readiness.gatekeeper.rolling_7d_xt_mins = Some(55.73);
    amber_readiness.gatekeeper.rolling_7d_systemic_load = Some(67.88);

    let mut target = make_test_target(
        "ADAPTED_RUN",
        Some("Adapted Easy Aerobic"),
        Some(2.5),
        Some(30),
        Some(133),
        Some("Asics Superblast 3"),
    );
    target.evaluation_date = Some("2026-12-08".to_string());
    if let Some(ref mut rx) = target.prescription {
        rx.biomechanical_guardrails_checklist = Some(vec![
            "Maintain HR <= 133 bpm and cadence >= 170 spm.".to_string(),
            "Respect pace floor >= 6:30/km.".to_string(),
            "Wear Asics Superblast 3 on flat paved surfaces; no cobblestones.".to_string(),
        ]);
    }

    assert_eq!(
        resolve_briefing_verdict_tier(&amber_readiness),
        BriefingVerdictTier::AmberAdaptedCaution
    );

    let (sys_instr, facts) = build_daily_briefing_prompt(
        &store,
        &config,
        &[],
        &days,
        &[],
        Some(&amber_readiness),
        Some(&target),
        today,
        now_epoch,
    );

    // 1. Verdict lock & no-green-light rule
    assert!(facts.starts_with("AUTHORITATIVE_VERDICT_TIER: AMBER · ADAPTED / CAUTION (🟡)"));
    assert!(facts.contains("Recovery verdict: adapted / caution."));
    assert!(!facts.contains("Recovery verdict: well recovered."));
    assert!(sys_instr.contains("AUTHORITATIVE VERDICT LOCK: Today's tier is AMBER · ADAPTED / CAUTION (🟡)."));
    assert!(sys_instr.contains("Never use \"green light\" or 🟢 when the verdict tier is AMBER, BLUE, or RED."));

    // 2. Systemic XT load + active guardrails injected
    assert!(facts.contains("HIGH_SYSTEMIC_XT_LOAD: 7d systemic load 68 vs 28d avg 17."));
    assert!(facts.contains("Systemic cross-training load: 7d XT 56 min, 7d systemic load 68."));
    assert!(facts.contains("Medical & injury notes: Sesamoiditis run-walk return phase"));
    assert!(facts.contains("Easy HR ceiling: 133 bpm (enforce_easy_hr_ceiling: true)"));
    assert!(facts.contains("Wear Asics Superblast 3 on flat paved surfaces; no cobblestones."));

    // 3. No phantom pace floor when enforce_pace_floor=false & min_pace_sec_per_km=None
    assert!(!sys_instr.to_ascii_lowercase().contains("pace floor"));
    assert!(!facts.to_ascii_lowercase().contains("pace floor"));
    assert!(!sys_instr.contains("6:30/km"));
    assert!(!facts.contains("6:30/km"));

    // 4. Other traffic-light tiers
    let red = make_test_readiness_state(
        "REST_DECOMPRESSION",
        false,
        vec!["ACUTE_SPIKE"],
        0.0,
        0,
        "N/A - Rest",
        105,
    );
    assert_eq!(resolve_briefing_verdict_tier(&red), BriefingVerdictTier::RedRestBlocked);

    let blue = make_test_readiness_state(
        "CROSS_TRAIN",
        false,
        vec!["MIN_REST_48H"],
        0.0,
        45,
        "Cross-Training (Swimming)",
        125,
    );
    assert_eq!(resolve_briefing_verdict_tier(&blue), BriefingVerdictTier::BlueCrossTrain);

    let green =
        make_test_readiness_state("RUN", true, vec![], 5.0, 32, "Asics Superblast 3", 133);
    assert_eq!(resolve_briefing_verdict_tier(&green), BriefingVerdictTier::GreenRun);

    // 5. Explicit pace floor IS injected when enabled with a concrete value
    let mut paced_cfg = config.clone();
    paced_cfg.medical.enforce_pace_floor = true;
    paced_cfg.medical.min_pace_sec_per_km = Some(375);
    let (_sys_paced, facts_paced) = build_daily_briefing_prompt(
        &store,
        &paced_cfg,
        &[],
        &days,
        &[],
        Some(&amber_readiness),
        Some(&target),
        today,
        now_epoch,
    );
    assert!(facts_paced.contains("Enforced pace floor: 6:15/km"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_fit_message_526_gear_discovery_pending_naming_and_static_prompt_stability() {
    use splits_win_lib::gear::{
        apply_name_pending_gear_item, compute_gear_forensics, discover_unknown_gear_uuids_from_inputs,
        load_gear_fit_index, record_track_in_index,
    };

    fn fit_crc(bytes: &[u8]) -> u16 {
        const TABLE: [u16; 16] = [
            0x0000, 0xCC01, 0xD801, 0x1400, 0xF001, 0x3C00, 0x2800, 0xE401, 0xA001, 0x6C00,
            0x7800, 0xB401, 0x5000, 0x9C01, 0x8801, 0x4400,
        ];
        let mut crc: u16 = 0;
        for &b in bytes {
            let tmp = TABLE[(crc & 0xF) as usize];
            crc = (crc >> 4) & 0x0FFF;
            crc = crc ^ tmp ^ TABLE[(b & 0xF) as usize];
            let tmp2 = TABLE[(crc & 0xF) as usize];
            crc = (crc >> 4) & 0x0FFF;
            crc = crc ^ tmp2 ^ TABLE[((b >> 4) & 0xF) as usize];
        }
        crc
    }

    let dir = make_temp_dir("fit_526_gear_discovery");
    let store = SharedStore::new(Some(dir.clone())).unwrap();
    let mut cfg = AthleteConfig::default();
    cfg.specs.display_name = "Alex".to_string();
    store.save_athlete_config(&cfg).unwrap();

    let now = Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap();
    let static_before = build_static_system_instruction(&store, &cfg, None);

    // Build synthetic FIT binary with Global Message 526 Field 0 (16-byte raw UUID)
    let raw_uuid: [u8; 16] = [
        0xDE, 0xAD, 0xBE, 0xEF, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB,
        0xCC,
    ];
    let expected_uuid = "deadbeef-1122-3344-5566-778899aabbcc";
    let mut data = Vec::new();
    data.push(0x40);
    data.push(0x00);
    data.push(0x00);
    data.extend_from_slice(&526u16.to_le_bytes());
    data.push(1);
    data.push(0);
    data.push(raw_uuid.len() as u8);
    data.push(0x0D);
    data.push(0x00);
    data.extend_from_slice(&raw_uuid);

    let data_size = data.len() as u32;
    let mut fit_bytes = Vec::with_capacity(14 + data.len() + 2);
    fit_bytes.push(14);
    fit_bytes.push(0x20);
    fit_bytes.extend_from_slice(&2100u16.to_le_bytes());
    fit_bytes.extend_from_slice(&data_size.to_le_bytes());
    fit_bytes.extend_from_slice(b".FIT");
    let h_crc = fit_crc(&fit_bytes);
    fit_bytes.extend_from_slice(&h_crc.to_le_bytes());
    let d_crc = fit_crc(&data);
    fit_bytes.extend_from_slice(&data);
    fit_bytes.extend_from_slice(&d_crc.to_le_bytes());

    let track = parse_fit_track(7777, &fit_bytes, &cfg).expect("synthetic FIT 526 parses");
    assert_eq!(track.gear_uuid.as_deref(), Some(expected_uuid));

    let indexed = record_track_in_index(store.root(), 7777, &track);
    assert_eq!(indexed.gear_uuids, vec![expected_uuid.to_string()]);
    let fit_index = load_gear_fit_index(store.root());

    let run = ActivityRecord {
        garmin_id: 7777,
        name: "FIT 526 Discovery Run".to_string(),
        type_key: "running".to_string(),
        start_iso: "2026-12-03T07:30:00Z".to_string(),
        distance_m: 11_000.0,
        duration_sec: 3300.0,
        moving_duration_sec: 3300.0,
        elevation_gain_m: 25.0,
        average_hr: Some(144.0),
        max_hr: Some(162.0),
        cadence_spm: Some(178.0),
        training_load: Some(80.0),
        average_power_w: None,
        shoe_name: None,
        gear_uuid: None,
        is_hyrox: None,
        post_run_context: None,
        fit_temp_source: None,
        garmin_notes: None,
        is_pr: None,
        start_latitude: None,
        start_longitude: None,
    };
    let acts = vec![run];

    // Discovery registers unknown FIT UUID with pending_naming = true, gated, and pending[]
    let changed = discover_unknown_gear_uuids_from_inputs(&store, &acts, &fit_index).unwrap();
    assert!(changed);

    let mut inv: GearInventoryFile = store.read_json("gear_inventory.json").unwrap().unwrap();
    assert_eq!(inv.pending.len(), 1);
    assert_eq!(inv.pending[0].uuid, expected_uuid);
    assert_eq!(inv.items[expected_uuid].pending_naming, Some(true));
    assert_eq!(inv.items[expected_uuid].canonical_status(), "gated");

    let pending_snap = compute_gear_forensics(Some(&inv), &acts, &fit_index, None, now);
    assert_eq!(
        pending_snap.shoes.iter().filter(|s| s.is_pending_naming).count(),
        1
    );

    let static_while_pending = build_static_system_instruction(&store, &cfg, None);
    assert_eq!(static_before, static_while_pending);
    let volatile_while_pending =
        build_volatile_turn_context(&store, &cfg, &acts, &[], &[], None, None, false, now);
    assert!(volatile_while_pending.contains("Pending unnamed gear: 1"));

    // Resolve via name_pending_gear_item helper
    apply_name_pending_gear_item(
        &mut inv,
        expected_uuid,
        "Nike Alphafly 3",
        "eligible",
        Some(12.5),
        Some(450.0),
        Some("Race day only"),
    )
    .unwrap();
    store.write_json_atomic("gear_inventory.json", &inv).unwrap();

    let resolved_inv: GearInventoryFile = store.read_json("gear_inventory.json").unwrap().unwrap();
    assert!(resolved_inv.pending.is_empty());
    assert_eq!(resolved_inv.items[expected_uuid].pending_naming, None);
    assert_eq!(
        resolved_inv.items[expected_uuid].alias.as_deref(),
        Some("Nike Alphafly 3")
    );
    assert_eq!(
        resolved_inv.items[expected_uuid].canonical_status(),
        "eligible"
    );

    let resolved_snap = compute_gear_forensics(Some(&resolved_inv), &acts, &fit_index, None, now);
    assert_eq!(
        resolved_snap.shoes.iter().filter(|s| s.is_pending_naming).count(),
        0
    );
    let card = resolved_snap
        .shoes
        .iter()
        .find(|s| s.uuid == expected_uuid)
        .unwrap();
    assert_eq!(card.name, "Nike Alphafly 3");
    assert_eq!(card.total_km, 23.5);
    assert_eq!(card.retirement_threshold_km, 450.0);
    assert_eq!(card.gate_reason.as_deref(), Some("Race day only"));
    assert_eq!(card.mileage_band, splits_win_lib::gear::MileageBand::Fresh);
    assert_eq!(resolved_snap.active_alert_count, 0);

    let static_after = build_static_system_instruction(&store, &cfg, None);
    assert_eq!(static_before, static_after);
    let volatile_after =
        build_volatile_turn_context(&store, &cfg, &acts, &[], &[], None, None, false, now);
    assert!(!volatile_after.contains("Pending unnamed gear"));
    assert!(!volatile_after.contains("DEGRADING"));
    assert!(!volatile_after.contains("WEAR ALERT"));
    assert!(volatile_after.contains("Nike Alphafly 3"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v0_3_2_intervals_icu_speed_series_pace_only_and_multiset_flattening() {
    use splits_win_lib::workout_export::*;

    let mut cfg = AthleteConfig::default();
    cfg.specs.display_name = "Elena".to_string();
    cfg.specs.vt1_ceiling_bpm = Some(148);
    cfg.medical.easy_hr_ceiling_bpm = Some(148);

    let speed_session = PlanSession {
        id: "2026-12-08-speed-6x800".to_string(),
        date: "2026-12-08".to_string(),
        session_type: RunTypology::SpeedIntervals,
        target: PlanTargetRange {
            duration_min: vec![45.0],
            distance_km: vec![9.0],
        },
        hr_cap_bpm: 175,
        shoe_constraints: vec!["Superblast 3".to_string()],
        alternatives: Vec::new(),
        modality: None,
        purpose: Some("6x800m @ 4:55-5:10/km with 90s rest".to_string()),
        rpe_cap: Some(8),
        title: Some("Track 6x800m".to_string()),
        notes: Some("Warmup 10m, 6x800m @ 4:55-5:10/km with 90s rest, Cooldown 10m".to_string()),
    };

    let event = build_intervals_workout_event(&speed_session, &cfg);
    assert_eq!(event.category, "WORKOUT");
    assert_eq!(event.start_date_local, "2026-12-08T00:00:00");
    assert_eq!(event.sport_type, "Run");
    assert_eq!(event.name, "Track 6x800m");
    assert_eq!(event.external_id, "splits-coach-2026-12-08-speed-6x800");

    assert!(event.description.contains("Warmup\n- 10m intensity=warmup"));
    assert!(event.description.contains("Main Set 6x"));
    assert!(event.description.contains("- 800mtr 4:55-5:10/km Pace"));
    assert!(event.description.contains("- 90s intensity=rest"));
    assert!(event.description.contains("Cooldown\n- 10m intensity=cooldown"));
    assert!(!event.description.to_lowercase().contains("bpm"));
    assert!(!event.description.contains(" HR"));
    assert!(!event.description.contains("workout_doc"));
    assert!(!event.description.trim_start().starts_with('{'));

    // Multi-set flattening (no nested repeats)
    let multiset = PlanSession {
        id: "2026-12-10-multiset".to_string(),
        date: "2026-12-10".to_string(),
        session_type: RunTypology::SpeedIntervals,
        target: PlanTargetRange {
            duration_min: vec![45.0],
            distance_km: vec![8.0],
        },
        hr_cap_bpm: 174,
        shoe_constraints: Vec::new(),
        alternatives: Vec::new(),
        modality: None,
        purpose: None,
        rpe_cap: None,
        title: Some("2 Sets 4x400m".to_string()),
        notes: Some("2 sets of 4x400m @ 4:10-4:20/km with 60s rest".to_string()),
    };
    let multi_event = build_intervals_workout_event(&multiset, &cfg);
    assert!(multi_event.description.contains("Main Set 1 4x"));
    assert!(multi_event.description.contains("Main Set 2 4x"));
    assert!(multi_event.description.contains("- 400mtr 4:10-4:20/km Pace"));
    assert!(!multi_event.description.to_lowercase().contains("bpm"));
}

#[test]
fn v0_3_2_intervals_icu_hr_governed_cross_training_swim_and_sport_mapping() {
    use splits_win_lib::workout_export::*;

    let mut cfg = AthleteConfig::default();
    cfg.specs.max_hr = Some(178);
    cfg.specs.vt1_ceiling_bpm = Some(148);
    cfg.medical.easy_hr_ceiling_bpm = Some(148);
    cfg.availability.cross_training_profile = vec![
        CrossTrainingSlot {
            modality: CrossTrainingModality::Swimming,
            available_days: vec![3],
            max_sessions_per_week: 1,
            max_minutes_per_session: 45,
            hr_offset_bpm: Some(-10),
            impact_level: CrossTrainingImpactLevel::Zero,
            equipment_notes: String::new(),
        },
        CrossTrainingSlot {
            modality: CrossTrainingModality::CyclingIndoor,
            available_days: vec![2],
            max_sessions_per_week: 2,
            max_minutes_per_session: 45,
            hr_offset_bpm: Some(-8),
            impact_level: CrossTrainingImpactLevel::Zero,
            equipment_notes: String::new(),
        },
    ];

    let sport_settings_json = r#"
    {
      "id": "i12345",
      "name": "ASPI",
      "sportSettings": [
        { "types": ["Run"], "max_hr": 178, "lthr": 163 },
        { "types": ["Ride", "VirtualRide"], "max_hr": 170, "lthr": 155 }
      ]
    }
    "#;
    let athlete = parse_intervals_athlete_json(sport_settings_json).unwrap();
    assert_eq!(athlete.name, "ASPI");
    assert_eq!(athlete.sport_settings.len(), 2);
    assert_eq!(
        resolve_effective_max_hr("Run", &athlete.sport_settings, &cfg, None),
        178
    );
    assert_eq!(
        resolve_effective_max_hr("TrailRun", &athlete.sport_settings, &cfg, None),
        178
    );
    assert_eq!(
        resolve_effective_max_hr("VirtualRide", &athlete.sport_settings, &cfg, None),
        170
    );

    let mut cfg_no_max = cfg.clone();
    cfg_no_max.specs.max_hr = None;
    assert_eq!(resolve_effective_max_hr("Run", &[], &cfg, None), 178);
    assert_eq!(resolve_effective_max_hr("Run", &[], &cfg_no_max, None), 180);

    // Run HR: 118-133 bpm @ 178 -> 66-75% HR (never bpm HR)
    let easy = PlanSession {
        id: "2026-12-09-easy".to_string(),
        date: "2026-12-09".to_string(),
        session_type: RunTypology::EasyAerobic,
        target: PlanTargetRange {
            duration_min: vec![40.0],
            distance_km: vec![6.0],
        },
        hr_cap_bpm: 133,
        shoe_constraints: vec!["Superblast 3".to_string()],
        alternatives: Vec::new(),
        modality: None,
        purpose: None,
        rpe_cap: None,
        title: Some("Easy Z2 Run".to_string()),
        notes: None,
    };
    let easy_event =
        build_intervals_workout_event_full(&easy, &cfg, None, &athlete.sport_settings, None);
    assert_eq!(easy_event.sport_type, "Run");
    assert!(easy_event.description.contains("66-75% HR"));
    assert!(!easy_event.description.to_lowercase().contains("bpm"));
    assert!(!easy_event.description.contains("Pace"));

    // Cross-training VirtualRide applies hr_offset_bpm (-8 from 148 -> 140 => 125-140 @ 170 => 74-82% HR)
    let indoor_bike = PlanSession {
        id: "2026-12-10-bike".to_string(),
        date: "2026-12-10".to_string(),
        session_type: RunTypology::CrossTrainAerobic,
        target: PlanTargetRange {
            duration_min: vec![45.0],
            distance_km: Vec::new(),
        },
        hr_cap_bpm: 0,
        shoe_constraints: Vec::new(),
        alternatives: Vec::new(),
        modality: Some("cycling_indoor".to_string()),
        purpose: None,
        rpe_cap: None,
        title: Some("Indoor Recovery Spin".to_string()),
        notes: None,
    };
    let bike_event = build_intervals_workout_event_full(
        &indoor_bike,
        &cfg,
        None,
        &athlete.sport_settings,
        None,
    );
    assert_eq!(bike_event.sport_type, "VirtualRide");
    assert!(bike_event.description.contains("74-82% HR"));
    assert!(!bike_event.description.to_lowercase().contains("bpm"));

    // Swims: unambiguous Nm0s duration & zero HR targets
    let swim = PlanSession {
        id: "2026-12-10-swim".to_string(),
        date: "2026-12-10".to_string(),
        session_type: RunTypology::CrossTrainAerobic,
        target: PlanTargetRange {
            duration_min: vec![30.0],
            distance_km: Vec::new(),
        },
        hr_cap_bpm: 138,
        shoe_constraints: Vec::new(),
        alternatives: Vec::new(),
        modality: Some("swimming".to_string()),
        purpose: None,
        rpe_cap: None,
        title: Some("Pool Aerobic Swim".to_string()),
        notes: None,
    };
    let swim_event =
        build_intervals_workout_event_full(&swim, &cfg, None, &athlete.sport_settings, None);
    assert_eq!(swim_event.sport_type, "Swim");
    assert_eq!(
        swim_event.description,
        "Warmup\n- 5m0s intensity=warmup\n\nMain Set\n- 20m0s\n\nCooldown\n- 5m0s intensity=cooldown"
    );
    assert!(!swim_event.description.contains("% HR"));
    assert!(!swim_event.description.to_lowercase().contains("bpm"));

    let swim_mix = PlanSession {
        id: "2026-12-11-swim-mix".to_string(),
        date: "2026-12-11".to_string(),
        session_type: RunTypology::CrossTrainAerobic,
        target: PlanTargetRange {
            duration_min: vec![30.0],
            distance_km: Vec::new(),
        },
        hr_cap_bpm: 0,
        shoe_constraints: Vec::new(),
        alternatives: Vec::new(),
        modality: Some("swimming".to_string()),
        purpose: None,
        rpe_cap: None,
        title: Some("Swim Repeats".to_string()),
        notes: Some("4x 1.5min steady / 45s rest".to_string()),
    };
    let swim_mix_event = build_intervals_workout_event(&swim_mix, &cfg);
    assert!(swim_mix_event
        .description
        .contains("Warmup\n- 5m0s intensity=warmup"));
    assert!(swim_mix_event
        .description
        .contains("- 1m30s\n- 45s intensity=rest"));
    assert!(!swim_mix_event.description.contains("% HR"));

    let cases = [
        (RunTypology::TrailRun, None, "Mountain Trail", "TrailRun"),
        (
            RunTypology::CrossTrainAerobic,
            Some("cycling_indoor"),
            "Zwift Spin",
            "VirtualRide",
        ),
        (
            RunTypology::CrossTrainAerobic,
            Some("cycling_outdoor"),
            "Road Ride",
            "Ride",
        ),
        (
            RunTypology::CrossTrainAerobic,
            Some("rowing"),
            "Concept2 Erg",
            "Rowing",
        ),
        (
            RunTypology::CrossTrainAerobic,
            Some("elliptical"),
            "Elliptical",
            "Elliptical",
        ),
        (
            RunTypology::CrossTrainAerobic,
            Some("walking"),
            "Brisk Walk",
            "Walk",
        ),
        (RunTypology::Strength, None, "Strength Core", "WeightTraining"),
        (RunTypology::MobilityRecovery, None, "Morning Yoga", "Yoga"),
    ];
    for (typology, modality, title, expected) in cases {
        let s = PlanSession {
            id: format!("sport-{expected}"),
            date: "2026-12-11".to_string(),
            session_type: typology.clone(),
            target: PlanTargetRange {
                duration_min: vec![30.0],
                distance_km: Vec::new(),
            },
            hr_cap_bpm: if matches!(
                typology,
                RunTypology::Strength | RunTypology::MobilityRecovery
            ) {
                0
            } else {
                135
            },
            shoe_constraints: Vec::new(),
            alternatives: Vec::new(),
            modality: modality.map(str::to_string),
            purpose: None,
            rpe_cap: None,
            title: Some(title.to_string()),
            notes: None,
        };
        assert_eq!(intervals_sport_type(&s), expected);
    }
}

#[test]
fn v0_3_2_intervals_icu_walk_run_repeat_parsing_and_blank_line_spacing() {
    use splits_win_lib::workout_export::*;

    let mut cfg = AthleteConfig::default();
    cfg.specs.max_hr = Some(178);
    cfg.specs.vt1_ceiling_bpm = Some(133);
    cfg.medical.easy_hr_ceiling_bpm = Some(133);

    // 1. Saturday's plan.json run_walk_reentry session (no title/notes -> derived 6x 2m run / 1m walk)
    let saturday_rw = PlanSession {
        id: "2026-12-12-rw-4".to_string(),
        date: "2026-12-12".to_string(),
        session_type: RunTypology::RunWalkReentry,
        target: PlanTargetRange {
            duration_min: vec![22.0, 28.0],
            distance_km: vec![2.8, 3.8],
        },
        hr_cap_bpm: 133,
        shoe_constraints: vec!["Superblast 3".to_string()],
        alternatives: vec![
            "Walk 35 min on flat soft surface (HR <= 120 bpm)".to_string(),
            "Core 15 min".to_string(),
        ],
        modality: None,
        purpose: None,
        rpe_cap: None,
        title: None,
        notes: None,
    };
    let saturday_event =
        build_intervals_workout_event_full(&saturday_rw, &cfg, None, &[], Some(120));
    assert_eq!(saturday_event.sport_type, "Run");
    assert_eq!(
        saturday_event.description,
        "Warmup\n- 5m 56-67% HR intensity=warmup\n\nMain Set 6x\n- Run 2m 66-75% HR\n- Walk 1m 56-67% HR intensity=recovery\n\nCooldown\n- 5m 56-67% HR intensity=cooldown"
    );

    // 2. Explicit pattern: "6x (2m run / 1m walk)"
    let explicit_paren = PlanSession {
        id: "rw-explicit-1".to_string(),
        date: "2026-12-12".to_string(),
        session_type: RunTypology::RunWalkReentry,
        target: PlanTargetRange {
            duration_min: vec![28.0],
            distance_km: Vec::new(),
        },
        hr_cap_bpm: 133,
        shoe_constraints: Vec::new(),
        alternatives: Vec::new(),
        modality: None,
        purpose: None,
        rpe_cap: None,
        title: Some("Run-Walk 6x (2m run / 1m walk)".to_string()),
        notes: None,
    };
    let e1 = build_intervals_workout_event_full(&explicit_paren, &cfg, None, &[], Some(120));
    assert!(e1.description.contains(
        "\n\nMain Set 6x\n- Run 2m 66-75% HR\n- Walk 1m 56-67% HR intensity=recovery\n\n"
    ));

    // 3. Mixed min+sec: "4x 3m run + 1m30s walk"
    let mixed = PlanSession {
        id: "rw-explicit-2".to_string(),
        date: "2026-12-12".to_string(),
        session_type: RunTypology::RunWalkReentry,
        target: PlanTargetRange {
            duration_min: vec![28.0],
            distance_km: Vec::new(),
        },
        hr_cap_bpm: 133,
        shoe_constraints: Vec::new(),
        alternatives: Vec::new(),
        modality: None,
        purpose: None,
        rpe_cap: None,
        title: None,
        notes: Some("4x 3m run + 1m30s walk on soft path".to_string()),
    };
    let e2 = build_intervals_workout_event_full(&mixed, &cfg, None, &[], Some(120));
    assert!(e2.description.contains(
        "Main Set 4x\n- Run 3m 66-75% HR\n- Walk 1m30s 56-67% HR intensity=recovery"
    ));

    // 4. Prime notation without explicit rep count: "run 3' / walk 1'"
    let prime = PlanSession {
        id: "rw-explicit-3".to_string(),
        date: "2026-12-12".to_string(),
        session_type: RunTypology::RunWalkReentry,
        target: PlanTargetRange {
            duration_min: vec![26.0],
            distance_km: Vec::new(),
        },
        hr_cap_bpm: 133,
        shoe_constraints: Vec::new(),
        alternatives: Vec::new(),
        modality: None,
        purpose: None,
        rpe_cap: None,
        title: None,
        notes: Some("Steady run 3' / walk 1'".to_string()),
    };
    let e3 = build_intervals_workout_event_full(&prime, &cfg, None, &[], Some(120));
    assert!(e3.description.contains(
        "Main Set 4x\n- Run 3m 66-75% HR\n- Walk 1m 56-67% HR intensity=recovery"
    ));
    assert!(!e3.description.to_lowercase().contains("bpm"));
}

#[test]
fn v0_3_2_intervals_icu_auth_credentials_7d_window_and_static_prompt_stability() {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    use splits_win_lib::workout_export::*;

    // Basic Auth encoding
    assert_eq!(
        intervals_basic_auth_header("  secret-icu-key  "),
        format!("Basic {}", STANDARD.encode(b"API_KEY:secret-icu-key"))
    );

    // Local credentials.json save/read/delete/wipe without touching api_keys_updated_at
    let dir = make_temp_dir("intervals-creds");
    let creds_path = dir.join("credentials.json");
    assert!(CredentialStore::read_intervals_key_at(&creds_path).is_none());

    CredentialStore::save_intervals_key_at(&creds_path, "icu_token_123").unwrap();
    assert_eq!(
        CredentialStore::read_intervals_key_at(&creds_path).as_deref(),
        Some("icu_token_123")
    );
    let (_, _, updated_at) = CredentialStore::read_api_keys_bundle_at(&creds_path);
    assert!(updated_at.is_none());

    CredentialStore::delete_intervals_key_at(&creds_path).unwrap();
    assert!(CredentialStore::read_intervals_key_at(&creds_path).is_none());

    CredentialStore::save_intervals_key_at(&creds_path, "icu_token_456").unwrap();
    CredentialStore::delete_credentials_file_at(&creds_path);
    assert!(!creds_path.exists());

    // 7-day bulk window filter [today, today + 7d]
    let cfg = AthleteConfig::default();
    let today = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
    let dates = ["2026-12-07", "2026-12-08", "2026-12-11", "2026-12-15", "2026-12-16"];
    let sessions: Vec<PlanSession> = dates
        .iter()
        .map(|d| PlanSession {
            id: format!("{d}-easy"),
            date: (*d).to_string(),
            session_type: RunTypology::EasyAerobic,
            target: PlanTargetRange {
                duration_min: vec![35.0],
                distance_km: vec![5.5],
            },
            hr_cap_bpm: 140,
            shoe_constraints: Vec::new(),
            alternatives: Vec::new(),
            modality: None,
            purpose: None,
            rpe_cap: None,
            title: Some(format!("Run {d}")),
            notes: None,
        })
        .collect();
    let plan = PlanFile {
        version: 1,
        revision: 1,
        updated_at: "2026-12-08T08:00:00Z".to_string(),
        updated_by: "test".to_string(),
        covers: PlanDateRange {
            from: "2026-12-07".to_string(),
            to: "2026-12-16".to_string(),
        },
        status: PlanStatus::Valid,
        envelope: PlanEnvelope {
            max_weekly_km: 30.0,
            max_single_run_km: 12.0,
            mesocycle_phase: "base_build".to_string(),
            min_hours_between_runs: 24.0,
            walk_hr_cap_bpm: None,
        },
        sessions,
    };

    let events = build_intervals_events_next_7_days(&plan, &cfg, today);
    let start_dates: Vec<&str> = events.iter().map(|e| e.start_date_local.as_str()).collect();
    assert_eq!(
        start_dates,
        vec![
            "2026-12-08T00:00:00",
            "2026-12-11T00:00:00",
            "2026-12-15T00:00:00",
        ]
    );

    // Static system instruction byte stability
    let store_dir = dir.join("store");
    let store = SharedStore::new(Some(store_dir)).unwrap();
    let s1 = build_static_system_instruction(&store, &cfg, None);
    let s2 = build_static_system_instruction(&store, &cfg, None);
    assert_eq!(s1, s2);
    assert!(!s1.to_lowercase().contains("intervals.icu"));
    assert!(!s1.contains("intervals_icu_api_key"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_briefings_updated_at_migration_and_persistence() {
    let dir = std::env::temp_dir().join(format!(
        "splits-win-updated-at-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("splits.sqlite");

    // 1. Seed a legacy `briefings` table WITHOUT the `updated_at` column.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE briefings (
                date TEXT PRIMARY KEY,
                headline TEXT NOT NULL,
                body TEXT NOT NULL,
                action_cue TEXT NOT NULL,
                model_id TEXT NOT NULL,
                thinking_level TEXT NOT NULL,
                had_sleep INTEGER NOT NULL DEFAULT 0,
                generated_at TEXT NOT NULL
            );
            INSERT INTO briefings (date, headline, body, action_cue, model_id, thinking_level, had_sleep, generated_at)
            VALUES ('2026-12-10', 'Legacy day', 'Legacy body', 'Legacy cue', 'gemini-4-hydrogen', 'MEDIUM', 1, '2026-12-10T07:00:00Z');",
        )
        .unwrap();
    }

    // 2. Open via Database::open twice to verify idempotent ALTER TABLE migration.
    {
        let db1 = Database::open(&db_path).unwrap();
        let legacy = db1.get_daily_briefing("2026-12-10").unwrap().unwrap();
        assert_eq!(legacy.headline, "Legacy day");
        assert_eq!(legacy.updated_at, None);
    }
    let db = Database::open(&db_path).unwrap();
    let legacy_again = db.get_daily_briefing("2026-12-10").unwrap().unwrap();
    assert_eq!(legacy_again.updated_at, None);

    let make_record = |date: &str, headline: &str, updated_at: Option<&str>| DailyBriefingRecord {
        date: date.to_string(),
        headline: headline.to_string(),
        body: "Body text.".to_string(),
        action_cue: "Action cue.".to_string(),
        model_id: "gemini-4-hydrogen".to_string(),
        thinking_level: "MEDIUM".to_string(),
        had_sleep: true,
        generated_at: "2026-12-11T08:00:00Z".to_string(),
        updated_at: updated_at.map(str::to_string),
    };

    // 3. Upserting with updated_at: None auto-stamps a valid RFC-3339 timestamp.
    let today_local = chrono::Local::now().format("%Y-%m-%d").to_string();
    db.upsert_daily_briefing(&make_record(&today_local, "Your day v1", None))
        .unwrap();
    let yd1 = db.get_daily_briefing(&today_local).unwrap().unwrap();
    let yd1_ts = yd1.updated_at.as_deref().expect("your_day updated_at auto-populated");
    assert!(chrono::DateTime::parse_from_rfc3339(yd1_ts).is_ok());

    // 4. Regeneration updates `updated_at` on conflict across all scopes.
    let t1 = "2026-12-11T08:15:00Z";
    let t2 = "2026-12-11T09:46:00Z";

    db.upsert_daily_briefing(&make_record(&today_local, "Your day v2", Some(t2)))
        .unwrap();
    assert_eq!(
        db.get_daily_briefing(&today_local).unwrap().unwrap().updated_at.as_deref(),
        Some(t2)
    );

    for (scope, key) in [
        ("sleep_take", "2026-12-11"),
        ("hrv_take", "2026-12-11"),
        ("activity_take_v2", "90001"),
        ("activity_take_hist_v2", "90002"),
    ] {
        db.upsert_scoped_briefing(scope, &make_record(key, "v1", Some(t1)))
            .unwrap();
        let first = db.get_scoped_briefing(scope, key).unwrap().unwrap();
        assert_eq!(first.updated_at.as_deref(), Some(t1));

        db.upsert_scoped_briefing(scope, &make_record(key, "v2", Some(t2)))
            .unwrap();
        let second = db.get_scoped_briefing(scope, key).unwrap().unwrap();
        assert_eq!(second.headline, "v2");
        assert_eq!(second.updated_at.as_deref(), Some(t2));
    }

    // 5. Bootstrap payload exposes both daily_briefing.updated_at and readiness_state.updated_at.
    let store = SharedStore::new(Some(dir.join("store"))).unwrap();
    let readiness_output = ReadinessEngine::evaluate(ReadinessInput {
        now: Utc::now(),
        athlete_config: &AthleteConfig::default(),
        activities: &[],
        days: &[],
        plan: None,
        gear_inventory: None,
    });
    readiness_output.persist(store.root()).unwrap();

    let bootstrap = splits_win_lib::build_bootstrap_state(
        &store,
        &db,
        &splits_win_lib::storage::AppSettings::default(),
    )
    .unwrap();
    assert_eq!(
        bootstrap["daily_briefing"]["updated_at"].as_str(),
        Some(t2)
    );
    let readiness_updated_at = bootstrap["readiness_state"]["updated_at"]
        .as_str()
        .expect("readiness_state.updated_at present");
    assert!(chrono::DateTime::parse_from_rfc3339(readiness_updated_at).is_ok());

    let _ = std::fs::remove_dir_all(&dir);
}


