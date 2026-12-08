pub mod cloud_sync;
pub mod coach;
pub mod explorer;
pub mod forensic_extractor;
pub mod garmin;
pub mod gear;
pub mod models;
pub mod readiness;
pub mod scheduler;
pub mod storage;
pub mod trends;
pub mod workout_export;

use chrono::{Local, Timelike, Utc};
use models::*;
pub use models::rollover_plan_if_expired;
use readiness::{ReadinessEngine, ReadinessInput};
use std::path::PathBuf;
use std::sync::Mutex;
use storage::{AppSettings, CredentialStore, Database, SharedStore};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_deep_link::DeepLinkExt;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use tauri::{
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
};

pub struct AppState {
    pub settings: Mutex<AppSettings>,
}

impl AppState {
    fn load_store(&self) -> Result<SharedStore, String> {
        let custom = self
            .settings
            .lock()
            .unwrap()
            .custom_shared_coach_directory_path
            .as_ref()
            .map(PathBuf::from);
        SharedStore::new(custom).map_err(|e| e.to_string())
    }

    fn open_db(&self) -> Result<Database, String> {
        let store = self.load_store()?;
        Database::open(&store.root().join("state").join("splits.sqlite")).map_err(|e| e.to_string())
    }
}

pub fn build_bootstrap_state(
    store: &SharedStore,
    db: &Database,
    settings: &AppSettings,
) -> Result<serde_json::Value, String> {
    let has_garmin_key = CredentialStore::read_garmin_key().is_some();
    let has_gemini_key = CredentialStore::read_gemini_key().is_some();
    let stored_config = store.load_athlete_config().map_err(|e| e.to_string())?;
    let has_stored_config = stored_config.is_some();
    let config = stored_config.unwrap_or_default();
    let readiness: Option<ReadinessState> = store.read_json("readiness_state.json").ok().flatten();
    let activities = db.list_activities(50).map_err(|e| e.to_string())?;
    let days = db.list_days(60).map_err(|e| e.to_string())?;
    let profile_md = store.read_text("COACH_PROFILE.md").map_err(|e| e.to_string())?.unwrap_or_default();
    let plan_md = store.read_text("TRAINING_PLAN.md").map_err(|e| e.to_string())?.unwrap_or_default();
    let needs_initial_coach_setup = profile_md.trim().is_empty() || plan_md.trim().is_empty();
    let user_profile = db.get_user_profile().unwrap_or_default();
    let model_settings = db.load_model_settings().unwrap_or_default();
    let first_use_state = store.load_first_use_state().unwrap_or_default();
    let today_local = Local::now().format("%Y-%m-%d").to_string();
    let daily_briefing = db.get_daily_briefing(&today_local).ok().flatten();
    let theme_mode = db.get_theme_mode().unwrap_or_else(|_| "system".to_string());
    let lifetime_backfill_completed = db.is_lifetime_backfill_completed().unwrap_or(false);
    let total_activities_count = db.count_activities().unwrap_or(activities.len());
    let weights = db.list_weight_entries(60).unwrap_or_default();
    let windows = scale_matcher::activity_windows(&activities);
    let latest_garmin_weight = scale_matcher::latest_baseline_weigh_in(&weights, &windows)
        .map(|w| coach::build_garmin_weight_json(w, Utc::now().timestamp()));

    let mut effective_settings = settings.clone();
    effective_settings.profile_onboarded = settings.profile_onboarded
        || user_profile.onboarding_completed
        || has_stored_config
        || !activities.is_empty();
    effective_settings.sync_api_keys = CredentialStore::read_sync_api_keys();

    Ok(serde_json::json!({
        "has_garmin_key": has_garmin_key,
        "has_gemini_key": has_gemini_key,
        "engine_mode": coach::resolve_coach_engine_mode(),
        "shared_dir": store.root().display().to_string(),
        "settings": effective_settings,
        "athlete_config": config,
        "user_profile": user_profile,
        "readiness_state": readiness,
        "activities": activities,
        "days": days,
        "latest_garmin_weight": latest_garmin_weight,
        "needs_initial_coach_setup": needs_initial_coach_setup,
        "model_settings": model_settings,
        "first_use_state": first_use_state,
        "daily_briefing": daily_briefing,
        "theme_mode": theme_mode,
        "lifetime_backfill_completed": lifetime_backfill_completed,
        "total_activities_count": total_activities_count,
    }))
}

#[tauri::command]
fn get_bootstrap_state(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let settings = state.settings.lock().unwrap().clone();
    build_bootstrap_state(&store, &db, &settings)
}

#[tauri::command]
fn list_activities_page(
    state: State<'_, AppState>,
    limit: usize,
    offset: usize,
    search: Option<String>,
    sport: Option<String>,
) -> Result<storage::ActivitiesPage, String> {
    let db = state.open_db()?;
    db.list_activities_page(limit, offset, search.as_deref(), sport.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn save_garmin_key(state: State<'_, AppState>, key: String) -> Result<(), String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        CredentialStore::delete_garmin_key().map_err(|e| e.to_string())
    } else {
        CredentialStore::save_garmin_key(trimmed).map_err(|e| e.to_string())?;
        if CredentialStore::read_garmin_key().as_deref() != Some(trimmed) {
            return Err("Garmin key could not be verified on read-back from credentials.json.".to_string());
        }
        if CredentialStore::read_sync_api_keys() {
            if let Ok(store) = state.load_store() {
                spawn_cloud_sync_if_connected(store.root().to_path_buf());
            }
        }
        Ok(())
    }
}

#[tauri::command]
async fn verify_garmin_key(
    state: State<'_, AppState>,
    key: String,
) -> Result<serde_json::Value, String> {
    let trimmed = key.trim().to_string();
    if trimmed.is_empty() {
        return Err("Garmin Personal API key cannot be empty.".to_string());
    }
    let client = garmin::GarminClient::new(Some(trimmed.clone()));
    if let Err(err) = client.authenticate(true).await {
        return match err {
            garmin::GarminError::BadKey => {
                Err("HTTP 401/403 Invalid API Key — check your Garmin Personal API key.".to_string())
            }
            other => Err(other.to_string()),
        };
    }
    CredentialStore::save_garmin_key(&trimmed).map_err(|e| e.to_string())?;
    let read_back = CredentialStore::read_garmin_key();
    if read_back.as_deref() != Some(trimmed.as_str()) {
        return Err("Garmin key saved but could not be verified on read-back from credentials.json.".to_string());
    }
    if CredentialStore::read_sync_api_keys() {
        if let Ok(store) = state.load_store() {
            spawn_cloud_sync_if_connected(store.root().to_path_buf());
        }
    }
    Ok(serde_json::json!({ "ok": true, "http_status": 200, "token_cached": true, "persisted": true }))
}

#[tauri::command]
async fn verify_gemini_key(
    state: State<'_, AppState>,
    key: Option<String>,
    persist: Option<bool>,
) -> Result<serde_json::Value, String> {
    let candidate = match key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(k) => k.to_string(),
        None => CredentialStore::read_gemini_key()
            .ok_or_else(|| "Enter or save a Gemini API key first.".to_string())?,
    };
    let message = coach::verify_gemini_api_key(&candidate).await?;
    let should_persist = persist.unwrap_or(true);
    let mut persisted = false;
    if should_persist && key.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_some() {
        CredentialStore::save_gemini_key(&candidate).map_err(|e| e.to_string())?;
        let read_back = CredentialStore::read_gemini_key();
        if read_back.as_deref() != Some(candidate.as_str()) {
            return Err("Gemini API key could not be verified on read-back from credentials.json.".to_string());
        }
        persisted = true;
        if CredentialStore::read_sync_api_keys() {
            if let Ok(store) = state.load_store() {
                spawn_cloud_sync_if_connected(store.root().to_path_buf());
            }
        }
    } else if CredentialStore::read_gemini_key().as_deref() == Some(candidate.as_str()) {
        persisted = true;
    }
    Ok(serde_json::json!({
        "ok": true,
        "http_status": 200,
        "message": message,
        "persisted": persisted,
    }))
}

#[tauri::command]
fn clean_slate_reset(state: State<'_, AppState>) -> Result<(), String> {
    let store = state.load_store()?;
    {
        let db = state.open_db()?;
        db.clean_slate_reset().map_err(|e| e.to_string())?;
    }
    let state_dir = store.root().join("state");
    for db_file in ["splits.sqlite", "splits.sqlite-wal", "splits.sqlite-shm"] {
        let p = state_dir.join(db_file);
        if p.exists() {
            let _ = std::fs::remove_file(&p);
        }
    }
    store.clean_slate_files().map_err(|e| e.to_string())?;
    let base_dir = SharedStore::default_base_dir();
    let cred_file = base_dir.join("credentials.json");
    if cred_file.exists() {
        let _ = std::fs::remove_file(&cred_file);
    }
    for cache_dir in ["cache", "Cache", "CoachCache", "Activities", "logs"] {
        let p = base_dir.join(cache_dir);
        if p.exists() {
            let _ = std::fs::remove_dir_all(&p);
        }
    }
    if let Ok(entries) = std::fs::read_dir(&base_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .map_or(false, |e| e.eq_ignore_ascii_case("fit"))
            {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    let _ = CredentialStore::clear_all();
    cloud_sync::clear_cached_status();
    *state.settings.lock().unwrap() = AppSettings::default();
    let _ = state.open_db()?;
    Ok(())
}

#[tauri::command]
fn probe_fit_baseline(folder_path: String) -> Result<FitBaselineProbe, String> {
    let folder_pb = validate_user_path(&folder_path, None)?;
    garmin::probe_fit_folder(&folder_pb)
}

#[tauri::command]
fn save_gemini_key(state: State<'_, AppState>, key: String) -> Result<(), String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        CredentialStore::delete_gemini_key().map_err(|e| e.to_string())
    } else {
        CredentialStore::save_gemini_key(trimmed).map_err(|e| e.to_string())?;
        if CredentialStore::read_gemini_key().as_deref() != Some(trimmed) {
            return Err("Gemini API key could not be verified on read-back from credentials.json.".to_string());
        }
        if CredentialStore::read_sync_api_keys() {
            if let Ok(store) = state.load_store() {
                spawn_cloud_sync_if_connected(store.root().to_path_buf());
            }
        }
        Ok(())
    }
}

#[tauri::command]
fn save_uiserver_token(token: String) -> Result<(), String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        CredentialStore::delete_uiserver_token().map_err(|e| e.to_string())
    } else {
        CredentialStore::save_uiserver_token(trimmed).map_err(|e| e.to_string())?;
        if CredentialStore::read_uiserver_token().as_deref() != Some(trimmed) {
            return Err("uiserver token could not be verified on read-back from credentials.json.".to_string());
        }
        Ok(())
    }
}

fn validate_user_path(path: &str, allowed: Option<&[&str]>) -> Result<std::path::PathBuf, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("File path cannot be empty.".to_string());
    }
    let pb = std::path::PathBuf::from(trimmed);
    if pb
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("Path traversal ('..') is not permitted.".to_string());
    }
    if let Ok(meta) = std::fs::symlink_metadata(&pb) {
        if meta.file_type().is_symlink() {
            return Err("Symlink paths are not permitted.".to_string());
        }
    }
    if let Some(allowed_exts) = allowed {
        let ext = pb
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !allowed_exts.iter().any(|a| *a == ext) {
            return Err(format!(
                "Unsupported file extension '.{ext}'. Allowed: {}",
                allowed_exts.join(", ")
            ));
        }
    }
    Ok(pb)
}

#[tauri::command]
fn save_athlete_config(state: State<'_, AppState>, config: AthleteConfig) -> Result<(), String> {
    let store = state.load_store()?;
    store.save_athlete_config(&config).map_err(|e| e.to_string())?;
    let mut s = state.settings.lock().unwrap();
    s.profile_onboarded = true;
    spawn_cloud_sync_if_connected(store.root().to_path_buf());
    Ok(())
}

#[tauri::command]
fn set_execution_mode(state: State<'_, AppState>, mode: ExecutionMode) -> Result<(), String> {
    state.settings.lock().unwrap().execution_mode = mode;
    Ok(())
}

#[tauri::command]
fn set_custom_shared_dir(state: State<'_, AppState>, path: Option<String>) -> Result<String, String> {
    let validated = match path.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        Some(raw) => Some(
            storage::validate_custom_shared_dir(raw)
                .map_err(|e| e.to_string())?
                .display()
                .to_string(),
        ),
        None => None,
    };
    {
        let mut s = state.settings.lock().unwrap();
        s.custom_shared_coach_directory_path = validated;
    }
    let store = state.load_store()?;
    Ok(store.root().display().to_string())
}

#[tauri::command]
fn recompute_readiness(state: State<'_, AppState>) -> Result<ReadinessState, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let activities = db.list_activities(200).map_err(|e| e.to_string())?;
    let days = db.list_days(60).map_err(|e| e.to_string())?;
    let now = Utc::now();
    let today_str = now.format("%Y-%m-%d").to_string();
    let plan = store
        .load_plan_with_auto_rollover(&today_str, &now.to_rfc3339())
        .map_err(|e| e.to_string())?;
    let gear: Option<GearInventoryFile> = store.read_json("gear_inventory.json").map_err(|e| e.to_string())?;

    let output = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &config,
        activities: &activities,
        days: &days,
        plan: plan.as_ref(),
        gear_inventory: gear.as_ref(),
    });
    output.persist(store.root()).map_err(|e| e.to_string())?;
    Ok(output.readiness_state)
}

fn emit_backfill_progress(
    app: Option<&AppHandle>,
    phase: &str,
    page: usize,
    fetched: usize,
    message: &str,
) {
    if let Some(handle) = app {
        let _ = handle.emit(
            "backfill-progress",
            serde_json::json!({
                "phase": phase,
                "page": page,
                "fetched": fetched,
                "message": message,
            }),
        );
    }
}

