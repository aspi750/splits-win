use crate::garmin::{format_gear_uuid, normalize_gear_uuid};
use crate::models::{
    classify_sport_family, ActivityRecord, FitTrackAnalysis, GearEligibility, GearGarminMeta,
    GearInventoryFile, GearItem, GearPendingItem, SportFamily,
};
use crate::storage::{Database, SharedStore};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const GEAR_FIT_INDEX_FILENAME: &str = "gear_fit_index.json";
pub const GEAR_FIT_INDEX_VERSION: u32 = 1;

pub const MINIMUM_BIOMECHANICAL_SESSIONS: usize = 4;
pub const LEFT_STANCE_IMBALANCE_THRESHOLD_PCT: f64 = 52.8;

pub const DEGRADING_GCT_DELTA_MS: f64 = 6.0;
pub const DEGRADING_VO_DELTA_MM: f64 = 4.0;
pub const DEGRADING_VO_DELTA_PCT: f64 = 5.0;
pub const DEGRADING_STANCE_OVER_52_8_DELTA_PP: f64 = 5.0;

pub const WATCH_GCT_DELTA_MS: f64 = 3.6;
pub const WATCH_VO_DELTA_MM: f64 = 2.4;
pub const WATCH_VO_DELTA_PCT: f64 = 3.0;
pub const WATCH_STANCE_OVER_52_8_DELTA_PP: f64 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MileageBand {
    Fresh,
    Mid,
    RetireSoon,
    Overdue,
}