async fn perform_full_garmin_sync(
    app: Option<&AppHandle>,
    store: &SharedStore,
    force_lifetime: bool,
    headless: bool,
) -> Result<(usize, usize, usize, ReadinessState), String> {
    let db_path = store.root().join("state").join("splits.sqlite");
    let needs_lifetime = {
        let db = Database::open(&db_path).map_err(|e| e.to_string())?;
        force_lifetime
            || !db.is_lifetime_backfill_completed().unwrap_or(false)
            || db.list_activities(1).map_err(|e| e.to_string())?.is_empty()
    };

    let client = garmin::GarminClient::new(None);
    let (synced_activities, synced_days) = client
        .sync_lifetime_and_wellness_with_progress(needs_lifetime, |phase, page, fetched, msg| {
            emit_backfill_progress(app, phase, page, fetched, &msg);
        })
        .await
        .map_err(|e| e.to_string())?;

    let synced_weights = client
        .sync_weights(if needs_lifetime { 365 } else { 35 })
        .await;

    let acts = synced_activities.len();
    let days_count = synced_days.len();
    let weights_count = synced_weights.len();
    emit_backfill_progress(
        app,
        "saving",
        0,
        acts,
        &format!("Saving {acts} activities and {days_count} wellness days to SQLite…"),
    );

    // Lightweight metadata-only upsert on rolling last 7 days before acquiring DB write lock
    let recent_meta = client.fetch_recent_activity_metadata(7).await.ok();

    let db = Database::open(&db_path).map_err(|e| e.to_string())?;
    db.upsert_activities_batch(&synced_activities)
        .map_err(|e| e.to_string())?;
    for d in &synced_days {
        let _ = db.upsert_day(d);
    }
    for w in &synced_weights {
        let _ = db.upsert_weight_entry(w);
    }
    if needs_lifetime {
        let _ = db.set_lifetime_backfill_completed(true);
    }

    if let Some(meta_list) = recent_meta {
        for m in meta_list {
            let _ = db.update_activity_metadata(
                m.garmin_id,
                m.name.as_deref(),
                m.garmin_notes.as_deref(),
            );
        }
    }

    let config = reconcile_scale_weights_and_config(&db, store, Utc::now().timestamp())?;
    let all_activities_for_gear = db.list_activities(20_000).map_err(|e| e.to_string())?;
    let mut fit_index = gear::backfill_index_from_db_fit_tracks(store.root(), &db);

    // Piggyback lightweight .FIT gear/biomechanics indexing on incremental sync
    // (capped to 5 newly synced unindexed non-HYROX running activities so sync stays fast).
    if !needs_lifetime && !synced_activities.is_empty() && CredentialStore::read_garmin_key().is_some()
    {
        let mut unindexed_runs: Vec<&ActivityRecord> = synced_activities
            .iter()
            .filter(|a| {
                classify_sport_family(&a.type_key) == SportFamily::Running
                    && a.is_hyrox != Some(true)
                    && !fit_index.entries.contains_key(&a.garmin_id)
            })
            .collect();
        unindexed_runs.sort_by(|a, b| b.start_iso.cmp(&a.start_iso));
        unindexed_runs.truncate(5);

        for act in unindexed_runs {
            match client.download_fit_bytes_fast_429(act.garmin_id).await {
                Ok(bytes) => {
                    if let Ok(parsed) = garmin::parse_fit_track(act.garmin_id, &bytes, &config) {
                        let _ = db.upsert_fit_track(act.garmin_id, &parsed);
                        let _ = db.set_activity_fit_temp_source(act.garmin_id, &parsed.temp_source);
                        if parsed.gear_uuid.is_some() {
                            let _ = db.set_activity_gear(
                                act.garmin_id,
                                parsed.gear_uuid.as_deref(),
                                None,
                            );
                        }
                        let entry = gear::record_track_in_index(store.root(), act.garmin_id, &parsed);
                        fit_index.entries.insert(act.garmin_id, entry);
                    }
                }
                Err(garmin::GarminError::RateLimited | garmin::GarminError::BadKey | garmin::GarminError::NoKey) => {
                    break;
                }
                Err(_) => {}
            }
        }
    }

    // Best-effort 504-safe Garmin Connect gear sync (never fails global sync)
    let gear_sync_unavail = client
        .sync_garmin_gear(store, &db, &all_activities_for_gear)
        .await;
    let _ = db.set_setting(
        "gear_sync_unavailable_reason",
        gear_sync_unavail.as_deref(),
    );
    let _ = gear::discover_unknown_gear_uuids(store, &db);

    let activities = db.list_activities(200).map_err(|e| e.to_string())?;
    let days = db.list_days(60).map_err(|e| e.to_string())?;
    let now = Utc::now();
    let today_str = now.format("%Y-%m-%d").to_string();
    let plan = store
        .load_plan_with_auto_rollover(&today_str, &now.to_rfc3339())
        .ok()
        .flatten();
    let gear: Option<GearInventoryFile> = store.read_json("gear_inventory.json").ok().flatten();
    let output = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &config,
        activities: &activities,
        days: &days,
        plan: plan.as_ref(),
        gear_inventory: gear.as_ref(),
    });
    output.persist(store.root()).map_err(|e| e.to_string())?;
    emit_backfill_progress(
        app,
        "done",
        0,
        acts,
        &format!("Synced {acts} activities and {days_count} days."),
    );
    if !headless {
        spawn_cloud_sync_if_connected(store.root().to_path_buf());
    }

    Ok((acts, days_count, weights_count, output.readiness_state))
}

#[tauri::command]
async fn sync_garmin_now(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    let store = state.load_store()?;
    let (acts, days_count, weights_count, readiness_state) =
        perform_full_garmin_sync(Some(&app), &store, false, false).await?;

    Ok(serde_json::json!({
        "synced_activities": acts,
        "synced_days": days_count,
        "synced_weights": weights_count,
        "readiness_state": readiness_state,
    }))
}

#[tauri::command]
async fn backfill_lifetime_history(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    let store = state.load_store()?;
    let (acts, days_count, weights_count, readiness_state) =
        perform_full_garmin_sync(Some(&app), &store, true, false).await?;
    let db = state.open_db()?;
    let total_activities = db.count_activities().unwrap_or(acts);

    Ok(serde_json::json!({
        "synced_activities": acts,
        "synced_days": days_count,
        "synced_weights": weights_count,
        "total_activities": total_activities,
        "lifetime_backfill_completed": true,
        "readiness_state": readiness_state,
    }))
}

fn attach_latest_forensic(
    packet: String,
    db: &Database,
    config: &AthleteConfig,
    activities: &[ActivityRecord],
) -> String {
    let weights = db.list_weight_entries(60).unwrap_or_default();
    let windows = scale_matcher::activity_windows(activities);
    let tracked = activities.iter().take(5).find_map(|act| {
        db.get_fit_track(act.garmin_id)
            .ok()
            .flatten()
            .map(|track| (act, track))
    });
    let target_act = tracked.as_ref().map(|(a, _)| *a).or_else(|| activities.first());
    let ref_epoch = target_act
        .and_then(|a| scale_matcher::parse_activity_epoch_sec(&a.start_iso))
        .unwrap_or_else(|| Utc::now().timestamp());
    let resolved_weight = scale_matcher::resolve_effective_weight(
        target_act.and_then(|a| a.post_run_context.as_ref()),
        ref_epoch,
        &weights,
        &windows,
        config.specs.weight_kg,
    );
    if let Some((act, track)) = tracked {
        coach::append_forensic_section(
            packet,
            Some(act),
            track.forensic_telemetry.as_ref(),
            resolved_weight.as_ref(),
        )
    } else if let Some(act) = activities.first() {
        coach::append_forensic_section(packet, Some(act), None, resolved_weight.as_ref())
    } else {
        coach::append_forensic_section(packet, None, None, resolved_weight.as_ref())
    }
}

pub fn reconcile_scale_weights_and_config(
    db: &Database,
    store: &SharedStore,
    now_epoch: i64,
) -> Result<AthleteConfig, String> {
    let mut config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let all_weights = db.list_weight_entries(400).unwrap_or_default();
    let mut activities = db.list_activities(200).map_err(|e| e.to_string())?;
    for a in &mut activities {
        if let Some(start_ep) = scale_matcher::parse_activity_epoch_sec(&a.start_iso) {
            let dur = a.moving_duration_sec.max(a.duration_sec).max(0.0);
            let end_ep = start_ep + a.duration_sec.max(a.moving_duration_sec).max(0.0).round() as i64;
            let current = a.post_run_context.clone().unwrap_or_default();
            let paired = scale_matcher::pair_scale_weigh_ins_for_activity(
                &a.type_key,
                start_ep,
                end_ep,
                dur,
                &all_weights,
                current.clone(),
            );
            if paired != current {
                let _ = db.save_post_run_context(a.garmin_id, &paired);
                a.post_run_context = Some(paired);
            }
        }
    }

    let windows = scale_matcher::activity_windows(&activities);
    if let Some(baseline) = scale_matcher::latest_baseline_weigh_in(&all_weights, &windows) {
        let is_fresh = scale_matcher::is_fresh_baseline(baseline, now_epoch);
        let weight_diff = (config.specs.weight_kg.unwrap_or(0.0) - baseline.weight_kg).abs();
        if is_fresh {
            if weight_diff >= 0.05 || !config.specs.weight_baseline_confirmed {
                config.specs.weight_kg = Some(baseline.weight_kg);
                config.specs.weight_baseline_confirmed = true;
                let _ = store.save_athlete_config(&config);
            }
        } else if (!config.specs.weight_baseline_confirmed
            || config.specs.weight_kg.unwrap_or(0.0) <= 0.0)
            && weight_diff >= 0.05
        {
            config.specs.weight_kg = Some(baseline.weight_kg);
            let _ = store.save_athlete_config(&config);
        }
    }
    Ok(config)
}

#[tauri::command]
fn build_coach_packet(state: State<'_, AppState>, draft_prompt: String) -> Result<String, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let activities = db.list_activities(50).map_err(|e| e.to_string())?;
    let days = db.list_days(60).map_err(|e| e.to_string())?;
    let weights = db.list_weight_entries(200).unwrap_or_default();
    let gear: Option<GearInventoryFile> = store.read_json("gear_inventory.json").map_err(|e| e.to_string())?;
    let readiness: Option<ReadinessState> = store.read_json("readiness_state.json").map_err(|e| e.to_string())?;

    let packet = coach::CoachPacketBuilder::build_markdown_with_weights(
        &config,
        &activities,
        &days,
        &weights,
        gear.as_ref(),
        readiness.as_ref(),
        &draft_prompt,
        Utc::now(),
    );
    Ok(attach_latest_forensic(packet, &db, &config, &activities))
}

#[tauri::command]
fn apply_coach_proposal(state: State<'_, AppState>, proposal: CoachUpdateProposal) -> Result<(), String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    coach::apply_coach_proposal(&store, &proposal)?;

    let mut first_use = store.load_first_use_state().map_err(|e| e.to_string())?;
    if proposal.target_file == "COACH_PROFILE.md" {
        let mut user_profile = db.get_user_profile().unwrap_or_default();
        let mut config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
        let activities = db.list_activities(200).unwrap_or_default();
        let weights = db.list_weight_entries(200).unwrap_or_default();
        let windows = scale_matcher::activity_windows(&activities);
        let has_authoritative_garmin_weight = scale_matcher::latest_baseline_weigh_in(&weights, &windows)
            .map_or(false, |w| scale_matcher::is_fresh_baseline(w, Utc::now().timestamp()));
        if coach::hydrate_profile_from_proposal_with_weight_guard(
            &proposal,
            &mut user_profile,
            &mut config,
            has_authoritative_garmin_weight,
        ) {
            db.save_user_profile(&user_profile).map_err(|e| e.to_string())?;
            store.save_athlete_config(&config).map_err(|e| e.to_string())?;
        }
        if first_use.stage == FirstUseStage::ProfileApproval {
            first_use.stage = FirstUseStage::HistorySync;
            store.save_first_use_state(&first_use).map_err(|e| e.to_string())?;
        }
    } else if proposal.target_file == "TRAINING_PLAN.md" {
        let config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
        let activities = db.list_activities(5000).map_err(|e| e.to_string())?;
        let days = db.list_days(60).map_err(|e| e.to_string())?;
        let now = Utc::now();
        let today_str = now.format("%Y-%m-%d").to_string();
        let mut plan: Option<PlanFile> = store
            .load_plan_with_auto_rollover(&today_str, &now.to_rfc3339())
            .ok()
            .flatten();
        if plan.is_none() {
            let summary = coach::analyze_training_history(&activities, &config, now);
            let seeded = coach::starter_plan_file(&config, &summary);
            let _ = store.write_json_atomic("plan.json", &seeded);
            plan = Some(seeded);
        }
        let gear: Option<GearInventoryFile> = store.read_json("gear_inventory.json").ok().flatten();
        let output = ReadinessEngine::evaluate(ReadinessInput {
            now,
            athlete_config: &config,
            activities: &activities,
            days: &days,
            plan: plan.as_ref(),
            gear_inventory: gear.as_ref(),
        });
        let _ = output.persist(store.root());
        if first_use.stage == FirstUseStage::PlanApproval {
            first_use.stage = FirstUseStage::Active;
            store.save_first_use_state(&first_use).map_err(|e| e.to_string())?;
        }
    }
    spawn_cloud_sync_if_connected(store.root().to_path_buf());
    Ok(())
}

#[tauri::command]
fn save_user_profile(state: State<'_, AppState>, profile: UserProfile) -> Result<(), String> {
    let db = state.open_db()?;
    db.save_user_profile(&profile).map_err(|e| e.to_string())
}

#[tauri::command]
fn reclassify_activity_as_hyrox(
    state: State<'_, AppState>,
    activity_id: i64,
    is_hyrox: bool,
) -> Result<ActivityDetailPayload, String> {
    let db = state.open_db()?;
    db.set_activity_hyrox(activity_id, is_hyrox).map_err(|e| e.to_string())?;
    let activity = db
        .get_activity(activity_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Activity {activity_id} not found"))?;
    let mut track = db.get_fit_track(activity_id).map_err(|e| e.to_string())?;
    if let Some(ref mut t) = track {
        t.hyrox_dissection = if is_hyrox {
            garmin::dissect_hyrox_laps(&t.laps, true)
        } else {
            None
        };
        let _ = db.upsert_fit_track(activity_id, t);
    }
    Ok(ActivityDetailPayload {
        activity,
        track,
        track_fetch_error: None,
    })
}

#[tauri::command]
fn build_local_profile_proposal(state: State<'_, AppState>) -> Result<CoachUpdateProposal, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let activities = db.list_activities(5000).map_err(|e| e.to_string())?;
    let summary = coach::analyze_training_history(&activities, &config, Utc::now());
    let md = coach::starter_coach_profile_markdown(&config, &summary);

    let mut flow = store.load_first_use_state().unwrap_or_default();
    flow.stage = FirstUseStage::ProfileApproval;
    flow.updated_at = Utc::now().to_rfc3339();
    store.save_first_use_state(&flow).map_err(|e| e.to_string())?;

    Ok(CoachUpdateProposal {
        id: uuid::Uuid::new_v4().to_string(),
        target_file: "COACH_PROFILE.md".to_string(),
        reason: "Local baseline profile synthesized from your onboarding settings".to_string(),
        updated_section_markdown: md.clone(),
        expires_on: None,
        diff_preview: md,
        status: "pending_user_approval".to_string(),
        plan_json: None,
        profile_thresholds: None,
    })
}

#[tauri::command]
fn generate_starter_coach_files(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let activities = db.list_activities(5000).map_err(|e| e.to_string())?;
    let summary = coach::analyze_training_history(&activities, &config, Utc::now());

    let profile_existing = store.read_text("COACH_PROFILE.md").map_err(|e| e.to_string())?.unwrap_or_default();
    let plan_existing = store.read_text("TRAINING_PLAN.md").map_err(|e| e.to_string())?.unwrap_or_default();

    if profile_existing.trim().is_empty() {
        let md = coach::starter_coach_profile_markdown(&config, &summary);
        store.write_text_atomic("COACH_PROFILE.md", &md).map_err(|e| e.to_string())?;
    }
    if plan_existing.trim().is_empty() {
        let md = coach::starter_training_plan_markdown(&config, &summary);
        store.write_text_atomic("TRAINING_PLAN.md", &md).map_err(|e| e.to_string())?;
    }
    Ok(serde_json::json!({ "ok": true, "days_of_history": summary.days_of_history }))
}

async fn load_or_fetch_fit_track(
    store: &SharedStore,
    db: &Database,
    activity_id: i64,
    force_refresh: bool,
) -> Result<(Option<FitTrackAnalysis>, Option<String>), String> {
    let config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let user_profile = db.get_user_profile().ok();
    let runner_cfg = user_profile.as_ref().map(|p| &p.runner_config);
    let expected_bounds = forensic_extractor::resolve_hr_zone_bounds(&config, runner_cfg);
    let activity_opt = db.get_activity(activity_id).map_err(|e| e.to_string())?;
    let sport_family = activity_opt
        .as_ref()
        .map(|a| classify_sport_family(&a.type_key))
        .unwrap_or(SportFamily::Running);

    let recompute_forensics_if_needed = |track: &mut FitTrackAnalysis| -> bool {
        if track.full_points.is_empty() && track.swim_summary.is_none() {
            return false;
        }
        let has_hr_points = track
            .full_points
            .iter()
            .any(|p| p.heart_rate_bpm.map_or(false, |h| h > 30.0));
        let bounds_mismatch = if has_hr_points {
            match track.forensic_telemetry.as_ref().and_then(|f| f.hr_zones.as_ref()) {
                Some(z) => {
                    (z.z1_max, z.z2_max, z.z3_max, z.z4_max)
                        != (
                            Some(expected_bounds.0),
                            Some(expected_bounds.1),
                            Some(expected_bounds.2),
                            Some(expected_bounds.3),
                        )
                }
                None => true,
            }
        } else {
            false
        };
        if track.forensic_telemetry.is_none() || track.parser_version < 4 || bounds_mismatch {
            track.forensic_telemetry = Some(
                forensic_extractor::extract_forensic_telemetry_sport_aware_with_runner(
                    &track.full_points,
                    &track.laps,
                    &track.temp_source,
                    sport_family,
                    track.swim_summary.as_ref(),
                    &config,
                    runner_cfg,
                ),
            );
            track.parser_version = track.parser_version.max(4);
            return true;
        }
        false
    };

    let mut fetch_error: Option<String> = None;

    if let Some(mut track) = db.get_fit_track(activity_id).map_err(|e| e.to_string())? {
        let needs_download = force_refresh
            || (track.parser_version < 3
                && (track.full_points.is_empty() || sport_family == SportFamily::Swimming));
        if needs_download {
            let client = garmin::GarminClient::new(None);
            match client.download_fit_bytes(activity_id).await {
                Ok(bytes) => match garmin::parse_fit_track(activity_id, &bytes, &config) {
                    Ok(mut parsed) => {
                        recompute_forensics_if_needed(&mut parsed);
                        let _ = db.upsert_fit_track(activity_id, &parsed);
                        let _ = db.set_activity_fit_temp_source(activity_id, &parsed.temp_source);
                        gear::record_track_in_index(store.root(), activity_id, &parsed);
                        if parsed.gear_uuid.is_some() {
                            let _ = db.set_activity_gear(
                                activity_id,
                                parsed.gear_uuid.as_deref(),
                                None,
                            );
                        }
                        let _ = gear::discover_unknown_gear_uuids(store, db);
                        return Ok((Some(parsed), None));
                    }
                    Err(err) => {
                        eprintln!("[fit_track] activity {activity_id} parse failed: {err}");
                        fetch_error = Some(err);
                    }
                },
                Err(err) => {
                    let msg = err.to_string();
                    eprintln!("[fit_track] activity {activity_id} download failed: {msg}");
                    fetch_error = Some(msg);
                }
            }
        }
        if recompute_forensics_if_needed(&mut track) {
            let _ = db.upsert_fit_track(activity_id, &track);
        }
        let _ = db.set_activity_fit_temp_source(activity_id, &track.temp_source);
        gear::record_track_in_index(store.root(), activity_id, &track);
        if track.gear_uuid.is_some() {
            let _ = db.set_activity_gear(activity_id, track.gear_uuid.as_deref(), None);
            let _ = gear::discover_unknown_gear_uuids(store, db);
        }
        return Ok((Some(track), fetch_error));
    }

    // Lazily fetch & decode .fit if Garmin key is available
    let client = garmin::GarminClient::new(None);
    let track = match client.download_fit_bytes(activity_id).await {
        Ok(bytes) => match garmin::parse_fit_track(activity_id, &bytes, &config) {
            Ok(mut parsed) => {
                recompute_forensics_if_needed(&mut parsed);
                let _ = db.upsert_fit_track(activity_id, &parsed);
                let _ = db.set_activity_fit_temp_source(activity_id, &parsed.temp_source);
                gear::record_track_in_index(store.root(), activity_id, &parsed);
                if parsed.gear_uuid.is_some() {
                    let _ = db.set_activity_gear(activity_id, parsed.gear_uuid.as_deref(), None);
                }
                let _ = gear::discover_unknown_gear_uuids(store, db);
                Some(parsed)
            }
            Err(err) => {
                eprintln!("[fit_track] activity {activity_id} parse failed: {err}");
                fetch_error = Some(err);
                None
            }
        },
        Err(err) => {
            let msg = err.to_string();
            eprintln!("[fit_track] activity {activity_id} download failed: {msg}");
            fetch_error = Some(msg);
            None
        }
    };
    Ok((track, fetch_error))
}

#[tauri::command]
async fn get_activity_detail(
    state: State<'_, AppState>,
    activity_id: i64,
    force_refresh: Option<bool>,
) -> Result<ActivityDetailPayload, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let (track, track_fetch_error) =
        load_or_fetch_fit_track(&store, &db, activity_id, force_refresh.unwrap_or(false)).await?;
    let activity = db
        .get_activity(activity_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Activity {activity_id} not found"))?;
    Ok(ActivityDetailPayload {
        activity,
        track,
        track_fetch_error,
    })
}

#[tauri::command]
fn save_global_model_settings(
    state: State<'_, AppState>,
    model_id: String,
    thinking_level: String,
) -> Result<ModelSettings, String> {
    let db = state.open_db()?;
    let level = ThinkingLevel::from_str_lossy(&thinking_level).unwrap_or(ThinkingLevel::Medium);
    db.save_global_model_settings(&model_id, level)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn save_coach_model_override(
    state: State<'_, AppState>,
    model_id: Option<String>,
    thinking_level: Option<String>,
) -> Result<ModelSettings, String> {
    let db = state.open_db()?;
    let parsed_thinking = thinking_level
        .as_deref()
        .and_then(ThinkingLevel::from_str_lossy);
    db.save_coach_model_override(model_id.as_deref(), parsed_thinking)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn refresh_activity_metadata(
    state: State<'_, AppState>,
    activity_id: i64,
) -> Result<ActivityRecord, String> {
    let db = state.open_db()?;
    let client = garmin::GarminClient::new(None);
    let update = client
        .fetch_activity_metadata(activity_id)
        .await
        .map_err(|e| e.to_string())?;
    let _ = db
        .update_activity_metadata(
            update.garmin_id,
            update.name.as_deref(),
            update.garmin_notes.as_deref(),
        )
        .map_err(|e| e.to_string())?;
    db.get_activity(activity_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Activity {activity_id} not found"))
}

#[tauri::command]
fn queue_intake_file(
    state: State<'_, AppState>,
    source_path: String,
) -> Result<FirstUseFlowState, String> {
    let store = state.load_store()?;
    let src = validate_user_path(&source_path, Some(&["pdf", "fit", "md", "txt"]))?;
    if !src.exists() {
        return Err(format!("Selected file does not exist: {source_path}"));
    }
    let orig_name = src
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("intake_file")
        .to_string();
    let ext = src
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    let (mime_type, kind) = match ext.as_str() {
        "pdf" => ("application/pdf".to_string(), "lab_stress_pdf".to_string()),
        "fit" => ("application/octet-stream".to_string(), "garmin_fit".to_string()),
        "md" => ("text/markdown".to_string(), "medical_notes".to_string()),
        "txt" => ("text/plain".to_string(), "medical_notes".to_string()),
        _ => {
            return Err(format!(
                "Unsupported file type '.{ext}'. Please choose a .pdf, .fit, .txt, or .md file."
            ))
        }
    };
    let meta = std::fs::symlink_metadata(&src).map_err(|e| format!("Failed to inspect file: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("Selected intake path must be a regular non-symlink file.".to_string());
    }
    if meta.len() > 20 * 1024 * 1024 {
        return Err("Intake file exceeds 20 MB limit.".to_string());
    }
    let bytes = std::fs::read(&src).map_err(|e| format!("Failed to read file: {e}"))?;
    if bytes.len() > 20 * 1024 * 1024 {
        return Err("Intake file exceeds 20 MB limit.".to_string());
    }
    let clean_name: String = orig_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let id = uuid::Uuid::new_v4().to_string();
    let rel_path = format!("attachments/{id}_{clean_name}");
    SharedStore::atomic_write_bytes(&store.root().join(&rel_path), &bytes)
        .map_err(|e| e.to_string())?;

    let mut flow = store.load_first_use_state().map_err(|e| e.to_string())?;
    flow.queued_intake_files.push(IntakeQueuedFile {
        id,
        file_name: orig_name,
        relative_path: rel_path,
        mime_type,
        kind,
        added_at: Utc::now().to_rfc3339(),
    });
    store.save_first_use_state(&flow).map_err(|e| e.to_string())?;
    store.load_first_use_state().map_err(|e| e.to_string())
}

#[tauri::command]
fn remove_intake_file(
    state: State<'_, AppState>,
    file_id: String,
) -> Result<FirstUseFlowState, String> {
    let store = state.load_store()?;
    let mut flow = store.load_first_use_state().map_err(|e| e.to_string())?;
    if let Some(pos) = flow.queued_intake_files.iter().position(|f| f.id == file_id) {
        let removed = flow.queued_intake_files.remove(pos);
        let _ = store.remove_relative_file(&removed.relative_path);
        store.save_first_use_state(&flow).map_err(|e| e.to_string())?;
    }
    store.load_first_use_state().map_err(|e| e.to_string())
}

#[tauri::command]
fn set_auto_calibrate_after_sync(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<FirstUseFlowState, String> {
    let store = state.load_store()?;
    let mut flow = store.load_first_use_state().map_err(|e| e.to_string())?;
    flow.auto_calibrate_after_first_sync = enabled;
    store.save_first_use_state(&flow).map_err(|e| e.to_string())?;
    store.load_first_use_state().map_err(|e| e.to_string())
}

#[tauri::command]
fn advance_first_use_stage(
    state: State<'_, AppState>,
    stage: FirstUseStage,
) -> Result<FirstUseFlowState, String> {
    let store = state.load_store()?;
    let mut flow = store.load_first_use_state().map_err(|e| e.to_string())?;
    flow.stage = stage;
    store.save_first_use_state(&flow).map_err(|e| e.to_string())?;
    store.load_first_use_state().map_err(|e| e.to_string())
}

#[tauri::command]
async fn complete_history_sync_stage(
    app: AppHandle,
    state: State<'_, AppState>,
    run_garmin_sync: bool,
) -> Result<serde_json::Value, String> {
    let store = state.load_store()?;
    if run_garmin_sync {
        perform_full_garmin_sync(Some(&app), &store, false, false).await?;
    }
    let db = state.open_db()?;

    let mut flow = store.load_first_use_state().map_err(|e| e.to_string())?;
    let mut config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let mut user_profile = db.get_user_profile().map_err(|e| e.to_string())?;
    let activities = db.list_activities(5000).map_err(|e| e.to_string())?;
    let days = db.list_days(365).map_err(|e| e.to_string())?;

    let calibrated = if flow.auto_calibrate_after_first_sync {
        let changed = coach::auto_calibrate_thresholds_from_history(
            &mut config,
            &mut user_profile,
            &activities,
            &days,
            Utc::now(),
        );
        if changed {
            store.save_athlete_config(&config).map_err(|e| e.to_string())?;
            db.save_user_profile(&user_profile).map_err(|e| e.to_string())?;
        }
        changed
    } else {
        false
    };

    let summary = coach::analyze_training_history(&activities, &config, Utc::now());
    let md = coach::compact_history_markdown(&summary);
    flow.history_summary_markdown = Some(md.clone());
    flow.stage = FirstUseStage::PlanApproval;
    store.save_first_use_state(&flow).map_err(|e| e.to_string())?;
    let saved_flow = store.load_first_use_state().map_err(|e| e.to_string())?;

    Ok(serde_json::json!({
        "first_use_state": saved_flow,
        "summary_markdown": md,
        "synced_activities": activities.len(),
        "calibrated": calibrated,
    }))
}

#[tauri::command]
async fn send_coach_message(
    app: AppHandle,
    state: State<'_, AppState>,
    prompt: String,
    history: Option<Vec<CoachChatTurn>>,
    planning_mode: Option<bool>,
    prior_thread_prompt_tokens: Option<i32>,
    audio_attachment: Option<InlineAudioAttachment>,
) -> Result<serde_json::Value, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let activities = db.list_activities(5000).map_err(|e| e.to_string())?;
    let days = db.list_days(365).map_err(|e| e.to_string())?;
    let weights = db.list_weight_entries(200).unwrap_or_default();
    let model_settings = db.load_model_settings().unwrap_or_default();
    let first_use_state = store.load_first_use_state().unwrap_or_default();

    if let Some(api_key) = CredentialStore::read_gemini_key() {
        let user_profile = db.get_user_profile().ok();
        let readiness: Option<ReadinessState> = store.read_json("readiness_state.json").ok().flatten();
        let static_sys = coach::build_static_system_instruction(
            &store,
            &config,
            user_profile.as_ref(),
        );
        let fit_cache = db.load_fit_efficiency_cache().unwrap_or_default();
        let is_female = trends::infer_is_female(&config, user_profile.as_ref());
        let volatile_ctx = coach::build_volatile_turn_context_with_fit_cache(
            &store,
            &config,
            &activities,
            &days,
            &weights,
            readiness.as_ref(),
            Some(&first_use_state),
            &fit_cache,
            is_female,
            planning_mode.unwrap_or(false),
            Utc::now(),
        );
        let intake_slice = if matches!(
            first_use_state.stage,
            FirstUseStage::Intake | FirstUseStage::ProfileApproval
        ) {
            first_use_state.queued_intake_files.as_slice()
        } else {
            &[]
        };
        let history_vec = history.unwrap_or_default();
        let turn_result = coach::run_gemini_coach_turn(
            Some(&app),
            &api_key,
            &static_sys,
            Some(&volatile_ctx),
            &history_vec,
            &prompt,
            &store,
            Some(&db),
            &activities,
            &days,
            &model_settings,
            intake_slice,
            audio_attachment.as_ref(),
        )
        .await?;
        let thread_total =
            prior_thread_prompt_tokens.unwrap_or(0) + turn_result.last_turn_prompt_tokens;
        Ok(serde_json::json!({
            "mode": "gemini_api",
            "text": turn_result.text,
            "proposals": turn_result.proposals,
            "calendar_action_proposals": turn_result.calendar_action_proposals,
            "post_run_context_updated": turn_result.post_run_context_updated,
            "last_turn_prompt_tokens": turn_result.last_turn_prompt_tokens,
            "last_turn_cached_tokens": turn_result.last_turn_cached_tokens,
            "thread_prompt_tokens": thread_total,
        }))
    } else {
        let gear: Option<GearInventoryFile> = store.read_json("gear_inventory.json").map_err(|e| e.to_string())?;
        let readiness: Option<ReadinessState> = store.read_json("readiness_state.json").map_err(|e| e.to_string())?;
        let packet_prompt = if prompt.trim().is_empty() && audio_attachment.is_some() {
            "[Voice check-in attached — configure a Gemini API key in Settings for live audio analysis]".to_string()
        } else {
            prompt.clone()
        };
        let packet = coach::CoachPacketBuilder::build_markdown_with_weights(
            &config,
            &activities,
            &days,
            &weights,
            gear.as_ref(),
            readiness.as_ref(),
            &packet_prompt,
            Utc::now(),
        );
        let packet = attach_latest_forensic(packet, &db, &config, &activities);
        Ok(serde_json::json!({
            "mode": "clipboard_packet",
            "packet": packet,
            "proposals": [],
            "calendar_action_proposals": [],
            "post_run_context_updated": false,
        }))
    }
}

fn opt_f64(value: Option<f64>, precision: usize) -> String {
    match value {
        Some(v) => format!("{v:.precision$}"),
        None => String::new(),
    }
}

#[tauri::command]
fn save_activity_post_run_context(
    state: State<'_, AppState>,
    activity_id: i64,
    context: PostRunContext,
) -> Result<ActivityRecord, String> {
    let db = state.open_db()?;
    let activity = db
        .get_activity(activity_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Activity {activity_id} not found"))?;
    let dur = if activity.moving_duration_sec > 0.0 {
        activity.moving_duration_sec
    } else {
        activity.duration_sec
    };
    let computed = if is_water_sport(&activity.type_key) {
        context.without_sweat_metrics()
    } else {
        context.with_computed_sweat(dur)
    };
    db.save_post_run_context(activity_id, &computed)
        .map_err(|e| e.to_string())?;
    db.get_activity(activity_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Activity {activity_id} disappeared"))
}

#[tauri::command]
fn get_chat_history(state: State<'_, AppState>) -> Result<Vec<StoredChatMessage>, String> {
    let db = state.open_db()?;
    db.list_chat_messages().map_err(|e| e.to_string())
}

#[tauri::command]
fn save_chat_history(
    state: State<'_, AppState>,
    messages: Vec<StoredChatMessage>,
) -> Result<(), String> {
    let db = state.open_db()?;
    db.replace_chat_messages(&messages).map_err(|e| e.to_string())
}

#[tauri::command]
fn clear_chat_history(state: State<'_, AppState>) -> Result<(), String> {
    let db = state.open_db()?;
    db.clear_chat_messages().map_err(|e| e.to_string())
}

#[tauri::command]
async fn export_1hz_csv(
    state: State<'_, AppState>,
    activity_id: i64,
    target_path: String,
) -> Result<usize, String> {
    let target_pb = validate_user_path(&target_path, Some(&["csv"]))?;
    let store = state.load_store()?;
    let db = state.open_db()?;
    let (track_opt, track_err) = load_or_fetch_fit_track(&store, &db, activity_id, false).await?;
    let track = track_opt.ok_or_else(|| {
        track_err.unwrap_or_else(|| format!("No 1Hz FIT track available for activity {activity_id}."))
    })?;
    if track.full_points.is_empty() {
        return Err("Track contains zero 1Hz points.".to_string());
    }
    let mut lines = Vec::with_capacity(track.full_points.len() + 1);
    lines.push(
        "second,distance_m,pace_sec_per_km,speed_mps,hr_bpm,power_w,cadence_spm,gct_ms,stance_pct,vert_osc_mm,vert_ratio_pct,step_length_mm,stance_balance_left_pct,altitude_m,temp_c,respiration_brpm,lat,lon,impact_load"
            .to_string(),
    );
    for p in &track.full_points {
        lines.push(format!(
            "{:.1},{:.2},{},{:.3},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            p.timestamp_sec,
            p.distance_m,
            opt_f64(p.pace_sec_per_km, 1),
            p.speed_mps,
            opt_f64(p.heart_rate_bpm, 1),
            opt_f64(p.power_w, 1),
            opt_f64(p.cadence_spm, 1),
            opt_f64(p.gct_ms, 1),
            opt_f64(p.stance_time_pct, 2),
            opt_f64(p.vertical_oscillation_mm, 1),
            opt_f64(p.vertical_ratio_pct, 2),
            opt_f64(p.step_length_mm, 1),
            opt_f64(p.stance_balance_left_pct, 2),
            opt_f64(p.altitude_m, 1),
            opt_f64(p.temperature_c, 1),
            opt_f64(p.respiration_brpm, 1),
            opt_f64(p.latitude_deg, 6),
            opt_f64(p.longitude_deg, 6),
            opt_f64(p.impact_load, 2),
        ));
    }
    SharedStore::atomic_write_bytes(&target_pb, format!("{}\n", lines.join("\n")).as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(track.full_points.len())
}

#[tauri::command]
fn set_theme_mode(state: State<'_, AppState>, mode: String) -> Result<String, String> {
    let db = state.open_db()?;
    db.set_theme_mode(&mode).map_err(|e| e.to_string())
}

#[tauri::command]
fn get_plan_file(state: State<'_, AppState>) -> Result<PlanFile, String> {
    let store = state.load_store()?;
    let now = Utc::now();
    let today_str = now.format("%Y-%m-%d").to_string();
    if let Some(plan) = store
        .load_plan_with_auto_rollover(&today_str, &now.to_rfc3339())
        .map_err(|e| e.to_string())?
    {
        return Ok(plan);
    }
    let db = state.open_db()?;
    let config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let activities = db.list_activities(500).map_err(|e| e.to_string())?;
    let summary = coach::analyze_training_history(&activities, &config, now);
    Ok(coach::starter_plan_file(&config, &summary))
}

#[tauri::command]
fn save_plan_envelope(
    state: State<'_, AppState>,
    mesocycle_phase: String,
    max_weekly_km: f64,
    max_single_run_km: f64,
    min_hours_between_runs: f64,
    walk_hr_cap_bpm: Option<i32>,
    session_hr_cap_bpm: Option<i32>,
) -> Result<serde_json::Value, String> {
    if !max_weekly_km.is_finite() || max_weekly_km <= 0.0 {
        return Err("Weekly distance cap must be greater than 0 km.".to_string());
    }
    if !max_single_run_km.is_finite() || max_single_run_km <= 0.0 {
        return Err("Max single run distance must be greater than 0 km.".to_string());
    }
    if !min_hours_between_runs.is_finite() || min_hours_between_runs < 0.0 {
        return Err("Minimum hours between runs cannot be negative.".to_string());
    }

    let store = state.load_store()?;
    let db = state.open_db()?;
    let mut config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let activities = db.list_activities(200).map_err(|e| e.to_string())?;
    let days = db.list_days(60).map_err(|e| e.to_string())?;
    let gear: Option<GearInventoryFile> = store.read_json("gear_inventory.json").map_err(|e| e.to_string())?;

    let now = Utc::now();
    let today_utc = now.format("%Y-%m-%d").to_string();
    let mut plan = match store
        .load_plan_with_auto_rollover(&today_utc, &now.to_rfc3339())
        .map_err(|e| e.to_string())?
    {
        Some(p) => p,
        None => {
            let summary = coach::analyze_training_history(&activities, &config, now);
            coach::starter_plan_file(&config, &summary)
        }
    };

    let trimmed_phase = mesocycle_phase.trim();
    if !trimmed_phase.is_empty() {
        plan.envelope.mesocycle_phase = trimmed_phase.to_string();
    }
    plan.envelope.max_weekly_km = (max_weekly_km * 100.0).round() / 100.0;
    plan.envelope.max_single_run_km = (max_single_run_km * 100.0).round() / 100.0;
    plan.envelope.min_hours_between_runs = (min_hours_between_runs * 10.0).round() / 10.0;
    plan.envelope.walk_hr_cap_bpm = walk_hr_cap_bpm.filter(|&v| v > 0);
    plan.revision += 1;
    plan.updated_at = Utc::now().to_rfc3339();
    plan.updated_by = "user_envelope_editor".to_string();

    if min_hours_between_runs > 0.0 {
        config.medical.min_rest_hours_between_runs = Some(min_hours_between_runs.round() as i32);
    }
    let today_utc = Utc::now().format("%Y-%m-%d").to_string();
    let today_local = Local::now().format("%Y-%m-%d").to_string();
    if let Some(cap) = session_hr_cap_bpm.filter(|&v| v > 0) {
        config.specs.vt1_ceiling_bpm = Some(cap);
        if config.medical.enforce_easy_hr_ceiling {
            config.medical.easy_hr_ceiling_bpm = Some(cap);
        }
        for s in &mut plan.sessions {
            if s.date == today_utc || s.date == today_local {
                s.hr_cap_bpm = cap;
            }
        }
    }

    store.save_athlete_config(&config).map_err(|e| e.to_string())?;
    store.write_json_atomic("plan.json", &plan).map_err(|e| e.to_string())?;

    let output = ReadinessEngine::evaluate(ReadinessInput {
        now: Utc::now(),
        athlete_config: &config,
        activities: &activities,
        days: &days,
        plan: Some(&plan),
        gear_inventory: gear.as_ref(),
    });
    output.persist(store.root()).map_err(|e| e.to_string())?;
    spawn_cloud_sync_if_connected(store.root().to_path_buf());

    Ok(serde_json::json!({
        "plan": plan,
        "readiness_state": output.readiness_state,
        "athlete_config": config,
    }))
}

#[derive(Debug, Clone, serde::Serialize)]
struct WorkoutExportPayload {
    filename: String,
    mime_type: String,
    content_base64: String,
    saved_path: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
struct CalendarOutcomeEntry {
    session_id: String,
    date: String,
    outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
struct CalendarDataPayload {
    plan: Option<PlanFile>,
    outcomes: Vec<CalendarOutcomeEntry>,
    today_adapted_target: Option<AuthoritativeTarget>,
    eligible_shoes: Vec<String>,
    daily_load: Vec<trends::DailyLoadPoint>,
    activities: Vec<ActivityRecord>,
}

fn load_calendar_outcomes(store: &SharedStore) -> Vec<CalendarOutcomeEntry> {
    let Ok(Some(val)) = store.read_json::<serde_json::Value>("outcomes.json") else {
        return Vec::new();
    };
    val.get("entries")
        .and_then(|e| e.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let session_id = item.get("session_id")?.as_str()?.to_string();
                    let date = item.get("date")?.as_str()?.to_string();
                    let outcome = item.get("outcome")?.as_str()?.to_string();
                    let reason = item
                        .get("reason")
                        .and_then(|r| r.as_str())
                        .map(str::to_string);
                    Some(CalendarOutcomeEntry {
                        session_id,
                        date,
                        outcome,
                        reason,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn load_eligible_shoe_names(store: &SharedStore) -> Vec<String> {
    let Ok(Some(inv)) = store.read_json::<GearInventoryFile>("gear_inventory.json") else {
        return Vec::new();
    };
    let mut shoes: Vec<String> = inv
        .items
        .values()
        .filter(|item| item.canonical_status() == "eligible")
        .map(|item| item.display_name())
        .filter(|name| !name.is_empty())
        .collect();
    shoes.sort();
    shoes
}

#[tauri::command]
fn get_calendar_data(state: State<'_, AppState>) -> Result<CalendarDataPayload, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let now = Utc::now();
    let today_str = Local::now().format("%Y-%m-%d").to_string();
    let config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let plan = store
        .load_plan_with_auto_rollover(&today_str, &now.to_rfc3339())
        .map_err(|e| e.to_string())?;
    let outcomes = load_calendar_outcomes(&store);
    let today_adapted_target: Option<AuthoritativeTarget> =
        store.read_json("today_adapted_target.json").ok().flatten();
    let eligible_shoes = load_eligible_shoe_names(&store);

    let activities = db.list_activities(500).map_err(|e| e.to_string())?;
    let days = db.list_days(365).map_err(|e| e.to_string())?;
    let user_profile = db.get_user_profile().ok();
    let fit_cache = db.load_fit_efficiency_cache().unwrap_or_default();
    let is_female = trends::infer_is_female(&config, user_profile.as_ref());
    let trend_snap = trends::compute_fitness_and_efficiency_trends(
        &activities,
        &days,
        &config,
        &fit_cache,
        is_female,
        180,
        Local::now().date_naive(),
    );

    Ok(CalendarDataPayload {
        plan,
        outcomes,
        today_adapted_target,
        eligible_shoes,
        daily_load: trend_snap.daily_load,
        activities,
    })
}

fn recompute_readiness_after_plan_mutation(
    store: &SharedStore,
    db: &Database,
    plan: &PlanFile,
) -> Result<(ReadinessState, AuthoritativeTarget), String> {
    let config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let activities = db.list_activities(200).map_err(|e| e.to_string())?;
    let days = db.list_days(60).map_err(|e| e.to_string())?;
    let gear: Option<GearInventoryFile> =
        store.read_json("gear_inventory.json").map_err(|e| e.to_string())?;

    let output = ReadinessEngine::evaluate(ReadinessInput {
        now: Utc::now(),
        athlete_config: &config,
        activities: &activities,
        days: &days,
        plan: Some(plan),
        gear_inventory: gear.as_ref(),
    });
    output.persist(store.root()).map_err(|e| e.to_string())?;
    spawn_cloud_sync_if_connected(store.root().to_path_buf());
    Ok((output.readiness_state, output.authoritative_target))
}

#[tauri::command]
fn reschedule_plan_session(
    state: State<'_, AppState>,
    session_id: String,
    new_date: String,
    expected_revision: Option<i32>,
) -> Result<serde_json::Value, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let saved = store
        .reschedule_plan_session(&session_id, &new_date, expected_revision, "splits-win")
        .map_err(|e| e.to_string())?;
    let (readiness_state, today_adapted_target) =
        recompute_readiness_after_plan_mutation(&store, &db, &saved)?;
    Ok(serde_json::json!({
        "plan": saved,
        "readiness_state": readiness_state,
        "today_adapted_target": today_adapted_target,
    }))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn update_plan_session(
    state: State<'_, AppState>,
    session_id: String,
    title: Option<String>,
    session_type: Option<String>,
    distance_km: Option<Vec<f64>>,
    duration_min: Option<Vec<f64>>,
    hr_cap_bpm: Option<i32>,
    notes: Option<String>,
    expected_revision: Option<i32>,
) -> Result<serde_json::Value, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let parsed_type = match session_type.as_deref() {
        Some(raw) => Some(
            RunTypology::from_str_lossy(raw)
                .ok_or_else(|| format!("Unsupported session typology '{raw}'."))?,
        ),
        None => None,
    };
    let saved = store
        .update_plan_session(
            &session_id,
            title.map(Some),
            parsed_type,
            distance_km,
            duration_min,
            hr_cap_bpm,
            notes.map(Some),
            expected_revision,
            "splits-win",
        )
        .map_err(|e| e.to_string())?;
    let (readiness_state, today_adapted_target) =
        recompute_readiness_after_plan_mutation(&store, &db, &saved)?;
    Ok(serde_json::json!({
        "plan": saved,
        "readiness_state": readiness_state,
        "today_adapted_target": today_adapted_target,
    }))
}

#[tauri::command]
fn apply_calendar_action_proposal(
    state: State<'_, AppState>,
    proposal_json: serde_json::Value,
    expected_revision: Option<i32>,
) -> Result<serde_json::Value, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let proposal: CalendarActionProposal = match proposal_json {
        serde_json::Value::String(raw) => serde_json::from_str(&raw).map_err(|e| e.to_string())?,
        other => serde_json::from_value(other).map_err(|e| e.to_string())?,
    };
    let (saved, outcomes_updated) = store
        .apply_calendar_action_proposal(&proposal, expected_revision, "splits-coach")
        .map_err(|e| e.to_string())?;
    let (readiness_state, today_adapted_target) =
        recompute_readiness_after_plan_mutation(&store, &db, &saved)?;
    let outcomes = load_calendar_outcomes(&store);
    Ok(serde_json::json!({
        "plan": saved,
        "outcomes": outcomes,
        "outcomes_updated": outcomes_updated,
        "readiness_state": readiness_state,
        "today_adapted_target": today_adapted_target,
    }))
}

#[tauri::command]
fn dismiss_calendar_action_proposal(
    state: State<'_, AppState>,
    proposal_id: String,
) -> Result<(), String> {
    let db = state.open_db()?;
    db.dismiss_calendar_action_proposal(&proposal_id)
        .map_err(|e| e.to_string())
}

fn finalize_workout_export(
    filename: String,
    mime_type: &str,
    bytes: &[u8],
    target_path: Option<String>,
    allowed_ext: &[&str],
) -> Result<WorkoutExportPayload, String> {
    let saved_path = if let Some(raw_path) = target_path.filter(|p| !p.trim().is_empty()) {
        let validated = validate_user_path(&raw_path, Some(allowed_ext))?;
        SharedStore::atomic_write_bytes(&validated, bytes).map_err(|e| e.to_string())?;
        Some(validated.display().to_string())
    } else {
        None
    };

    Ok(WorkoutExportPayload {
        filename,
        mime_type: mime_type.to_string(),
        content_base64: coach::base64_encode(bytes),
        saved_path,
    })
}

#[tauri::command]
fn export_session_ics(
    state: State<'_, AppState>,
    session_id: String,
    target_path: Option<String>,
) -> Result<WorkoutExportPayload, String> {
    let store = state.load_store()?;
    let config = store.load_athlete_config().map_err(|e| e.to_string())?;
    let gear: Option<GearInventoryFile> =
        store.read_json("gear_inventory.json").map_err(|e| e.to_string())?;
    let plan = store
        .read_json::<PlanFile>("plan.json")
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "No active plan.json found.".to_string())?;
    let session = plan
        .sessions
        .iter()
        .find(|s| s.id == session_id)
        .ok_or_else(|| format!("Session '{session_id}' not found in plan.json."))?;

    let ics = workout_export::export_session_ics(
        session,
        config.as_ref(),
        gear.as_ref(),
        Utc::now(),
    );
    let filename = workout_export::ics_filename(session);
    finalize_workout_export(
        filename,
        "text/calendar; charset=utf-8",
        ics.as_bytes(),
        target_path,
        &["ics"],
    )
}

#[tauri::command]
fn export_plan_ics(
    state: State<'_, AppState>,
    target_path: Option<String>,
) -> Result<WorkoutExportPayload, String> {
    let store = state.load_store()?;
    let config = store.load_athlete_config().map_err(|e| e.to_string())?;
    let gear: Option<GearInventoryFile> =
        store.read_json("gear_inventory.json").map_err(|e| e.to_string())?;
    let plan = store
        .read_json::<PlanFile>("plan.json")
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "No active plan.json found.".to_string())?;

    let ics = workout_export::export_plan_ics(
        &plan,
        config.as_ref(),
        gear.as_ref(),
        Utc::now(),
    );
    let today_str = Local::now().format("%Y-%m-%d").to_string();
    let filename = workout_export::plan_ics_filename(&plan, &today_str);
    finalize_workout_export(
        filename,
        "text/calendar; charset=utf-8",
        ics.as_bytes(),
        target_path,
        &["ics"],
    )
}

#[tauri::command]
fn export_session_fit(
    state: State<'_, AppState>,
    session_id: String,
    target_path: Option<String>,
) -> Result<WorkoutExportPayload, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let config = store.load_athlete_config().map_err(|e| e.to_string())?;
    let user_profile = db.get_user_profile().ok();
    let plan = store
        .read_json::<PlanFile>("plan.json")
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "No active plan.json found.".to_string())?;
    let session = plan
        .sessions
        .iter()
        .find(|s| s.id == session_id)
        .ok_or_else(|| format!("Session '{session_id}' not found in plan.json."))?;

    let bytes = workout_export::export_session_fit(
        session,
        config.as_ref(),
        user_profile.as_ref().map(|p| &p.runner_config),
        Utc::now(),
    );
    let filename = workout_export::fit_filename(session);
    finalize_workout_export(
        filename,
        "application/octet-stream",
        &bytes,
        target_path,
        &["fit"],
    )
}

#[tauri::command]
async fn refresh_today_body_battery(state: State<'_, AppState>) -> Result<Option<DayRecord>, String> {
    if CredentialStore::read_garmin_key().is_none() {
        return Ok(None);
    }
    let client = garmin::GarminClient::new(None);
    let updated_day = client
        .fetch_today_body_battery()
        .await
        .map_err(|e| e.to_string())?;
    let Some(day) = updated_day else {
        return Ok(None);
    };
    let db = state.open_db()?;
    db.upsert_day(&day).map_err(|e| e.to_string())?;
    let merged = db
        .list_days(14)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|d| d.date == day.date);
    Ok(merged.or(Some(day)))
}

#[tauri::command]
async fn get_or_generate_daily_briefing(
    state: State<'_, AppState>,
    force_refresh: Option<bool>,
) -> Result<DailyBriefingRecord, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let today = Local::now().date_naive();
    let today_str = today.format("%Y-%m-%d").to_string();
    let days = db.list_days(60).map_err(|e| e.to_string())?;
    let now_has_sleep = days
        .iter()
        .find(|d| d.date == today_str)
        .and_then(|d| d.sleep_seconds.or(d.sleep_duration_sec))
        .map_or(false, |s| s > 0);

    if !force_refresh.unwrap_or(false) {
        if let Some(cached) = db.get_daily_briefing(&today_str).map_err(|e| e.to_string())? {
            if cached.had_sleep || !now_has_sleep {
                return Ok(cached);
            }
        }
    }

    let api_key = CredentialStore::read_gemini_key()
        .ok_or_else(|| "Gemini API key required to generate morning briefing.".to_string())?;
    let config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let activities = db.list_activities(100).map_err(|e| e.to_string())?;
    let weights = db.list_weight_entries(200).unwrap_or_default();
    let readiness: Option<ReadinessState> = store.read_json("readiness_state.json").ok().flatten();
    let model_settings = db.load_model_settings().unwrap_or_default();

    let briefing = coach::generate_daily_briefing_with_weights(
        &api_key,
        &store,
        &config,
        &activities,
        &days,
        &weights,
        readiness.as_ref(),
        &model_settings,
        today,
        Utc::now().timestamp(),
    )
    .await?;
    db.upsert_daily_briefing(&briefing).map_err(|e| e.to_string())?;
    Ok(briefing)
}

#[tauri::command]
fn get_analytics_dataset(state: State<'_, AppState>) -> Result<AnalyticsDatasetPayload, String> {
    let db = state.open_db()?;
    let activities = db.list_activities(10_000).map_err(|e| e.to_string())?;
    let days = db.list_days(1_500).map_err(|e| e.to_string())?;
    Ok(AnalyticsDatasetPayload { activities, days })
}

#[tauri::command]
fn get_fitness_and_efficiency_trends(
    state: State<'_, AppState>,
    days: Option<i64>,
) -> Result<trends::FitnessAndEfficiencyTrends, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let config = store.load_athlete_config().map_err(|e| e.to_string())?.unwrap_or_default();
    let user_profile = db.get_user_profile().ok();
    let activities = db.list_activities(20_000).map_err(|e| e.to_string())?;
    let day_records = db.list_days(1_500).map_err(|e| e.to_string())?;
    let fit_cache = db.load_fit_efficiency_cache().unwrap_or_default();
    let is_female = trends::infer_is_female(&config, user_profile.as_ref());
    let today = Local::now().date_naive();
    Ok(trends::compute_fitness_and_efficiency_trends(
        &activities,
        &day_records,
        &config,
        &fit_cache,
        is_female,
        days.unwrap_or(90),
        today,
    ))
}

async fn run_records_computation(
    app: AppHandle,
    store: SharedStore,
    fetch_missing_fits: bool,
) -> Result<RecordsPayload, String> {
    let db_path = store.root().join("state").join("splits.sqlite");
    let mut newly_downloaded_fits = 0usize;
    let mut prefetch_warning: Option<String> = None;

    if fetch_missing_fits {
        let (candidates, config, is_hyrox_map) = {
            let db = Database::open(&db_path).map_err(|e| e.to_string())?;
            let activities = db.list_activities(20_000).map_err(|e| e.to_string())?;
            let cached_ids = db.list_cached_fit_track_ids().map_err(|e| e.to_string())?;
            let profile = db.get_user_profile().unwrap_or_default();
            let config = store
                .load_athlete_config()
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let include_hyrox = is_hyrox_discipline_enabled(&profile, &config);
            let candidates =
                storage::select_records_fit_prefetch_candidates(&activities, &cached_ids, include_hyrox, 25);
            let hyrox_map: std::collections::HashMap<i64, bool> = activities
                .iter()
                .map(|a| (a.garmin_id, a.is_hyrox == Some(true)))
                .collect();
            (candidates, config, hyrox_map)
        };

        if !candidates.is_empty() {
            if CredentialStore::read_garmin_key().is_none() {
                prefetch_warning = Some(
                    "Add your Garmin Personal API key in Settings to download 1Hz FIT tracks for PR candidates."
                        .to_string(),
                );
            } else {
                let client = garmin::GarminClient::new(None);
                let total_dl = candidates.len();
                let db = Database::open(&db_path).map_err(|e| e.to_string())?;
                for (idx, act_id) in candidates.into_iter().enumerate() {
                    let _ = app.emit(
                        "records-progress",
                        serde_json::json!({
                            "processed": idx,
                            "total": total_dl,
                            "message": format!("Downloading FIT tracks for PR candidates ({} / {total_dl})…", idx + 1),
                        }),
                    );
                    match client.download_fit_bytes_fast_429(act_id).await {
                        Ok(bytes) => {
                            if let Ok(mut parsed) = garmin::parse_fit_track(act_id, &bytes, &config) {
                                if is_hyrox_map.get(&act_id).copied().unwrap_or(false) {
                                    parsed.hyrox_dissection =
                                        garmin::dissect_hyrox_laps(&parsed.laps, true);
                                }
                                let _ = db.upsert_fit_track(act_id, &parsed);
                                let _ = db.set_activity_fit_temp_source(act_id, &parsed.temp_source);
                                if parsed.gear_uuid.is_some() {
                                    let _ = db.set_activity_gear(
                                        act_id,
                                        parsed.gear_uuid.as_deref(),
                                        None,
                                    );
                                }
                                gear::record_track_in_index(store.root(), act_id, &parsed);
                                newly_downloaded_fits += 1;
                            }
                        }
                        Err(garmin::GarminError::RateLimited) => {
                            prefetch_warning = Some(format!(
                                "Garmin rate limit (429) reached after {newly_downloaded_fits} FIT downloads. Partial 1Hz results saved — try Recompute again in a few minutes."
                            ));
                            break;
                        }
                        Err(garmin::GarminError::BadKey | garmin::GarminError::NoKey) => {
                            prefetch_warning = Some(
                                "Garmin API key rejected or expired. Update your key in Settings to fetch 1Hz FIT tracks."
                                    .to_string(),
                            );
                            break;
                        }
                        Err(_) => {
                            // Non-fatal single-activity download/ZIP error: skip and continue
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
            }
        }
    }

    let db_path_after_records = store.root().join("state").join("splits.sqlite");
    let app_for_scan = app.clone();
    let mut payload = tokio::task::spawn_blocking(move || {
        let db = Database::open(&db_path).map_err(|e| e.to_string())?;
        db.compute_personal_records_with_progress(|processed, total, msg| {
            let _ = app_for_scan.emit(
                "records-progress",
                serde_json::json!({
                    "processed": processed,
                    "total": total,
                    "message": msg,
                }),
            );
        })
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("Records worker failed: {e}"))??;

    if let Ok(db) = Database::open(&db_path_after_records) {
        let _ = gear::backfill_index_from_db_fit_tracks(store.root(), &db);
        let _ = gear::discover_unknown_gear_uuids(&store, &db);
    }

    payload.newly_downloaded_fits = newly_downloaded_fits;
    payload.prefetch_warning = prefetch_warning;
    Ok(payload)
}

#[tauri::command]
async fn get_records_summary(
    app: AppHandle,
    state: State<'_, AppState>,
    fetch_missing_fits: Option<bool>,
) -> Result<RecordsPayload, String> {
    let store = state.load_store()?;
    run_records_computation(app, store, fetch_missing_fits.unwrap_or(false)).await
}

#[tauri::command]
async fn recompute_records_with_fit_prefetch(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<RecordsPayload, String> {
    let store = state.load_store()?;
    run_records_computation(app, store, true).await
}

#[tauri::command]
fn get_explorer_summary(
    state: State<'_, AppState>,
    sport_filter: Option<String>,
) -> Result<ExplorerSummaryPayload, String> {
    let db = state.open_db()?;
    let activities = db.list_activities(20_000).map_err(|e| e.to_string())?;
    Ok(explorer::compute_explorer_summary(
        &activities,
        sport_filter.as_deref().unwrap_or("run"),
    ))
}

fn normalize_gear_status_str(raw: Option<&str>, fallback: &str) -> String {
    match raw
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("eligible") => "eligible".to_string(),
        Some("gated") => "gated".to_string(),
        Some("retired") | Some("blocked") | Some("not_eligible") => "retired".to_string(),
        _ => fallback.to_string(),
    }
}

fn load_or_init_gear_inventory(store: &SharedStore) -> Result<GearInventoryFile, String> {
    if let Some(existing) = store
        .read_json::<GearInventoryFile>("gear_inventory.json")
        .map_err(|e| e.to_string())?
    {
        return Ok(existing);
    }
    Ok(GearInventoryFile {
        version: 1,
        revision: 0,
        updated_at: Utc::now().to_rfc3339(),
        updated_by: "splits-win".to_string(),
        items: std::collections::HashMap::new(),
        pending: Vec::new(),
    })
}

fn persist_gear_inventory_and_recompute(
    store: &SharedStore,
    db: &Database,
    mut inventory: GearInventoryFile,
) -> Result<(), String> {
    let now = Utc::now();
    inventory.version = 1;
    inventory.revision += 1;
    inventory.updated_at = now.to_rfc3339();
    inventory.updated_by = "splits-win".to_string();
    store
        .write_json_atomic("gear_inventory.json", &inventory)
        .map_err(|e| e.to_string())?;

    let config = store
        .load_athlete_config()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let activities = db.list_activities(200).map_err(|e| e.to_string())?;
    let days = db.list_days(60).map_err(|e| e.to_string())?;
    let today_str = now.format("%Y-%m-%d").to_string();
    let plan = store
        .load_plan_with_auto_rollover(&today_str, &now.to_rfc3339())
        .ok()
        .flatten();
    let output = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &config,
        activities: &activities,
        days: &days,
        plan: plan.as_ref(),
        gear_inventory: Some(&inventory),
    });
    output.persist(store.root()).map_err(|e| e.to_string())?;
    spawn_cloud_sync_if_connected(store.root().to_path_buf());
    Ok(())
}

fn build_gear_forensics_snapshot(
    store: &SharedStore,
    db: &Database,
    include_retired: bool,
) -> Result<gear::GearForensicsSnapshot, String> {
    let fit_index = gear::backfill_index_from_db_fit_tracks(store.root(), db);
    let _ = gear::discover_unknown_gear_uuids(store, db);
    let inv = store
        .read_json::<GearInventoryFile>("gear_inventory.json")
        .map_err(|e| e.to_string())?;
    let activities = db.list_activities(20_000).map_err(|e| e.to_string())?;
    let gear_unavail = db
        .get_setting("gear_sync_unavailable_reason")
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty());

    let mut snapshot = gear::compute_gear_forensics(
        inv.as_ref(),
        &activities,
        &fit_index,
        gear_unavail,
        Utc::now(),
    );
    if !include_retired {
        snapshot.shoes.retain(|s| s.status != "retired");
    }
    Ok(snapshot)
}

#[tauri::command]
fn get_gear_forensics(
    state: State<'_, AppState>,
    include_retired: Option<bool>,
) -> Result<gear::GearForensicsSnapshot, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    build_gear_forensics_snapshot(&store, &db, include_retired.unwrap_or(true))
}

#[tauri::command]
fn update_gear_item(
    state: State<'_, AppState>,
    id: String,
    name: Option<String>,
    status: Option<String>,
    initial_km: Option<f64>,
    retirement_threshold_km: Option<f64>,
    gate_reason: Option<String>,
) -> Result<gear::GearForensicsSnapshot, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let mut inventory = load_or_init_gear_inventory(&store)?;

    let norm_target = garmin::normalize_gear_uuid(&id);
    let key = inventory
        .items
        .keys()
        .find(|k| {
            *k == &id
                || k.eq_ignore_ascii_case(&id)
                || (!norm_target.is_empty() && garmin::normalize_gear_uuid(k) == norm_target)
        })
        .cloned()
        .ok_or_else(|| format!("Shoe '{id}' not found in gear_inventory.json"))?;

    let item = inventory
        .items
        .get_mut(&key)
        .ok_or_else(|| format!("Shoe '{id}' not found in gear_inventory.json"))?;

    if let Some(ref raw_name) = name {
        let trimmed = raw_name.trim();
        if !trimmed.is_empty() {
            item.alias = Some(trimmed.to_string());
            if item.pending_naming == Some(true) {
                item.pending_naming = None;
            }
        }
    }
    if let Some(ref raw_status) = status {
        let canonical = normalize_gear_status_str(Some(raw_status), item.canonical_status());
        let existing_reason = item.resolved_gate_reason();
        item.eligibility = Some(GearEligibility::Detailed {
            status: canonical,
            decided_on: Some(Utc::now().format("%Y-%m-%d").to_string()),
            decided_with: Some("splits-win".to_string()),
            reason: gate_reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or(existing_reason),
        });
    }
    if let Some(init_km) = initial_km {
        if init_km.is_finite() {
            item.initial_km = Some(init_km.max(0.0));
        }
    }
    if let Some(thresh_km) = retirement_threshold_km {
        if thresh_km.is_finite() && thresh_km > 0.0 {
            item.retirement_threshold_km = Some(thresh_km);
        }
    }
    if let Some(ref raw_reason) = gate_reason {
        let trimmed = raw_reason.trim();
        item.gate_reason = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        if let Some(GearEligibility::Detailed { reason, .. }) = &mut item.eligibility {
            *reason = item.gate_reason.clone();
        }
    }

    if item.pending_naming != Some(true) {
        let norm_key = garmin::normalize_gear_uuid(&key);
        if !norm_key.is_empty() {
            inventory
                .pending
                .retain(|p| garmin::normalize_gear_uuid(&p.uuid) != norm_key);
        }
    }

    persist_gear_inventory_and_recompute(&store, &db, inventory)?;
    build_gear_forensics_snapshot(&store, &db, true)
}

#[tauri::command]
fn add_manual_gear_item(
    state: State<'_, AppState>,
    name: String,
    status: Option<String>,
    initial_km: Option<f64>,
    retirement_threshold_km: Option<f64>,
    gate_reason: Option<String>,
) -> Result<gear::GearForensicsSnapshot, String> {
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() {
        return Err("Shoe name cannot be empty.".to_string());
    }
    let store = state.load_store()?;
    let db = state.open_db()?;
    let mut inventory = load_or_init_gear_inventory(&store)?;

    let base_slug = format!("manual-{}", gear::slug_from_text(trimmed_name));
    let mut key = base_slug.clone();
    let mut suffix = 2usize;
    while inventory.items.contains_key(&key) {
        key = format!("{base_slug}-{suffix}");
        suffix += 1;
    }

    let canonical_status = normalize_gear_status_str(status.as_deref(), "eligible");
    let cleaned_reason = gate_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let init_km = initial_km.filter(|v| v.is_finite()).unwrap_or(0.0).max(0.0);
    let threshold_km = retirement_threshold_km
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(600.0);

    inventory.items.insert(
        key,
        GearItem {
            garmin: None,
            alias: Some(trimmed_name.to_string()),
            notes: None,
            eligibility: Some(GearEligibility::Detailed {
                status: canonical_status,
                decided_on: Some(Utc::now().format("%Y-%m-%d").to_string()),
                decided_with: Some("splits-win".to_string()),
                reason: cleaned_reason.clone(),
            }),
            pending_naming: None,
            retirement_threshold_km: Some(threshold_km),
            initial_km: Some(init_km),
            gate_reason: cleaned_reason,
        },
    );

    persist_gear_inventory_and_recompute(&store, &db, inventory)?;
    build_gear_forensics_snapshot(&store, &db, true)
}

#[tauri::command]
fn name_pending_gear_item(
    state: State<'_, AppState>,
    uuid: String,
    name: String,
    status: String,
    initial_km: Option<f64>,
    retirement_threshold_km: Option<f64>,
    gate_reason: Option<String>,
) -> Result<gear::GearForensicsSnapshot, String> {
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() {
        return Err("Shoe name cannot be empty.".to_string());
    }
    let store = state.load_store()?;
    let db = state.open_db()?;
    let mut inventory = load_or_init_gear_inventory(&store)?;

    let formatted_uuid = garmin::format_gear_uuid(&uuid);
    let norm_uuid = garmin::normalize_gear_uuid(&formatted_uuid);
    if norm_uuid.is_empty() {
        return Err("Invalid gear UUID.".to_string());
    }

    let key = inventory
        .items
        .keys()
        .find(|k| garmin::normalize_gear_uuid(k) == norm_uuid)
        .cloned()
        .unwrap_or_else(|| formatted_uuid.clone());

    let canonical_status = normalize_gear_status_str(Some(&status), "eligible");
    let cleaned_reason = gate_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let init_km = initial_km.filter(|v| v.is_finite()).unwrap_or(0.0).max(0.0);
    let threshold_km = retirement_threshold_km
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(600.0);

    let entry = inventory.items.entry(key).or_insert_with(|| GearItem {
        garmin: Some(GearGarminMeta {
            name: Some(trimmed_name.to_string()),
            brand: None,
            model: None,
            gear_type: Some("SHOES".to_string()),
            status: Some(if canonical_status == "retired" {
                "RETIRED".to_string()
            } else {
                "ACTIVE".to_string()
            }),
            distance_used_m: None,
            activities_linked: None,
            max_usage_distance_m: None,
            first_use: None,
            retrieved_at: None,
        }),
        alias: Some(trimmed_name.to_string()),
        notes: None,
        eligibility: None,
        pending_naming: None,
        retirement_threshold_km: Some(threshold_km),
        initial_km: Some(init_km),
        gate_reason: cleaned_reason.clone(),
    });

    entry.alias = Some(trimmed_name.to_string());
    entry.pending_naming = None;
    entry.initial_km = Some(init_km);
    entry.retirement_threshold_km = Some(threshold_km);
    entry.gate_reason = cleaned_reason.clone();
    entry.eligibility = Some(GearEligibility::Detailed {
        status: canonical_status.clone(),
        decided_on: Some(Utc::now().format("%Y-%m-%d").to_string()),
        decided_with: Some("splits-win".to_string()),
        reason: cleaned_reason,
    });
    if let Some(ref mut g) = entry.garmin {
        g.name = Some(trimmed_name.to_string());
        if canonical_status == "retired" {
            g.status = Some("RETIRED".to_string());
        } else if g.status.as_deref() == Some("RETIRED") {
            g.status = Some("ACTIVE".to_string());
        }
    }

    inventory
        .pending
        .retain(|p| garmin::normalize_gear_uuid(&p.uuid) != norm_uuid);

    persist_gear_inventory_and_recompute(&store, &db, inventory)?;
    build_gear_forensics_snapshot(&store, &db, true)
}

#[tauri::command]
fn get_cached_health_takes(state: State<'_, AppState>) -> Result<CachedHealthTakes, String> {
    let db = state.open_db()?;
    let days = db.list_days(90).map_err(|e| e.to_string())?;
    let latest_sleep_date = days
        .iter()
        .find(|d| d.sleep_seconds.or(d.sleep_duration_sec).unwrap_or(0) > 0)
        .map(|d| d.date.clone());
    let latest_hrv_date = days
        .iter()
        .find(|d| d.hrv_last_night.unwrap_or(0) > 0)
        .map(|d| d.date.clone());

    let sleep_take = match latest_sleep_date {
        Some(ref date) => db.get_scoped_briefing("sleep_take", date).ok().flatten(),
        None => None,
    };
    let hrv_take = match latest_hrv_date {
        Some(ref date) => db.get_scoped_briefing("hrv_take", date).ok().flatten(),
        None => None,
    };
    Ok(CachedHealthTakes {
        sleep_take,
        hrv_take,
    })
}

#[tauri::command]
async fn get_or_generate_sleep_take(
    state: State<'_, AppState>,
    force_refresh: Option<bool>,
) -> Result<DailyBriefingRecord, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let days = db.list_days(90).map_err(|e| e.to_string())?;
    let latest_night = days
        .iter()
        .find(|d| d.sleep_seconds.or(d.sleep_duration_sec).unwrap_or(0) > 0)
        .map(|d| d.date.clone())
        .ok_or_else(|| "No sleep nights synced yet.".to_string())?;

    if !force_refresh.unwrap_or(false) {
        if let Some(cached) = db
            .get_scoped_briefing("sleep_take", &latest_night)
            .map_err(|e| e.to_string())?
        {
            return Ok(cached);
        }
    }

    let api_key = CredentialStore::read_gemini_key()
        .ok_or_else(|| "Gemini API key required to generate Sleep Take.".to_string())?;
    let config = store
        .load_athlete_config()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let model_settings = db.load_model_settings().unwrap_or_default();
    let take = coach::generate_health_take(
        "sleep_take",
        &api_key,
        &store,
        &config,
        &[],
        &days,
        &model_settings,
        &latest_night,
        Local::now().date_naive(),
    )
    .await?;
    db.upsert_scoped_briefing("sleep_take", &take)
        .map_err(|e| e.to_string())?;
    Ok(take)
}

#[tauri::command]
async fn get_or_generate_hrv_take(
    state: State<'_, AppState>,
    force_refresh: Option<bool>,
) -> Result<DailyBriefingRecord, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let days = db.list_days(400).map_err(|e| e.to_string())?;
    let latest_hrv_date = days
        .iter()
        .find(|d| d.hrv_last_night.unwrap_or(0) > 0)
        .map(|d| d.date.clone())
        .ok_or_else(|| "No HRV nights synced yet.".to_string())?;

    if !force_refresh.unwrap_or(false) {
        if let Some(cached) = db
            .get_scoped_briefing("hrv_take", &latest_hrv_date)
            .map_err(|e| e.to_string())?
        {
            return Ok(cached);
        }
    }

    let api_key = CredentialStore::read_gemini_key()
        .ok_or_else(|| "Gemini API key required to generate HRV Take.".to_string())?;
    let config = store
        .load_athlete_config()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let activities = db.list_activities(500).map_err(|e| e.to_string())?;
    let model_settings = db.load_model_settings().unwrap_or_default();
    let take = coach::generate_health_take(
        "hrv_take",
        &api_key,
        &store,
        &config,
        &activities,
        &days,
        &model_settings,
        &latest_hrv_date,
        Local::now().date_naive(),
    )
    .await?;
    db.upsert_scoped_briefing("hrv_take", &take)
        .map_err(|e| e.to_string())?;
    Ok(take)
}

#[tauri::command]
async fn get_or_generate_activity_take(
    state: State<'_, AppState>,
    garmin_id: i64,
    force_refresh: Option<bool>,
) -> Result<DailyBriefingRecord, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let activities = db.list_activities(10_000).map_err(|e| e.to_string())?;
    let activity = activities
        .iter()
        .find(|a| a.garmin_id == garmin_id)
        .cloned()
        .ok_or_else(|| format!("Activity {garmin_id} not found."))?;
    let now = Utc::now();
    let activity_start = chrono::DateTime::parse_from_rfc3339(&activity.start_iso)
        .map(|dt| dt.with_timezone(&Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(&activity.start_iso, "%Y-%m-%dT%H:%M:%S")
                .or_else(|_| {
                    chrono::NaiveDateTime::parse_from_str(
                        &activity.start_iso,
                        "%Y-%m-%d %H:%M:%S",
                    )
                })
                .map(|ndt| chrono::DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc))
        })
        .unwrap_or(now);
    let historical = coach::is_historical_activity(activity_start, now);
    let scope = if historical {
        "activity_take_hist_v2"
    } else {
        "activity_take_v2"
    };
    let cache_key = garmin_id.to_string();

    if !force_refresh.unwrap_or(false) {
        if let Some(cached) = db
            .get_scoped_briefing(scope, &cache_key)
            .map_err(|e| e.to_string())?
        {
            return Ok(cached);
        }
    }

    let api_key = CredentialStore::read_gemini_key()
        .ok_or_else(|| "Gemini API key required to generate Activity Take.".to_string())?;
    let config = store
        .load_athlete_config()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let days = db.list_days(5_000).map_err(|e| e.to_string())?;
    let day_key = activity.start_iso.get(..10).unwrap_or("");
    let morning = days.iter().find(|d| d.date == day_key);
    let readiness: Option<ReadinessState> = if historical {
        None
    } else {
        store.read_json("readiness_state.json").ok().flatten()
    };
    let model_settings = db.load_model_settings().unwrap_or_default();

    let take = coach::generate_activity_take(
        &api_key,
        &store,
        &config,
        &activity,
        &activities,
        morning,
        readiness.as_ref(),
        &model_settings,
        now,
    )
    .await?;
    db.upsert_scoped_briefing(scope, &take)
        .map_err(|e| e.to_string())?;
    Ok(take)
}