impl MileageBand {
    pub fn classify(wear_pct: f64) -> Self {
        if wear_pct >= 100.0 {
            Self::Overdue
        } else if wear_pct >= 90.0 {
            Self::RetireSoon
        } else if wear_pct >= 70.0 {
            Self::Mid
        } else {
            Self::Fresh
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Mid => "mid",
            Self::RetireSoon => "retire_soon",
            Self::Overdue => "overdue",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForensicsStatus {
    BuildingBaseline,
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WearAlert {
    Nominal,
    Watch,
    Degrading,
}

impl WearAlert {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Nominal => "nominal",
            Self::Watch => "watch",
            Self::Degrading => "degrading",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GearFitIndexEntry {
    #[serde(default)]
    pub gear_uuids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gct_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_stance_balance_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_stance_over_52_8_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vertical_oscillation_mm: Option<f64>,
    #[serde(default)]
    pub parser_version: u32,
}

impl GearFitIndexEntry {
    pub fn extract(track: &FitTrackAnalysis) -> Self {
        let mut uuids: Vec<String> = Vec::new();
        for raw in track
            .gear_uuids
            .iter()
            .map(String::as_str)
            .chain(track.gear_uuid.as_deref())
        {
            let formatted = format_gear_uuid(raw);
            let norm = normalize_gear_uuid(&formatted);
            if !norm.is_empty() && !uuids.iter().any(|u| normalize_gear_uuid(u) == norm) {
                uuids.push(formatted);
            }
        }
        let bio = track.forensic_telemetry.as_ref();
        Self {
            gear_uuids: uuids,
            gct_ms: bio.and_then(|b| b.gct_ms.as_ref()).map(|m| m.mean),
            left_stance_balance_pct: bio
                .and_then(|b| b.stance_balance_l_pct.as_ref())
                .map(|m| m.mean),
            left_stance_over_52_8_pct: bio.and_then(|b| b.left_stance_over_52_8_pct),
            vertical_oscillation_mm: bio
                .and_then(|b| b.vertical_oscillation_mm.as_ref())
                .map(|m| m.mean),
            parser_version: track.parser_version,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GearFitIndexFile {
    #[serde(default = "default_index_version")]
    pub version: u32,
    #[serde(default)]
    pub entries: HashMap<i64, GearFitIndexEntry>,
}

fn default_index_version() -> u32 {
    GEAR_FIT_INDEX_VERSION
}

impl Default for GearFitIndexFile {
    fn default() -> Self {
        Self {
            version: GEAR_FIT_INDEX_VERSION,
            entries: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BiomechanicsWindowSummary {
    pub session_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gct_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_stance_balance_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_stance_over_52_8_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vertical_oscillation_mm: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShoeWearPoint {
    pub activity_id: i64,
    pub date: String,
    pub date_string: String,
    pub cumulative_km: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gct_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_stance_balance_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_stance_over_52_8_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vertical_oscillation_mm: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShoeBiomechanicsForensics {
    pub forensics_status: ForensicsStatus,
    pub wear_alert: WearAlert,
    pub alert_reasons: Vec<String>,
    pub session_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub early_baseline: Option<BiomechanicsWindowSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_window: Option<BiomechanicsWindowSummary>,
    pub series: Vec<ShoeWearPoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GearShoeForensicsCard {
    pub id: String,
    pub uuid: String,
    pub name: String,
    pub status: String,
    pub is_pending_naming: bool,
    pub initial_km: f64,
    pub logged_km: f64,
    pub total_km: f64,
    pub retirement_threshold_km: f64,
    pub wear_pct: f64,
    pub mileage_band: MileageBand,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub most_recent_run_title: Option<String>,
    pub run_count: i32,
    pub matched_run_count: usize,
    pub includes_garmin_baseline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_reason: Option<String>,
    pub biomechanics: ShoeBiomechanicsForensics,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GearForensicsSnapshot {
    pub generated_at: String,
    pub shoes: Vec<GearShoeForensicsCard>,
    pub eligible_count: usize,
    pub gated_count: usize,
    pub retired_count: usize,
    pub total_logged_km: f64,
    pub active_alert_count: usize,
    pub indexed_fit_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gear_sync_unavailable_reason: Option<String>,
}

// MARK: - Persistent gear_fit_index.json

pub fn gear_fit_index_path(shared_root: &Path) -> PathBuf {
    shared_root.join("state").join(GEAR_FIT_INDEX_FILENAME)
}

pub fn load_gear_fit_index(shared_root: &Path) -> GearFitIndexFile {
    let path = gear_fit_index_path(shared_root);
    let Ok(bytes) = std::fs::read(path) else {
        return GearFitIndexFile::default();
    };
    let Ok(decoded) = serde_json::from_slice::<GearFitIndexFile>(&bytes) else {
        return GearFitIndexFile::default();
    };
    if decoded.version == GEAR_FIT_INDEX_VERSION {
        decoded
    } else {
        GearFitIndexFile::default()
    }
}

pub fn save_gear_fit_index(shared_root: &Path, index: &GearFitIndexFile) -> Result<(), String> {
    let state_dir = shared_root.join("state");
    std::fs::create_dir_all(&state_dir).map_err(|e| e.to_string())?;
    let target = state_dir.join(GEAR_FIT_INDEX_FILENAME);
    let tmp = state_dir.join(format!("{GEAR_FIT_INDEX_FILENAME}.tmp"));
    let json = serde_json::to_vec(index).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, &json).map_err(|e| e.to_string())?;
    if let Err(_e) = std::fs::rename(&tmp, &target) {
        if target.exists() {
            let _ = std::fs::remove_file(&target);
        }
        std::fs::rename(&tmp, &target).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn record_track_in_index(
    shared_root: &Path,
    garmin_id: i64,
    track: &FitTrackAnalysis,
) -> GearFitIndexEntry {
    let entry = GearFitIndexEntry::extract(track);
    let mut index = load_gear_fit_index(shared_root);
    if index.entries.get(&garmin_id) != Some(&entry) {
        index.entries.insert(garmin_id, entry.clone());
        let _ = save_gear_fit_index(shared_root, &index);
    }
    entry
}

/// Indexes any cached `fit_tracks` in SQLite that are missing from `gear_fit_index.json`
/// or have an older `parser_version`. Never triggers network downloads.
pub fn backfill_index_from_db_fit_tracks(shared_root: &Path, db: &Database) -> GearFitIndexFile {
    let mut index = load_gear_fit_index(shared_root);
    let Ok(tracks) = db.list_all_fit_tracks() else {
        return index;
    };
    let mut dirty = false;
    for (garmin_id, track) in tracks {
        let should_update = match index.entries.get(&garmin_id) {
            Some(existing) => existing.parser_version < track.parser_version,
            None => true,
        };
        if should_update {
            let entry = GearFitIndexEntry::extract(&track);
            if index.entries.get(&garmin_id) != Some(&entry) {
                index.entries.insert(garmin_id, entry);
                dirty = true;
            }
        }
    }
    if dirty {
        let _ = save_gear_fit_index(shared_root, &index);
    }
    index
}

// MARK: - Unknown .FIT / Activity UUID Discovery

pub fn discover_unknown_gear_uuids(store: &SharedStore, db: &Database) -> Result<bool, String> {
    let index = load_gear_fit_index(store.root());
    let activities = db.list_activities(20_000).map_err(|e| e.to_string())?;
    discover_unknown_gear_uuids_from_inputs(store, &activities, &index)
}

pub fn discover_unknown_gear_uuids_from_inputs(
    store: &SharedStore,
    activities: &[ActivityRecord],
    index: &GearFitIndexFile,
) -> Result<bool, String> {
    let now_iso = Utc::now().to_rfc3339();
    let mut inventory: GearInventoryFile = store
        .read_json("gear_inventory.json")
        .map_err(|e| e.to_string())?
        .unwrap_or(GearInventoryFile {
            version: 1,
            revision: 0,
            updated_at: now_iso.clone(),
            updated_by: "splits-win".to_string(),
            items: HashMap::new(),
            pending: Vec::new(),
        });

    let mut known_norm_uuids: HashSet<String> = inventory
        .items
        .keys()
        .map(|k| normalize_gear_uuid(k))
        .filter(|s| !s.is_empty())
        .collect();
    let mut known_candidates: HashSet<String> = HashSet::new();
    for item in inventory.items.values() {
        for cand in item.match_candidates() {
            let lower = cand.trim().to_ascii_lowercase();
            if !lower.is_empty() {
                known_candidates.insert(lower);
            }
        }
    }
    let mut pending_norm_uuids: HashSet<String> = inventory
        .pending
        .iter()
        .map(|p| normalize_gear_uuid(&p.uuid))
        .filter(|s| !s.is_empty())
        .collect();

    let mut qualifying_runs: Vec<&ActivityRecord> = activities
        .iter()
        .filter(|a| classify_sport_family(&a.type_key) == SportFamily::Running && a.is_hyrox != Some(true))
        .collect();
    qualifying_runs.sort_by(|a, b| a.start_iso.cmp(&b.start_iso));

    let mut did_change = false;
    for run in qualifying_runs {
        let mut candidate_uuids: Vec<String> = Vec::new();
        if let Some(entry) = index.entries.get(&run.garmin_id) {
            for raw in &entry.gear_uuids {
                let formatted = format_gear_uuid(raw);
                let norm = normalize_gear_uuid(&formatted);
                if !norm.is_empty()
                    && !candidate_uuids
                        .iter()
                        .any(|u| normalize_gear_uuid(u) == norm)
                {
                    candidate_uuids.push(formatted);
                }
            }
        }
        if let Some(raw) = run.gear_uuid.as_deref() {
            let formatted = format_gear_uuid(raw);
            let norm = normalize_gear_uuid(&formatted);
            if !norm.is_empty()
                && !candidate_uuids
                    .iter()
                    .any(|u| normalize_gear_uuid(u) == norm)
            {
                candidate_uuids.push(formatted);
            }
        }

        let raw_name = run
            .shoe_name
            .as_deref()
            .or_else(|| run.post_run_context.as_ref().map(|p| p.shoe_model.as_str()))
            .map(str::trim)
            .unwrap_or("");
        let lower_name = raw_name.to_ascii_lowercase();

        if candidate_uuids
            .iter()
            .any(|u| known_norm_uuids.contains(&normalize_gear_uuid(u)))
        {
            continue;
        }
        if !lower_name.is_empty() && known_candidates.contains(&lower_name) {
            continue;
        }

        let Some(first_uuid) = candidate_uuids.first().cloned() else {
            continue;
        };
        let norm = normalize_gear_uuid(&first_uuid);
        if norm.is_empty() || known_norm_uuids.contains(&norm) {
            continue;
        }

        if !raw_name.is_empty() {
            let item = GearItem {
                garmin: Some(GearGarminMeta {
                    name: Some(raw_name.to_string()),
                    brand: None,
                    model: None,
                    gear_type: Some("SHOES".to_string()),
                    status: Some("ACTIVE".to_string()),
                    distance_used_m: None,
                    activities_linked: None,
                    max_usage_distance_m: None,
                    first_use: None,
                    retrieved_at: None,
                }),
                alias: Some(raw_name.to_string()),
                notes: None,
                eligibility: Some(GearEligibility::Detailed {
                    status: "eligible".to_string(),
                    decided_on: None,
                    decided_with: Some("auto-discovered".to_string()),
                    reason: None,
                }),
                pending_naming: None,
                retirement_threshold_km: Some(600.0),
                initial_km: Some(0.0),
                gate_reason: None,
            };
            inventory.items.insert(first_uuid.clone(), item);
            known_norm_uuids.insert(norm);
            known_candidates.insert(lower_name);
            did_change = true;
        } else {
            let short_id: String = first_uuid.chars().take(8).collect();
            let placeholder = format!("Unlabeled Garmin Shoe ({short_id})");
            let item = GearItem {
                garmin: Some(GearGarminMeta {
                    name: Some(placeholder.clone()),
                    brand: None,
                    model: None,
                    gear_type: Some("SHOES".to_string()),
                    status: Some("ACTIVE".to_string()),
                    distance_used_m: None,
                    activities_linked: None,
                    max_usage_distance_m: None,
                    first_use: None,
                    retrieved_at: None,
                }),
                alias: Some(placeholder),
                notes: None,
                eligibility: Some(GearEligibility::Detailed {
                    status: "gated".to_string(),
                    decided_on: None,
                    decided_with: Some("fit-gear-discovery".to_string()),
                    reason: None,
                }),
                pending_naming: Some(true),
                retirement_threshold_km: Some(600.0),
                initial_km: Some(0.0),
                gate_reason: None,
            };
            inventory.items.insert(first_uuid.clone(), item);
            known_norm_uuids.insert(norm.clone());
            if !pending_norm_uuids.contains(&norm) {
                let first_date: String = run.start_iso.chars().take(10).collect();
                inventory.pending.push(GearPendingItem {
                    uuid: first_uuid,
                    first_seen_activity_id: run.garmin_id,
                    first_seen_date: first_date,
                    asked: false,
                });
                pending_norm_uuids.insert(norm);
            }
            did_change = true;
        }
    }

    if did_change {
        inventory.revision += 1;
        inventory.updated_at = now_iso;
        inventory.updated_by = "splits-win".to_string();
        store
            .write_json_atomic("gear_inventory.json", &inventory)
            .map_err(|e| e.to_string())?;
    }

    Ok(did_change)
}

pub fn normalize_gear_status_str(raw: Option<&str>, fallback: &str) -> String {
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

/// Applies 1-tap naming resolution to a discovered `.FIT` gear UUID in `gear_inventory.json`.
pub fn apply_name_pending_gear_item(
    inventory: &mut GearInventoryFile,
    uuid: &str,
    name: &str,
    status: &str,
    initial_km: Option<f64>,
    retirement_threshold_km: Option<f64>,
    gate_reason: Option<&str>,
) -> Result<(), String> {
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() {
        return Err("Shoe name cannot be empty.".to_string());
    }

    let formatted_uuid = format_gear_uuid(uuid);
    let norm_uuid = normalize_gear_uuid(&formatted_uuid);
    if norm_uuid.is_empty() {
        return Err("Invalid gear UUID.".to_string());
    }

    let key = inventory
        .items
        .keys()
        .find(|k| normalize_gear_uuid(k) == norm_uuid)
        .cloned()
        .unwrap_or_else(|| formatted_uuid.clone());

    let canonical_status = normalize_gear_status_str(Some(status), "eligible");
    let cleaned_reason = gate_reason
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
        .retain(|p| normalize_gear_uuid(&p.uuid) != norm_uuid);

    Ok(())
}

// MARK: - Date Parsing & Forensics Engine

pub fn parse_iso8601_utc(raw: Option<&str>) -> Option<DateTime<Utc>> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f%z", "%Y-%m-%dT%H:%M:%S%z"] {
        if let Ok(dt) = DateTime::parse_from_str(trimmed, fmt) {
            return Some(dt.with_timezone(&Utc));
        }
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc));
        }
    }
    if trimmed.len() >= 10 {
        if let Ok(nd) = NaiveDate::parse_from_str(&trimmed[..10], "%Y-%m-%d") {
            if let Some(ndt) = nd.and_hms_opt(0, 0, 0) {
                return Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc));
            }
        }
    }
    None
}

pub fn slug_from_text(text: &str) -> String {
    let mut out = String::new();
    let mut last_was_dash = false;
    for ch in text.to_lowercase().chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            last_was_dash = false;
        } else if !last_was_dash {
            out.push('-');
            last_was_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "shoe".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn compute_gear_forensics(
    inventory: Option<&GearInventoryFile>,
    activities: &[ActivityRecord],
    fit_index: &GearFitIndexFile,
    gear_sync_unavailable_reason: Option<String>,
    now: DateTime<Utc>,
) -> GearForensicsSnapshot {
    let mut effective_items: HashMap<String, GearItem> = inventory
        .map(|inv| inv.items.clone())
        .unwrap_or_default();
    let mut item_id_by_norm_uuid: HashMap<String, String> = HashMap::new();
    let mut candidate_pairs: Vec<(String, String)> = Vec::new();

    fn register_item(
        key: &str,
        item: &GearItem,
        item_id_by_norm_uuid: &mut HashMap<String, String>,
        candidate_pairs: &mut Vec<(String, String)>,
    ) {
        let norm_key = normalize_gear_uuid(key);
        if !norm_key.is_empty() {
            item_id_by_norm_uuid.insert(norm_key, key.to_string());
        } else {
            let lower_key = key.trim().to_ascii_lowercase();
            if !lower_key.is_empty() {
                item_id_by_norm_uuid.insert(lower_key, key.to_string());
            }
        }
        for cand in item.match_candidates() {
            let lower = cand.trim().to_ascii_lowercase();
            if !lower.is_empty() {
                candidate_pairs.push((key.to_string(), lower));
            }
        }
    }

    let mut initial_keys: Vec<String> = effective_items.keys().cloned().collect();
    initial_keys.sort();
    for key in &initial_keys {
        if let Some(item) = effective_items.get(key) {
            register_item(key, item, &mut item_id_by_norm_uuid, &mut candidate_pairs);
        }
    }

    if let Some(inv) = inventory {
        for pending in &inv.pending {
            let formatted = format_gear_uuid(&pending.uuid);
            let norm = normalize_gear_uuid(&formatted);
            if norm.is_empty() || item_id_by_norm_uuid.contains_key(&norm) {
                continue;
            }
            let short_id: String = formatted.chars().take(8).collect();
            let placeholder = format!("Unlabeled Garmin Shoe ({short_id})");
            let pending_item = GearItem {
                garmin: Some(GearGarminMeta {
                    name: Some(placeholder.clone()),
                    brand: None,
                    model: None,
                    gear_type: Some("SHOES".to_string()),
                    status: Some("ACTIVE".to_string()),
                    distance_used_m: None,
                    activities_linked: None,
                    max_usage_distance_m: None,
                    first_use: None,
                    retrieved_at: None,
                }),
                alias: Some(placeholder),
                notes: None,
                eligibility: Some(GearEligibility::Detailed {
                    status: "gated".to_string(),
                    decided_on: None,
                    decided_with: None,
                    reason: None,
                }),
                pending_naming: Some(true),
                retirement_threshold_km: Some(600.0),
                initial_km: Some(0.0),
                gate_reason: None,
            };
            register_item(
                &formatted,
                &pending_item,
                &mut item_id_by_norm_uuid,
                &mut candidate_pairs,
            );
            effective_items.insert(formatted, pending_item);
        }
    }

    let pending_norm_uuids: HashSet<String> = inventory
        .map(|inv| {
            inv.pending
                .iter()
                .map(|p| normalize_gear_uuid(&p.uuid))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    // Qualifying non-HYROX running activities sorted chronologically
    let mut qualifying_runs: Vec<(&ActivityRecord, DateTime<Utc>)> = activities
        .iter()
        .filter(|a| classify_sport_family(&a.type_key) == SportFamily::Running && a.is_hyrox != Some(true))
        .filter_map(|a| {
            let start = parse_iso8601_utc(Some(&a.start_iso))?;
            if start <= now {
                Some((a, start))
            } else {
                None
            }
        })
        .collect();
    qualifying_runs.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.garmin_id.cmp(&b.0.garmin_id)));

    let mut runs_by_shoe_id: HashMap<String, Vec<(&ActivityRecord, DateTime<Utc>)>> = HashMap::new();
    for (run, start_dt) in qualifying_runs {
        let cached_bio = fit_index.entries.get(&run.garmin_id);
        let mut candidate_uuids: Vec<String> = Vec::new();
        if let Some(bio) = cached_bio {
            for raw in &bio.gear_uuids {
                let formatted = format_gear_uuid(raw);
                let norm = normalize_gear_uuid(&formatted);
                if !norm.is_empty()
                    && !candidate_uuids
                        .iter()
                        .any(|u| normalize_gear_uuid(u) == norm)
                {
                    candidate_uuids.push(formatted);
                }
            }
        }
        if let Some(raw) = run.gear_uuid.as_deref() {
            let formatted = format_gear_uuid(raw);
            let norm = normalize_gear_uuid(&formatted);
            if !norm.is_empty()
                && !candidate_uuids
                    .iter()
                    .any(|u| normalize_gear_uuid(u) == norm)
            {
                candidate_uuids.push(formatted);
            }
        }

        let raw_name = run
            .shoe_name
            .as_deref()
            .or_else(|| run.post_run_context.as_ref().map(|p| p.shoe_model.as_str()))
            .map(str::trim)
            .unwrap_or("");
        let lower_name = raw_name.to_ascii_lowercase();

        let mut matched_shoe_id: Option<String> = None;
        for formatted_uuid in &candidate_uuids {
            let norm = normalize_gear_uuid(formatted_uuid);
            if let Some(direct) = item_id_by_norm_uuid.get(&norm) {
                matched_shoe_id = Some(direct.clone());
                break;
            }
        }
        if matched_shoe_id.is_none() && !lower_name.is_empty() {
            matched_shoe_id = candidate_pairs
                .iter()
                .find(|(_, cand)| *cand == lower_name)
                .map(|(id, _)| id.clone());
        }

        if matched_shoe_id.is_none() {
            if let Some(first_uuid) = candidate_uuids.first() {
                let has_explicit_name = !raw_name.is_empty();
                let short_id: String = first_uuid.chars().take(8).collect();
                let display_name = if has_explicit_name {
                    raw_name.to_string()
                } else {
                    format!("Unlabeled Garmin Shoe ({short_id})")
                };
                let synth = GearItem {
                    garmin: Some(GearGarminMeta {
                        name: Some(display_name.clone()),
                        brand: None,
                        model: None,
                        gear_type: Some("SHOES".to_string()),
                        status: Some("ACTIVE".to_string()),
                        distance_used_m: None,
                        activities_linked: None,
                        max_usage_distance_m: None,
                        first_use: None,
                        retrieved_at: None,
                    }),
                    alias: Some(display_name),
                    notes: None,
                    eligibility: Some(GearEligibility::Detailed {
                        status: if has_explicit_name {
                            "eligible".to_string()
                        } else {
                            "gated".to_string()
                        },
                        decided_on: None,
                        decided_with: None,
                        reason: None,
                    }),
                    pending_naming: if has_explicit_name { None } else { Some(true) },
                    retirement_threshold_km: Some(600.0),
                    initial_km: Some(0.0),
                    gate_reason: None,
                };
                register_item(
                    first_uuid,
                    &synth,
                    &mut item_id_by_norm_uuid,
                    &mut candidate_pairs,
                );
                effective_items.insert(first_uuid.clone(), synth);
                matched_shoe_id = Some(first_uuid.clone());
            } else if !raw_name.is_empty() {
                let synth_key = format!("auto-{}", slug_from_text(raw_name));
                let synth = GearItem {
                    garmin: None,
                    alias: Some(raw_name.to_string()),
                    notes: None,
                    eligibility: Some(GearEligibility::Detailed {
                        status: "eligible".to_string(),
                        decided_on: None,
                        decided_with: None,
                        reason: None,
                    }),
                    pending_naming: None,
                    retirement_threshold_km: Some(600.0),
                    initial_km: Some(0.0),
                    gate_reason: None,
                };
                register_item(
                    &synth_key,
                    &synth,
                    &mut item_id_by_norm_uuid,
                    &mut candidate_pairs,
                );
                effective_items.insert(synth_key.clone(), synth);
                matched_shoe_id = Some(synth_key);
            }
        }

        if let Some(shoe_id) = matched_shoe_id {
            runs_by_shoe_id
                .entry(shoe_id)
                .or_default()
                .push((run, start_dt));
        }
    }

    let mut sorted_keys: Vec<String> = effective_items.keys().cloned().collect();
    sorted_keys.sort();

    let mut cards = Vec::with_capacity(sorted_keys.len());
    for key in sorted_keys {
        let Some(item) = effective_items.get(&key) else {
            continue;
        };
        let name = item.display_name();
        let status = item.canonical_status().to_string();
        let norm_key = normalize_gear_uuid(&key);
        let is_pending_naming =
            item.is_pending_naming() || (!norm_key.is_empty() && pending_norm_uuids.contains(&norm_key));
        let initial_km = round2(item.resolved_initial_km());
        let threshold_km = round1(item.resolved_retirement_threshold_km());
        let matched_runs = runs_by_shoe_id.get(&key).map(Vec::as_slice).unwrap_or(&[]);

        let all_matched_km = round2(
            matched_runs
                .iter()
                .map(|(r, _)| r.distance_km().max(0.0))
                .sum(),
        );
        let all_matched_count = matched_runs.len() as i32;
        let garmin_baseline_km = round2(
            item.garmin
                .as_ref()
                .and_then(|g| g.distance_used_m)
                .unwrap_or(0.0)
                .max(0.0)
                / 1000.0,
        );
        let retrieved_at = parse_iso8601_utc(
            item.garmin.as_ref().and_then(|g| g.retrieved_at.as_deref()),
        );
        let post_baseline_runs: Vec<&(&ActivityRecord, DateTime<Utc>)> = match retrieved_at {
            Some(cutoff) => matched_runs.iter().filter(|(_, dt)| *dt > cutoff).collect(),
            None => Vec::new(),
        };
        let post_baseline_matched_km = round2(
            post_baseline_runs
                .iter()
                .map(|(r, _)| r.distance_km().max(0.0))
                .sum(),
        );
        let post_baseline_matched_count = post_baseline_runs.len() as i32;

        let logged_km = round2(all_matched_km.max(garmin_baseline_km + post_baseline_matched_km));
        let garmin_linked = item
            .garmin
            .as_ref()
            .and_then(|g| g.activities_linked)
            .unwrap_or(0)
            .max(0);
        let run_count = all_matched_count.max(garmin_linked + post_baseline_matched_count);
        let includes_garmin_baseline =
            garmin_baseline_km > 0.0 && (garmin_baseline_km + post_baseline_matched_km) > all_matched_km + 0.01;

        let total_km = round2(initial_km + logged_km);
        let wear_pct = if threshold_km > 0.0 {
            round1((total_km / threshold_km) * 100.0)
        } else {
            0.0
        };
        let mileage_band = MileageBand::classify(wear_pct);
        let last_used_date = matched_runs.last().map(|(_, dt)| dt.to_rfc3339());
        let most_recent_run_title = matched_runs.last().map(|(r, _)| {
            if r.name.trim().is_empty() {
                r.type_key.clone()
            } else {
                r.name.clone()
            }
        });

        let mut cumulative_km = initial_km;
        let mut series = Vec::new();
        for (run, dt) in matched_runs {
            cumulative_km += run.distance_km().max(0.0);
            if let Some(bio) = fit_index.entries.get(&run.garmin_id) {
                if bio.gct_ms.is_some()
                    || bio.left_stance_balance_pct.is_some()
                    || bio.left_stance_over_52_8_pct.is_some()
                    || bio.vertical_oscillation_mm.is_some()
                {
                    series.push(ShoeWearPoint {
                        activity_id: run.garmin_id,
                        date: dt.to_rfc3339(),
                        date_string: dt.format("%Y-%m-%d").to_string(),
                        cumulative_km: round2(cumulative_km),
                        gct_ms: bio.gct_ms.map(round1),
                        left_stance_balance_pct: bio.left_stance_balance_pct.map(round2),
                        left_stance_over_52_8_pct: bio.left_stance_over_52_8_pct.map(round1),
                        vertical_oscillation_mm: bio.vertical_oscillation_mm.map(round1),
                    });
                }
            }
        }

        let biomechanics = evaluate_biomechanics(series);
        cards.push(GearShoeForensicsCard {
            id: key.clone(),
            uuid: key,
            name,
            status,
            is_pending_naming,
            initial_km,
            logged_km,
            total_km,
            retirement_threshold_km: threshold_km,
            wear_pct,
            mileage_band,
            last_used_date,
            most_recent_run_title,
            run_count,
            matched_run_count: matched_runs.len(),
            includes_garmin_baseline,
            gate_reason: item.resolved_gate_reason(),
            biomechanics,
        });
    }

    cards.sort_by(|a, b| {
        status_sort_rank(&a.status)
            .cmp(&status_sort_rank(&b.status))
            .then_with(|| {
                b.total_km
                    .partial_cmp(&a.total_km)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let active_shoes: Vec<&GearShoeForensicsCard> = cards
        .iter()
        .filter(|s| s.status != "retired" && !s.is_pending_naming)
        .collect();
    let eligible_count = active_shoes.iter().filter(|s| s.status == "eligible").count();
    let gated_count = active_shoes.iter().filter(|s| s.status == "gated").count();
    let retired_count = cards
        .iter()
        .filter(|s| s.status == "retired" && !s.is_pending_naming)
        .count();
    let total_logged_km = round2(cards.iter().map(|s| s.logged_km).sum());
    let active_alert_count = active_shoes
        .iter()
        .filter(|s| {
            s.biomechanics.wear_alert != WearAlert::Nominal
                || matches!(s.mileage_band, MileageBand::RetireSoon | MileageBand::Overdue)
        })
        .count();

    GearForensicsSnapshot {
        generated_at: now.to_rfc3339(),
        shoes: cards,
        eligible_count,
        gated_count,
        retired_count,
        total_logged_km,
        active_alert_count,
        indexed_fit_count: fit_index.entries.len(),
        gear_sync_unavailable_reason,
    }
}

pub fn evaluate_biomechanics(series: Vec<ShoeWearPoint>) -> ShoeBiomechanicsForensics {
    if series.len() < MINIMUM_BIOMECHANICAL_SESSIONS {
        return ShoeBiomechanicsForensics {
            forensics_status: ForensicsStatus::BuildingBaseline,
            wear_alert: WearAlert::Nominal,
            alert_reasons: Vec::new(),
            session_count: series.len(),
            early_baseline: None,
            recent_window: None,
            series,
        };
    }

    let early_count = ((series.len() as f64) * 0.30).floor().max(2.0) as usize;
    let early_slice = &series[..early_count.min(series.len())];
    let recent_start = series.len().saturating_sub(3);
    let recent_slice = &series[recent_start..];

    let early_summary = summarize_window(early_slice);
    let recent_summary = summarize_window(recent_slice);

    let mut degrading_reasons = Vec::new();
    let mut watch_reasons = Vec::new();

    if let (Some(e_gct), Some(r_gct)) = (early_summary.gct_ms, recent_summary.gct_ms) {
        let delta = round1(r_gct - e_gct);
        if delta >= DEGRADING_GCT_DELTA_MS {
            degrading_reasons.push(format!("GCT drifted +{delta:.1} ms ({e_gct:.1} → {r_gct:.1} ms)"));
        } else if delta >= WATCH_GCT_DELTA_MS {
            watch_reasons.push(format!("GCT trending up +{delta:.1} ms ({e_gct:.1} → {r_gct:.1} ms)"));
        }
    }

    if let (Some(e_vo), Some(r_vo)) = (
        early_summary.vertical_oscillation_mm,
        recent_summary.vertical_oscillation_mm,
    ) {
        let delta_mm = round1(r_vo - e_vo);
        let delta_pct = if e_vo > 0.0 {
            round1(((r_vo - e_vo) / e_vo) * 100.0)
        } else {
            0.0
        };
        if delta_mm >= DEGRADING_VO_DELTA_MM || delta_pct >= DEGRADING_VO_DELTA_PCT {
            degrading_reasons.push(format!("Vert Osc drifted +{delta_mm:.1} mm (+{delta_pct:.1}%)"));
        } else if delta_mm >= WATCH_VO_DELTA_MM || delta_pct >= WATCH_VO_DELTA_PCT {
            watch_reasons.push(format!("Vert Osc trending up +{delta_mm:.1} mm (+{delta_pct:.1}%)"));
        }
    }

    let mut stance_degrading = false;
    if let (Some(e_over), Some(r_over)) = (
        early_summary.left_stance_over_52_8_pct,
        recent_summary.left_stance_over_52_8_pct,
    ) {
        let delta_pp = round1(r_over - e_over);
        if delta_pp >= DEGRADING_STANCE_OVER_52_8_DELTA_PP {
            stance_degrading = true;
            degrading_reasons.push(format!(
                "Left Stance > 52.8% rose +{delta_pp:.1} pp ({e_over:.1}% → {r_over:.1}%)"
            ));
        } else if delta_pp >= WATCH_STANCE_OVER_52_8_DELTA_PP {
            watch_reasons.push(format!(
                "Left Stance > 52.8% rose +{delta_pp:.1} pp ({e_over:.1}% → {r_over:.1}%)"
            ));
        }
    }
    if !stance_degrading {
        if let (Some(e_mean), Some(r_mean)) = (
            early_summary.left_stance_balance_pct,
            recent_summary.left_stance_balance_pct,
        ) {
            if e_mean <= LEFT_STANCE_IMBALANCE_THRESHOLD_PCT
                && r_mean > LEFT_STANCE_IMBALANCE_THRESHOLD_PCT
            {
                degrading_reasons.push(format!(
                    "Mean Left Stance crossed 52.8% ({e_mean:.2}% → {r_mean:.2}%)"
                ));
            }
        }
    }

    let (wear_alert, alert_reasons) = if !degrading_reasons.is_empty() {
        degrading_reasons.extend(watch_reasons);
        (WearAlert::Degrading, degrading_reasons)
    } else if !watch_reasons.is_empty() {
        (WearAlert::Watch, watch_reasons)
    } else {
        (WearAlert::Nominal, Vec::new())
    };

    ShoeBiomechanicsForensics {
        forensics_status: ForensicsStatus::Ready,
        wear_alert,
        alert_reasons,
        session_count: series.len(),
        early_baseline: Some(early_summary),
        recent_window: Some(recent_summary),
        series,
    }
}

fn summarize_window(points: &[ShoeWearPoint]) -> BiomechanicsWindowSummary {
    let gcts: Vec<f64> = points.iter().filter_map(|p| p.gct_ms).collect();
    let stances: Vec<f64> = points.iter().filter_map(|p| p.left_stance_balance_pct).collect();
    let overs: Vec<f64> = points.iter().filter_map(|p| p.left_stance_over_52_8_pct).collect();
    let vos: Vec<f64> = points.iter().filter_map(|p| p.vertical_oscillation_mm).collect();
    BiomechanicsWindowSummary {
        session_count: points.len(),
        gct_ms: mean(&gcts).map(round1),
        left_stance_balance_pct: mean(&stances).map(round2),
        left_stance_over_52_8_pct: mean(&overs).map(round1),
        vertical_oscillation_mm: mean(&vos).map(round1),
    }
}

fn status_sort_rank(status: &str) -> u8 {
    match status {
        "eligible" => 0,
        "gated" => 1,
        _ => 2,
    }
}

fn mean(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        None
    } else {
        Some(values.iter().sum::<f64>() / values.len() as f64)
    }
}

fn round1(v: f64) -> f64 {
    let r = (v * 10.0).round() / 10.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn round2(v: f64) -> f64 {
    let r = (v * 100.0).round() / 100.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

// MARK: - Cache-Safe Coach Formatting

pub fn compact_coach_summary(snapshot: &GearForensicsSnapshot) -> Option<String> {
    let active: Vec<&GearShoeForensicsCard> = snapshot
        .shoes
        .iter()
        .filter(|s| s.status != "retired" && !s.is_pending_naming)
        .collect();
    let pending: Vec<&GearShoeForensicsCard> = snapshot
        .shoes
        .iter()
        .filter(|s| s.is_pending_naming)
        .collect();

    if active.is_empty() && pending.is_empty() {
        return None;
    }

    let mut lines = Vec::new();
    for shoe in active {
        let status_label = match shoe.status.as_str() {
            "eligible" => "Eligible",
            "gated" => "Gated",
            _ => "Retired",
        };
        let mut line = format!(
            "- {} [{status_label}]: {:.1} / {:.0} km ({:.0}%, {})",
            shoe.name,
            shoe.total_km,
            shoe.retirement_threshold_km,
            shoe.wear_pct,
            shoe.mileage_band.as_str()
        );
        if shoe.biomechanics.wear_alert != WearAlert::Nominal {
            let reason_suffix = shoe
                .biomechanics
                .alert_reasons
                .first()
                .map(|r| format!(" — {r}"))
                .unwrap_or_default();
            line.push_str(&format!(
                " | WEAR ALERT: {}{reason_suffix}",
                shoe.biomechanics.wear_alert.as_str().to_uppercase()
            ));
        } else if matches!(shoe.mileage_band, MileageBand::RetireSoon | MileageBand::Overdue) {
            line.push_str(&format!(
                " | MILEAGE ALERT: {}",
                shoe.mileage_band.as_str().to_uppercase()
            ));
        }
        if let Some(ref reason) = shoe.gate_reason {
            if !reason.trim().is_empty() {
                line.push_str(&format!(" (Note: {})", reason.trim()));
            }
        }
        lines.push(line);
    }

    if !pending.is_empty() {
        let short_ids: Vec<String> = pending
            .iter()
            .take(5)
            .map(|s| s.uuid.chars().take(8).collect())
            .collect();
        lines.push(format!(
            "- Pending unnamed gear: {} new Garmin gear UUID(s) ({}) — ask athlete to name in Gear tab.",
            pending.len(),
            short_ids.join(", ")
        ));
    }

    Some(lines.join("\n"))
}

pub fn tool_payload_json(snapshot: &GearForensicsSnapshot, include_retired: bool) -> Value {
    let selected: Vec<&GearShoeForensicsCard> = if include_retired {
        snapshot.shoes.iter().collect()
    } else {
        snapshot
            .shoes
            .iter()
            .filter(|s| s.status != "retired" && !s.is_pending_naming)
            .collect()
    };

    let shoe_rows: Vec<Value> = selected
        .into_iter()
        .map(|shoe| {
            let mut bio = json!({
                "forensics_status": shoe.biomechanics.forensics_status,
                "wear_alert": shoe.biomechanics.wear_alert,
                "session_count": shoe.biomechanics.session_count,
                "alert_reasons": shoe.biomechanics.alert_reasons,
            });
            if let Some(ref early) = shoe.biomechanics.early_baseline {
                bio["early_baseline"] = serde_json::to_value(early).unwrap_or(Value::Null);
            }
            if let Some(ref recent) = shoe.biomechanics.recent_window {
                bio["recent_window"] = serde_json::to_value(recent).unwrap_or(Value::Null);
            }

            let mut row = json!({
                "id": shoe.id,
                "uuid": shoe.uuid,
                "name": shoe.name,
                "status": shoe.status,
                "is_pending_naming": shoe.is_pending_naming,
                "initial_km": shoe.initial_km,
                "logged_km": shoe.logged_km,
                "total_km": shoe.total_km,
                "retirement_threshold_km": shoe.retirement_threshold_km,
                "wear_pct": shoe.wear_pct,
                "mileage_band": shoe.mileage_band,
                "run_count": shoe.run_count,
                "matched_run_count": shoe.matched_run_count,
                "includes_garmin_baseline": shoe.includes_garmin_baseline,
                "biomechanics": bio,
            });
            if let Some(ref last_used) = shoe.last_used_date {
                row["last_used_date"] = json!(last_used);
            }
            if let Some(ref reason) = shoe.gate_reason {
                if !reason.trim().is_empty() {
                    row["gate_reason"] = json!(reason);
                }
            }
            row
        })
        .collect();

    json!({
        "generated_at": snapshot.generated_at,
        "include_retired": include_retired,
        "indexed_fit_count": snapshot.indexed_fit_count,
        "gear_sync_unavailable_reason": snapshot.gear_sync_unavailable_reason,
        "active_summary": {
            "eligible_count": snapshot.eligible_count,
            "gated_count": snapshot.gated_count,
            "retired_count": snapshot.retired_count,
            "total_logged_km": snapshot.total_logged_km,
            "active_alert_count": snapshot.active_alert_count,
        },
        "shoes": shoe_rows,
    })
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::forensic_extractor::{ForensicTelemetryReport, MetricDistribution};
    use crate::models::{FitGuardrailAudit, GearInventoryFile};
    use crate::readiness::{ReadinessEngine, ReadinessInput};

    fn make_run(id: i64, start_iso: &str, dist_km: f64, gear_uuid: Option<&str>) -> ActivityRecord {
        ActivityRecord {
            garmin_id: id,
            name: format!("Run {id}"),
            type_key: "running".to_string(),
            start_iso: start_iso.to_string(),
            distance_m: dist_km * 1000.0,
            duration_sec: 3000.0,
            moving_duration_sec: 3000.0,
            elevation_gain_m: 10.0,
            average_hr: Some(140.0),
            max_hr: Some(165.0),
            cadence_spm: Some(176.0),
            training_load: Some(75.0),
            average_power_w: None,
            shoe_name: None,
            gear_uuid: gear_uuid.map(str::to_string),
            is_hyrox: None,
            post_run_context: None,
            fit_temp_source: None,
            garmin_notes: None,
            is_pr: None,
            start_latitude: None,
            start_longitude: None,
        }
    }

    fn make_track_with_bio(
        id: i64,
        gear_uuid: &str,
        gct: f64,
        stance: f64,
        over_528: f64,
        vo: f64,
    ) -> FitTrackAnalysis {
        let metric = |v: f64| MetricDistribution {
            mean: v,
            min: v,
            max: v,
            first_half_mean: Some(v),
            second_half_mean: Some(v),
            drift: Some(0.0),
        };
        FitTrackAnalysis {
            garmin_id: id,
            chart_points: Vec::new(),
            full_points: Vec::new(),
            splits: Vec::new(),
            laps: Vec::new(),
            compromised_run_audit: None,
            hyrox_dissection: None,
            forensic_telemetry: Some(ForensicTelemetryReport {
                sample_count: 100,
                hr: None,
                pace_sec_per_km: None,
                power_w: None,
                cadence_spm: None,
                gct_ms: Some(metric(gct)),
                vertical_oscillation_mm: Some(metric(vo)),
                stride_length_mm: None,
                stance_balance_l_pct: Some(metric(stance)),
                left_stance_over_52_8_pct: Some(over_528),
                respiration_brpm: None,
                impact_load_total: None,
                pw_hr_decoupling_pct: None,
                pa_hr_decoupling_pct: None,
                walk_seconds: 0.0,
                run_seconds: 100.0,
                walk_segments: 0,
                run_segments: 1,
                vt1_breach_seconds: 0.0,
                vt2_breach_seconds: 0.0,
                z5_breach_seconds: 0.0,
                directional_vectors: None,
                velocity_bands: Vec::new(),
                laps: Vec::new(),
                micro_events: Vec::new(),
                temp_source: "watch_internal".to_string(),
                garmin_notes: None,
                hr_zones: None,
                sport_summary: None,
            }),
            temp_source: "watch_internal".to_string(),
            decoupling_pct: None,
            audit: FitGuardrailAudit {
                pace_floor_sec_per_km: None,
                easy_hr_ceiling_bpm: None,
                pace_floor_violations: 0,
                hr_ceiling_violations: 0,
                compliant: true,
                is_trail_or_hilly: false,
                vert_m_per_km: None,
                pace_floor_exempt_reason: None,
            },
            fit_sport: Some("running".to_string()),
            fit_sub_sport: None,
            swim_summary: None,
            swim_lengths: Vec::new(),
            session_calories: None,
            aerobic_te: None,
            anaerobic_te: None,
            gear_uuid: Some(gear_uuid.to_string()),
            gear_uuids: vec![gear_uuid.to_string()],
            parser_version: 4,
        }
    }

    #[test]
    fn post_baseline_delta_mileage_prevents_double_counting_and_handles_legacy_shoe() {
        let now = parse_iso8601_utc(Some("2026-12-04T12:00:00Z")).unwrap();
        let shoe_a_uuid = "11111111-2222-3333-4444-555555555555";
        let shoe_b_uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

        let mut items = HashMap::new();
        items.insert(
            shoe_a_uuid.to_string(),
            GearItem {
                garmin: Some(GearGarminMeta {
                    name: Some("Superblast 3".to_string()),
                    brand: Some("ASICS".to_string()),
                    model: Some("Superblast 3".to_string()),
                    gear_type: Some("Shoes".to_string()),
                    status: Some("ACTIVE".to_string()),
                    distance_used_m: Some(250_000.0),
                    activities_linked: Some(25),
                    max_usage_distance_m: Some(600_000.0),
                    first_use: None,
                    retrieved_at: Some("2026-11-15T12:00:00.123456Z".to_string()),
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
            shoe_b_uuid.to_string(),
            GearItem {
                garmin: None,
                alias: Some("4-Year Legacy Trainer".to_string()),
                notes: None,
                eligibility: Some(GearEligibility::Simple("eligible".to_string())),
                pending_naming: None,
                retirement_threshold_km: Some(600.0),
                initial_km: Some(0.0),
                gate_reason: None,
            },
        );

        let inv = GearInventoryFile {
            version: 1,
            revision: 1,
            updated_at: "2026-11-15T12:00:00Z".to_string(),
            updated_by: "test".to_string(),
            items,
            pending: Vec::new(),
        };

        let mut acts = vec![
            make_run(1, "2023-06-01T08:00:00Z", 10.0, Some(shoe_a_uuid)),
            make_run(2, "2026-12-01T08:00:00Z", 12.0, Some(shoe_a_uuid)),
        ];
        // 30 x 10 km = 300 km for 4-year-old shoe without Garmin baseline
        for i in 0..30 {
            let year = 2023 + (i / 10);
            let month = 1 + (i % 10);
            acts.push(make_run(
                100 + i,
                &format!("{year:04}-{month:02}-05T07:00:00Z"),
                10.0,
                Some(shoe_b_uuid),
            ));
        }

        let snap = compute_gear_forensics(
            Some(&inv),
            &acts,
            &GearFitIndexFile::default(),
            None,
            now,
        );

        let card_a = snap.shoes.iter().find(|s| s.uuid == shoe_a_uuid).unwrap();
        assert_eq!(card_a.logged_km, 262.0);
        assert_eq!(card_a.total_km, 262.0);
        assert_eq!(card_a.run_count, 26);
        assert!(card_a.includes_garmin_baseline);

        let card_b = snap.shoes.iter().find(|s| s.uuid == shoe_b_uuid).unwrap();
        assert_eq!(card_b.logged_km, 300.0);
        assert_eq!(card_b.total_km, 300.0);
        assert!(!card_b.includes_garmin_baseline);
        assert_eq!(card_b.mileage_band, MileageBand::Fresh);
    }

    #[test]
    fn gear_fit_index_persistence_unknown_uuid_discovery_and_naming() {
        let dir = std::env::temp_dir().join(format!("splits_gear_idx_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = SharedStore::new(Some(dir.clone())).unwrap();

        let unknown_uuid = "99999999-aaaa-bbbb-cccc-111111111111";
        let track = make_track_with_bio(501, unknown_uuid, 232.0, 50.4, 2.0, 82.0);
        record_track_in_index(store.root(), 501, &track);

        let loaded = load_gear_fit_index(store.root());
        let entry = loaded.entries.get(&501).expect("index entry persisted");
        assert_eq!(entry.gear_uuids, vec![unknown_uuid.to_string()]);
        assert_eq!(entry.gct_ms, Some(232.0));

        // Add one retired shoe in gear_inventory.json to verify Readiness excludes retired
        let retired_uuid = "00000000-1111-2222-3333-444444444444";
        let mut init_items = HashMap::new();
        init_items.insert(
            retired_uuid.to_string(),
            GearItem {
                garmin: None,
                alias: Some("Retired Old Shoe".to_string()),
                notes: None,
                eligibility: Some(GearEligibility::Simple("blocked".to_string())),
                pending_naming: None,
                retirement_threshold_km: Some(600.0),
                initial_km: Some(0.0),
                gate_reason: None,
            },
        );
        let init_inv = GearInventoryFile {
            version: 1,
            revision: 1,
            updated_at: "2026-12-01T00:00:00Z".to_string(),
            updated_by: "test".to_string(),
            items: init_items,
            pending: Vec::new(),
        };
        store.write_json_atomic("gear_inventory.json", &init_inv).unwrap();

        let acts = vec![make_run(501, "2026-12-02T07:00:00Z", 10.0, None)];
        let changed = discover_unknown_gear_uuids_from_inputs(&store, &acts, &loaded).unwrap();
        assert!(changed);

        let inv_after: GearInventoryFile = store
            .read_json("gear_inventory.json")
            .unwrap()
            .unwrap();
        let discovered = inv_after.items.get(unknown_uuid).unwrap();
        assert_eq!(discovered.pending_naming, Some(true));
        assert_eq!(discovered.canonical_status(), "gated");
        assert_eq!(discovered.resolved_retirement_threshold_km(), 600.0);
        assert_eq!(inv_after.pending.len(), 1);
        assert_eq!(inv_after.pending[0].first_seen_activity_id, 501);
        assert_eq!(
            inv_after.items.get(retired_uuid).unwrap().canonical_status(),
            "retired"
        );

        // Simulate 1-tap naming resolution
        let mut inv_named = inv_after;
        let item_mut = inv_named.items.get_mut(unknown_uuid).unwrap();
        item_mut.alias = Some("Vaporfly 3".to_string());
        item_mut.pending_naming = None;
        item_mut.eligibility = Some(GearEligibility::Simple("eligible".to_string()));
        item_mut.initial_km = Some(50.0);
        item_mut.retirement_threshold_km = Some(500.0);
        inv_named.pending.clear();
        store.write_json_atomic("gear_inventory.json", &inv_named).unwrap();

        let now = parse_iso8601_utc(Some("2026-12-04T12:00:00Z")).unwrap();
        let snap = compute_gear_forensics(Some(&inv_named), &acts, &loaded, None, now);
        assert!(snap.shoes.iter().all(|s| !s.is_pending_naming));
        let named_card = snap.shoes.iter().find(|s| s.uuid == unknown_uuid).unwrap();
        assert_eq!(named_card.name, "Vaporfly 3");
        assert_eq!(named_card.total_km, 60.0);
        assert_eq!(named_card.retirement_threshold_km, 500.0);

        let cfg = crate::models::AthleteConfig::default();
        let readiness = ReadinessEngine::evaluate(ReadinessInput {
            now,
            athlete_config: &cfg,
            activities: &acts,
            days: &[],
            plan: None,
            gear_inventory: Some(&inv_named),
        });
        assert_eq!(
            readiness.readiness_state.shoe_eligibility.eligible_run_shoes,
            vec!["Vaporfly 3".to_string()]
        );
        assert!(readiness.readiness_state.shoe_eligibility.gated_shoes.is_empty());
        assert_eq!(
            readiness.readiness_state.shoe_eligibility.blocked_shoes,
            vec!["Retired Old Shoe".to_string()]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn biomechanics_forensics_building_baseline_watch_and_degrading() {
        let mk_pts = |rows: Vec<(f64, f64, f64, f64)>| -> Vec<ShoeWearPoint> {
            rows.into_iter()
                .enumerate()
                .map(|(i, (gct, stance, over528, vo))| ShoeWearPoint {
                    activity_id: (i + 1) as i64,
                    date: format!("2026-11-{:02}T07:00:00Z", i + 1),
                    date_string: format!("2026-11-{:02}", i + 1),
                    cumulative_km: ((i + 1) * 10) as f64,
                    gct_ms: Some(gct),
                    left_stance_balance_pct: Some(stance),
                    left_stance_over_52_8_pct: Some(over528),
                    vertical_oscillation_mm: Some(vo),
                })
                .collect()
        };

        // 1) < 4 sessions => building_baseline
        let few = evaluate_biomechanics(mk_pts(vec![
            (230.0, 50.0, 1.0, 80.0),
            (231.0, 50.0, 1.0, 80.0),
            (232.0, 50.0, 1.0, 80.0),
        ]));
        assert_eq!(few.forensics_status, ForensicsStatus::BuildingBaseline);
        assert_eq!(few.wear_alert, WearAlert::Nominal);

        // 2) Watch (+3.8 ms GCT)
        let watch = evaluate_biomechanics(mk_pts(vec![
            (230.0, 50.2, 1.0, 80.0),
            (230.0, 50.2, 1.0, 80.0),
            (231.0, 50.2, 1.0, 80.0),
            (233.8, 50.4, 2.0, 80.5),
            (233.8, 50.4, 2.0, 80.5),
            (233.8, 50.4, 2.0, 80.5),
        ]));
        assert_eq!(watch.forensics_status, ForensicsStatus::Ready);
        assert_eq!(watch.wear_alert, WearAlert::Watch);

        // 3) Degrading (+6.2 ms GCT)
        let deg_gct = evaluate_biomechanics(mk_pts(vec![
            (230.0, 50.2, 1.0, 80.0),
            (230.0, 50.2, 1.0, 80.0),
            (231.0, 50.2, 1.0, 80.0),
            (236.2, 50.5, 2.0, 80.0),
            (236.2, 50.5, 2.0, 80.0),
            (236.2, 50.5, 2.0, 80.0),
        ]));
        assert_eq!(deg_gct.wear_alert, WearAlert::Degrading);

        // 4) Degrading (+4.5 mm VO)
        let deg_vo = evaluate_biomechanics(mk_pts(vec![
            (230.0, 50.2, 1.0, 80.0),
            (230.0, 50.2, 1.0, 80.0),
            (231.0, 50.2, 1.0, 80.0),
            (230.5, 50.2, 1.0, 84.5),
            (230.5, 50.2, 1.0, 84.5),
            (230.5, 50.2, 1.0, 84.5),
        ]));
        assert_eq!(deg_vo.wear_alert, WearAlert::Degrading);

        // 5) Degrading (Left Stance > 52.8% delta >= +5.0 pp)
        let deg_stance = evaluate_biomechanics(mk_pts(vec![
            (230.0, 50.5, 2.0, 80.0),
            (230.0, 50.5, 2.0, 80.0),
            (230.0, 50.5, 2.0, 80.0),
            (230.5, 53.0, 8.0, 80.0),
            (230.5, 53.0, 8.0, 80.0),
            (230.5, 53.0, 8.0, 80.0),
        ]));
        assert_eq!(deg_stance.wear_alert, WearAlert::Degrading);
    }
}