#[tauri::command]
async fn get_night_hrv_readings(date: String) -> Result<NightHrvDetail, String> {
    let valid_date = validate_iso_date(&date)?;
    if CredentialStore::read_garmin_key().is_none() {
        return Ok(NightHrvDetail {
            date: valid_date,
            ..Default::default()
        });
    }
    let client = garmin::GarminClient::new(None);
    client.fetch_hrv_night(&valid_date).await.map_err(|e| e.to_string())
}

#[tauri::command]
fn import_training_ledger(state: State<'_, AppState>, source_path: String) -> Result<usize, String> {
    let src_pb = validate_user_path(&source_path, Some(&["txt", "jsonl"]))?;
    let meta = std::fs::symlink_metadata(&src_pb).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("Selected ledger path must be a regular non-symlink file.".to_string());
    }
    if meta.len() > 20 * 1024 * 1024 {
        return Err("Selected ledger file exceeds 20 MB limit.".to_string());
    }
    let store = state.load_store()?;
    let raw = std::fs::read_to_string(&src_pb).map_err(|e| e.to_string())?;
    if raw.trim().is_empty() {
        return Err("Selected ledger file is empty.".to_string());
    }
    store
        .write_text_atomic("ASPI_Training_Log.txt", &raw)
        .map_err(|e| e.to_string())?;
    Ok(raw.lines().count())
}

#[tauri::command]
fn export_training_ledger(state: State<'_, AppState>, target_path: String) -> Result<usize, String> {
    let target_pb = validate_user_path(&target_path, Some(&["txt", "jsonl"]))?;
    let store = state.load_store()?;
    let raw = store
        .read_text("ASPI_Training_Log.txt")
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    if raw.trim().is_empty() {
        return Err("Training ledger (ASPI_Training_Log.txt) is currently empty.".to_string());
    }
    SharedStore::atomic_write_bytes(&target_pb, raw.as_bytes()).map_err(|e| e.to_string())?;
    Ok(raw.lines().count())
}

fn spawn_cloud_sync_if_connected(shared_dir: PathBuf) {
    if cfg!(test) {
        return;
    }
    if CredentialStore::read_google_drive_credentials()
        .refresh_token
        .is_none()
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        if let Ok(store) = SharedStore::new(Some(shared_dir)) {
            let report = cloud_sync::sync_now(&store).await;
            if let Some(err) = report.error {
                eprintln!("[cloud_sync] background sync error: {err}");
            }
        }
    });
}

#[tauri::command]
fn get_cloud_sync_status() -> Result<cloud_sync::CloudSyncStatus, String> {
    Ok(cloud_sync::get_cloud_sync_status())
}

#[tauri::command]
fn save_google_drive_client_config(
    client_id: String,
    client_secret: Option<String>,
) -> Result<cloud_sync::CloudSyncStatus, String> {
    CredentialStore::save_google_drive_client_config(&client_id, client_secret.as_deref())
        .map_err(|e| e.to_string())?;
    Ok(cloud_sync::get_cloud_sync_status())
}

#[tauri::command]
async fn sign_in_google_drive(
    app: AppHandle,
    state: State<'_, AppState>,
    client_id: String,
    client_secret: Option<String>,
) -> Result<cloud_sync::CloudSyncStatus, String> {
    let store = state.load_store()?;
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = &client_secret;
        cloud_sync::sign_in_mobile(&app, &client_id).await?;
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = &app;
        cloud_sync::sign_in_desktop(&client_id, client_secret.as_deref()).await?;
    }
    let _ = cloud_sync::sync_now(&store).await;
    Ok(cloud_sync::get_cloud_sync_status())
}

#[tauri::command]
async fn sync_google_drive_now(
    state: State<'_, AppState>,
) -> Result<cloud_sync::CloudSyncReport, String> {
    let store = state.load_store()?;
    Ok(cloud_sync::sync_now(&store).await)
}

#[tauri::command]
fn disconnect_google_drive() -> Result<cloud_sync::CloudSyncStatus, String> {
    CredentialStore::clear_google_drive_tokens().map_err(|e| e.to_string())?;
    cloud_sync::clear_cached_status();
    Ok(cloud_sync::get_cloud_sync_status())
}

#[tauri::command]
fn set_cloud_sync_api_keys(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<cloud_sync::CloudSyncStatus, String> {
    CredentialStore::set_sync_api_keys(enabled).map_err(|e| e.to_string())?;
    state.settings.lock().unwrap().sync_api_keys = enabled;
    if enabled {
        if let Ok(store) = state.load_store() {
            spawn_cloud_sync_if_connected(store.root().to_path_buf());
        }
    }
    Ok(cloud_sync::get_cloud_sync_status())
}

pub fn complete_onboarding_from_cloud_restore_with(
    store: &SharedStore,
    db: &Database,
) -> Result<UserProfile, String> {
    let mut profile = db.get_user_profile().unwrap_or_default();
    if let Ok(Some(cfg)) = store.load_athlete_config() {
        profile.athlete_type = AthleteType::from_training_discipline(cfg.resolved_discipline());
        if let Some(race_name) = cfg
            .objective
            .race_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            profile.runner_config.primary_distance = Some(race_name.to_string());
        }
        profile.runner_config.hr_first_governor = cfg.medical.enforce_easy_hr_ceiling;
        if cfg.medical.min_pace_sec_per_km.is_some() {
            profile.runner_config.pace_floor_sec_per_km = cfg.medical.min_pace_sec_per_km;
        }
        if cfg.specs.max_hr.is_some() {
            profile.runner_config.max_hr_bpm = cfg.specs.max_hr;
        }
        if cfg.specs.resting_hr_baseline.is_some() {
            profile.runner_config.resting_hr_bpm = cfg.specs.resting_hr_baseline;
        }
        if cfg.specs.vt1_ceiling_bpm.is_some() {
            profile.runner_config.vt1_bpm = cfg.specs.vt1_ceiling_bpm;
        }
        if let Some(hybrid) = cfg.objective.hybrid_profile {
            if let Some(div) = hybrid
                .division
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                profile.hyrox_config.division = Some(div.to_string());
            }
            if !hybrid.focus_stations.is_empty() {
                profile.hyrox_config.weak_stations = hybrid.focus_stations;
            }
        }
    }
    profile.onboarding_completed = true;
    db.save_user_profile(&profile).map_err(|e| e.to_string())?;

    let has_profile_md = store
        .read_text("COACH_PROFILE.md")
        .map_err(|e| e.to_string())?
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let has_plan_md = store
        .read_text("TRAINING_PLAN.md")
        .map_err(|e| e.to_string())?
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if has_profile_md || has_plan_md {
        let mut flow = store.load_first_use_state().unwrap_or_default();
        flow.stage = FirstUseStage::Active;
        store
            .save_first_use_state(&flow)
            .map_err(|e| e.to_string())?;
    }

    Ok(profile)
}

#[tauri::command]
fn complete_onboarding_from_cloud_restore(
    state: State<'_, AppState>,
) -> Result<UserProfile, String> {
    let store = state.load_store()?;
    let db = state.open_db()?;
    let profile = complete_onboarding_from_cloud_restore_with(&store, &db)?;
    state.settings.lock().unwrap().profile_onboarded = true;
    Ok(profile)
}

fn evaluate_and_persist_readiness(
    store: &SharedStore,
    db: &Database,
) -> Result<(ReadinessState, AuthoritativeTarget), String> {
    let config = store
        .load_athlete_config()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let activities = db.list_activities(200).map_err(|e| e.to_string())?;
    let days = db.list_days(60).map_err(|e| e.to_string())?;
    let now = Utc::now();
    let today_str = now.format("%Y-%m-%d").to_string();
    let plan = store
        .load_plan_with_auto_rollover(&today_str, &now.to_rfc3339())
        .map_err(|e| e.to_string())?;
    let gear: Option<GearInventoryFile> = store
        .read_json("gear_inventory.json")
        .map_err(|e| e.to_string())?;
    let output = ReadinessEngine::evaluate(ReadinessInput {
        now,
        athlete_config: &config,
        activities: &activities,
        days: &days,
        plan: plan.as_ref(),
        gear_inventory: gear.as_ref(),
    });
    output.persist(store.root()).map_err(|e| e.to_string())?;
    Ok((output.readiness_state, output.authoritative_target))
}

pub async fn run_morning_readiness_check(
    store: &SharedStore,
    force: bool,
    now_local: chrono::DateTime<chrono::Local>,
) -> Result<scheduler::MorningNotificationPayload, String> {
    let today = now_local.format("%Y-%m-%d").to_string();
    let db_path = store.root().join("state").join("splits.sqlite");

    {
        let db = Database::open(&db_path).map_err(|e| e.to_string())?;
        let cfg = db
            .get_morning_notification_config()
            .map_err(|e| e.to_string())?;
        if !force {
            if !cfg.enabled {
                return Ok(scheduler::MorningNotificationPayload {
                    should_notify: false,
                    title: String::new(),
                    body: String::new(),
                    date: today,
                    reason: "disabled".to_string(),
                });
            }
            if !scheduler::should_evaluate_morning_window(
                now_local.hour(),
                now_local.minute(),
                &cfg.time_hhmm,
                cfg.last_sent_date.as_deref(),
                &today,
            ) {
                return Ok(scheduler::MorningNotificationPayload {
                    should_notify: false,
                    title: String::new(),
                    body: String::new(),
                    date: today,
                    reason: "outside_window_or_already_sent".to_string(),
                });
            }
        }
    }

    if !force {
        let drive_connected = CredentialStore::read_google_drive_credentials()
            .refresh_token
            .is_some();
        if drive_connected {
            let _ = cloud_sync::sync_now(store).await;
        }
        if CredentialStore::read_garmin_key().is_some() {
            let _ = perform_full_garmin_sync(None, store, false, true).await;
        }
        if drive_connected {
            let _ = cloud_sync::sync_now(store).await;
        }
    }

    let db = Database::open(&db_path).map_err(|e| e.to_string())?;
    let days = db.list_days(14).map_err(|e| e.to_string())?;
    let sleep_synced = days
        .iter()
        .find(|d| d.date == today)
        .map_or(false, |d| {
            d.sleep_seconds.or(d.sleep_duration_sec).unwrap_or(0) > 0
        });

    if !force && !scheduler::should_dispatch_for_sleep_state(sleep_synced, now_local.hour()) {
        return Ok(scheduler::MorningNotificationPayload {
            should_notify: false,
            title: String::new(),
            body: String::new(),
            date: today,
            reason: "waiting_for_sleep".to_string(),
        });
    }

    let cached_state: Option<ReadinessState> = store.read_json("readiness_state.json").ok().flatten();
    let cached_target: Option<AuthoritativeTarget> =
        store.read_json("today_adapted_target.json").ok().flatten();

    let (readiness_state, target) = match (cached_state, cached_target) {
        (Some(s), Some(t)) => (s, Some(t)),
        _ => {
            let (s, t) = evaluate_and_persist_readiness(store, &db)?;
            (s, Some(t))
        }
    };

    let (title, body) =
        scheduler::format_morning_notification(&readiness_state, target.as_ref(), sleep_synced);

    if !force {
        db.set_morning_notification_last_sent_date(Some(&today))
            .map_err(|e| e.to_string())?;
    }

    Ok(scheduler::MorningNotificationPayload {
        should_notify: true,
        title,
        body,
        date: today,
        reason: if force {
            "test".to_string()
        } else {
            "dispatched".to_string()
        },
    })
}

#[tauri::command]
fn get_morning_notification_config(
    state: State<'_, AppState>,
) -> Result<scheduler::MorningNotificationConfig, String> {
    let db = state.open_db()?;
    db.get_morning_notification_config()
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn save_morning_notification_config(
    state: State<'_, AppState>,
    enabled: bool,
    time_hhmm: String,
) -> Result<scheduler::MorningNotificationConfig, String> {
    let db = state.open_db()?;
    db.save_morning_notification_config(enabled, &time_hhmm)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn send_test_morning_notification(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<scheduler::MorningNotificationPayload, String> {
    let store = state.load_store()?;
    let payload = run_morning_readiness_check(&store, true, Local::now()).await?;
    #[cfg(not(target_os = "android"))]
    {
        let _ = &app;
        use tauri_plugin_notification::NotificationExt;
        let _ = app
            .notification()
            .builder()
            .title(&payload.title)
            .body(&payload.body)
            .show();
    }
    #[cfg(target_os = "android")]
    {
        let _ = &app;
    }
    Ok(payload)
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_aspi_splits_1coach_MorningReadinessWorker_nativeRunMorningCheck<
    'local,
>(
    mut env: jni::JNIEnv<'local>,
    _class: jni::objects::JClass<'local>,
    files_dir: jni::objects::JString<'local>,
    force: jni::sys::jboolean,
) -> jni::sys::jstring {
    let today = Local::now().format("%Y-%m-%d").to_string();
    let files_dir_rust: String = match env.get_string(&files_dir) {
        Ok(s) => s.into(),
        Err(err) => {
            let fallback = scheduler::MorningNotificationPayload {
                should_notify: false,
                title: String::new(),
                body: String::new(),
                date: today,
                reason: format!("error: invalid files_dir: {err}"),
            };
            let json = serde_json::to_string(&fallback).unwrap_or_default();
            return env
                .new_string(json)
                .map(|s| s.into_raw())
                .unwrap_or(std::ptr::null_mut());
        }
    };

    let force_bool = force != 0;
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        storage::set_app_data_dir_override(PathBuf::from(files_dir_rust));
        let store = SharedStore::new(None).map_err(|e| e.to_string())?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(run_morning_readiness_check(
            &store,
            force_bool,
            Local::now(),
        ))
    }));

    let payload = match outcome {
        Ok(Ok(p)) => p,
        Ok(Err(err)) => scheduler::MorningNotificationPayload {
            should_notify: false,
            title: String::new(),
            body: String::new(),
            date: today,
            reason: format!("error: {err}"),
        },
        Err(_) => scheduler::MorningNotificationPayload {
            should_notify: false,
            title: String::new(),
            body: String::new(),
            date: today,
            reason: "error: panic in nativeRunMorningCheck".to_string(),
        },
    };

    let json = serde_json::to_string(&payload).unwrap_or_else(|_| {
        r#"{"should_notify":false,"title":"","body":"","date":"","reason":"error: serialize"}"#
            .to_string()
    });
    env.new_string(json)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[allow(unused_mut)]
    let mut builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_deep_link::init());

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        builder = builder
            .plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::LaunchAgent,
                None,
            ))
            .plugin(tauri_plugin_updater::Builder::new().build())
            .plugin(tauri_plugin_process::init());
    }

    builder
        .manage(AppState {
            settings: Mutex::new(AppSettings::default()),
        })
        .setup(|app| {
            app.deep_link().on_open_url(|event| {
                for url in event.urls() {
                    eprintln!(
                        "[SplitsOAuth] deep_link on_open_url: {}",
                        cloud_sync::redact_oauth_url_for_log(url.as_str())
                    );
                    let _ = cloud_sync::handle_mobile_oauth_redirect(url.as_str());
                }
            });
            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                if let Ok(dir) = app.path().app_data_dir() {
                    storage::set_app_data_dir_override(dir);
                }
            }
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                let show_i = MenuItem::with_id(app, "show", "Open 1Hz", true, None::<&str>)?;
                let quit_i = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&show_i, &quit_i])?;
                let _tray = TrayIconBuilder::new()
                    .tooltip("1Hz")
                    .menu(&menu)
                    .on_menu_event(|app, event| match event.id.as_ref() {
                        "show" => {
                            if let Some(w) = app.get_webview_window("main") {
                                let _ = w.show();
                                let _ = w.set_focus();
                            }
                        }
                        "quit" => app.exit(0),
                        _ => {}
                    })
                    .build(app)?;

                let ticker_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    loop {
                        let now_local = Local::now();
                        let eligible_store = (|| -> Option<SharedStore> {
                            let app_state = ticker_handle.state::<AppState>();
                            let store = app_state.load_store().ok()?;
                            let db = Database::open(&store.root().join("state").join("splits.sqlite")).ok()?;
                            let cfg = db.get_morning_notification_config().ok()?;
                            let today = now_local.format("%Y-%m-%d").to_string();
                            if cfg.enabled
                                && scheduler::should_evaluate_morning_window(
                                    now_local.hour(),
                                    now_local.minute(),
                                    &cfg.time_hhmm,
                                    cfg.last_sent_date.as_deref(),
                                    &today,
                                )
                            {
                                Some(store)
                            } else {
                                None
                            }
                        })();
                        if let Some(store) = eligible_store {
                            if let Ok(payload) =
                                run_morning_readiness_check(&store, false, now_local).await
                            {
                                if payload.should_notify {
                                    use tauri_plugin_notification::NotificationExt;
                                    let _ = ticker_handle
                                        .notification()
                                        .builder()
                                        .title(&payload.title)
                                        .body(&payload.body)
                                        .show();
                                }
                            }
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(600)).await;
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_bootstrap_state,
            list_activities_page,
            save_garmin_key,
            verify_garmin_key,
            verify_gemini_key,
            clean_slate_reset,
            probe_fit_baseline,
            save_gemini_key,
            save_uiserver_token,
            save_global_model_settings,
            save_coach_model_override,
            save_athlete_config,
            save_user_profile,
            reclassify_activity_as_hyrox,
            set_execution_mode,
            set_custom_shared_dir,
            recompute_readiness,
            sync_garmin_now,
            backfill_lifetime_history,
            refresh_activity_metadata,
            queue_intake_file,
            remove_intake_file,
            set_auto_calibrate_after_sync,
            advance_first_use_stage,
            complete_history_sync_stage,
            build_coach_packet,
            send_coach_message,
            get_chat_history,
            save_chat_history,
            clear_chat_history,
            apply_coach_proposal,
            build_local_profile_proposal,
            generate_starter_coach_files,
            get_activity_detail,
            save_activity_post_run_context,
            export_1hz_csv,
            import_training_ledger,
            export_training_ledger,
            get_or_generate_daily_briefing,
            get_analytics_dataset,
            get_fitness_and_efficiency_trends,
            get_records_summary,
            recompute_records_with_fit_prefetch,
            get_explorer_summary,
            get_gear_forensics,
            update_gear_item,
            add_manual_gear_item,
            name_pending_gear_item,
            get_cached_health_takes,
            get_or_generate_sleep_take,
            get_or_generate_hrv_take,
            get_or_generate_activity_take,
            get_night_hrv_readings,
            refresh_today_body_battery,
            get_plan_file,
            save_plan_envelope,
            get_calendar_data,
            reschedule_plan_session,
            update_plan_session,
            apply_calendar_action_proposal,
            dismiss_calendar_action_proposal,
            export_session_ics,
            export_plan_ics,
            export_session_fit,
            set_theme_mode,
            get_cloud_sync_status,
            save_google_drive_client_config,
            sign_in_google_drive,
            sync_google_drive_now,
            disconnect_google_drive,
            set_cloud_sync_api_keys,
            complete_onboarding_from_cloud_restore,
            get_morning_notification_config,
            save_morning_notification_config,
            send_test_morning_notification,
        ])
        .run(tauri::generate_context!())
        .expect("error while running 1Hz");
}
